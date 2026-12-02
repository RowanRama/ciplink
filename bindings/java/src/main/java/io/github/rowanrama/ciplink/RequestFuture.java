package io.github.rowanrama.ciplink;

import com.sun.jna.Pointer;
import com.sun.jna.ptr.PointerByReference;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executor;
import java.util.concurrent.ForkJoinPool;
import java.util.concurrent.atomic.AtomicLong;

/**
 * The future of a read or write queued with the native library: completed from the native {@code done} callback,
 * and {@link #cancel(boolean)} takes the request back with {@code ciplink_request_cancel} while it still waits in
 * the driver's queue. It keeps its driver reachable until the request is done.
 */
final class RequestFuture extends CompletableFuture<List<Tag>> {
    private static final Map<Long, RequestFuture> PENDING = new ConcurrentHashMap<>();
    private static final AtomicLong NEXT_ID = new AtomicLong(1);
    // one callback object for the life of the process; the user pointer is the request's id
    static final CiplinkLib.DoneCallback DONE = RequestFuture::onDone;
    // completions run here, never on the driver's callback thread, so a dependent stage cannot hold that thread up
    private static final Executor COMPLETE = ForkJoinPool.commonPool();

    // guarded by this: the native CiplinkRequest*, until done fires (then freed)
    private Pointer request;
    private boolean done;
    // guarded by this: the driver, kept reachable until done fires so its cleaner never fails the request
    private Object owner;

    /** Queues a request with {@code submit}(user, done callback, out request). */
    @FunctionalInterface
    interface Submit {
        int submit(CiplinkLib.DoneCallback done, Pointer user, PointerByReference request);
    }

    private RequestFuture(Object owner) {
        this.owner = owner;
    }

    /**
     * Queues a request. A failure to queue is an exceptionally completed future (nothing was queued, so done is never
     * called).
     */
    static RequestFuture start(Object owner, Submit submit) {
        RequestFuture f = new RequestFuture(owner);
        long id = NEXT_ID.getAndIncrement();
        PENDING.put(id, f);
        PointerByReference out = new PointerByReference();
        int status;
        try {
            status = submit.submit(DONE, new Pointer(id), out);
        } catch (Throwable e) {
            PENDING.remove(id);
            f.completeExceptionally(e);
            return f;
        }
        if (status != 0) {
            PENDING.remove(id);
            try {
                CiplinkLib.check(status);
            } catch (CiplinkException e) {
                f.completeExceptionally(e);
            }
            return f;
        }
        synchronized (f) {
            if (f.done) {
                CiplinkLib.LIB.ciplink_request_free(out.getValue());
            } else {
                f.request = out.getValue();
            }
        }
        return f;
    }

    /**
     * Cancels the future and, while the request still waits in the driver's queue, the request itself: it is never
     * sent. A request already sent finishes, and its result is dropped.
     */
    @Override
    public boolean cancel(boolean mayInterruptIfRunning) {
        boolean cancelled = super.cancel(mayInterruptIfRunning);
        synchronized (this) {
            if (request != null && !done) {
                CiplinkLib.LIB.ciplink_request_cancel(request);
            }
        }
        return cancelled;
    }

    private static void onDone(Pointer user, int status, Pointer json) {
        RequestFuture f = PENDING.remove(Pointer.nativeValue(user));
        if (f == null) {
            return;
        }
        String text;
        try {
            text = CiplinkLib.string(json);
        } catch (Throwable e) {
            text = "";
        }
        synchronized (f) {
            f.done = true;
            f.owner = null;
            if (f.request != null) {
                CiplinkLib.LIB.ciplink_request_free(f.request);
                f.request = null;
            }
        }
        String result = text;
        COMPLETE.execute(() -> {
            try {
                if (status == 0) {
                    f.complete(Tag.listFromJson(result));
                } else {
                    f.completeExceptionally(CiplinkException.of(status, result));
                }
            } catch (Throwable e) {
                f.completeExceptionally(e);
            }
        });
    }
}
