package io.github.rowanrama.ciplink;

import com.sun.jna.Pointer;
import com.sun.jna.ptr.PointerByReference;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.Flow;
import java.util.function.Consumer;

/**
 * A running subscription from {@link Driver#subscribe}: its tags are read every interval in the driver's request
 * queue (packed with other callers' reads), and the tags whose value or error changed are delivered to its
 * listeners and to its {@link Flow.Subscriber}s. The first batch has every tag. A failed read or a lost link is a
 * change to each tag's {@link Tag#error()} (kind {@link ErrorKind#COMM}).
 *
 * <p>A daemon thread of its own takes the batches from the native library ({@code ciplink_subscription_next}) and
 * calls the listeners, one batch at a time, in order. Listeners may call the driver (blocking calls included); an
 * exception a listener throws is logged ({@link System.Logger}) and dropped. A slow listener never makes the
 * library buffer grow: the library keeps the latest result of each tag and counts what it replaced
 * ({@link SubscriptionBatch#dropped()}).
 *
 * <p>As a {@link Flow.Publisher}, each subscriber first gets the latest result of every tag seen so far, then the
 * changes; while it has no demand its changes are merged (the latest per tag), so a slow subscriber is never
 * behind and never buffers more than one result per tag. {@link #close()} or the driver's
 * {@link Driver#disconnect()} / {@link Driver#close()} ends the subscription: subscribers then get
 * {@code onComplete}.
 */
public final class Subscription implements AutoCloseable, Flow.Publisher<SubscriptionBatch> {
    private static final System.Logger LOG = System.getLogger(Subscription.class.getName());
    // the longest single native wait, so the thread sees close() soon
    private static final long SLICE_MS = 250;

    private final List<String> tags;
    private final Pointer handle;
    private final Thread thread;
    private final List<Consumer<SubscriptionBatch>> listeners = new CopyOnWriteArrayList<>();
    // guarded by this: the latest result of each tag, and the flow subscribers
    private final Map<String, Tag> latest = new LinkedHashMap<>();
    private final List<FlowSubscription> subscribers = new ArrayList<>();
    private boolean ended;
    private volatile boolean closed;

    Subscription(List<String> tags, Pointer handle, Consumer<SubscriptionBatch> listener) {
        this.tags = tags;
        this.handle = handle;
        if (listener != null) {
            listeners.add(listener);
        }
        thread = new Thread(this::run, "ciplink-subscription");
        thread.setDaemon(true);
        thread.start();
    }

    /** The subscribed tags, in order. */
    public List<String> tags() {
        return tags;
    }

    /** True once closed, or the driver was disconnected or closed. */
    public synchronized boolean isClosed() {
        return ended || closed;
    }

    /** Adds a listener, called with each batch from now on (on the subscription's thread). */
    public void addListener(Consumer<SubscriptionBatch> listener) {
        listeners.add(Objects.requireNonNull(listener));
    }

    /** Removes a listener. */
    public void removeListener(Consumer<SubscriptionBatch> listener) {
        listeners.remove(listener);
    }

    /**
     * Subscribes {@code subscriber}: it gets the latest result of every tag seen so far (if any) as its first
     * item, then each change, until the subscription ends ({@code onComplete}).
     */
    @Override
    public void subscribe(Flow.Subscriber<? super SubscriptionBatch> subscriber) {
        Objects.requireNonNull(subscriber);
        FlowSubscription s = new FlowSubscription(subscriber);
        boolean over;
        synchronized (this) {
            if (!latest.isEmpty()) {
                s.merge(new ArrayList<>(latest.values()), 0);
            }
            over = ended;
            if (!over) {
                subscribers.add(s);
            }
        }
        subscriber.onSubscribe(s);
        if (over) {
            s.complete();
        }
    }

    /**
     * Unsubscribes and waits for the subscription's thread (at most a quarter of a second, plus a listener call in
     * progress). Once it returns no listener runs again, unless it is called from a listener. Idempotent.
     */
    @Override
    public void close() {
        closed = true;
        if (Thread.currentThread() != thread) {
            boolean interrupted = false;
            while (thread.isAlive()) {
                try {
                    thread.join();
                } catch (InterruptedException e) {
                    interrupted = true;
                }
            }
            if (interrupted) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private void run() {
        try {
            PointerByReference out = new PointerByReference();
            while (!closed) {
                int status = CiplinkLib.LIB.ciplink_subscription_next(handle, SLICE_MS, out);
                String text = CiplinkLib.takeString(out.getValue());
                out.setValue(null);
                if (status == Status.TIMEOUT.ordinal()) {
                    continue;
                }
                if (status != 0) {
                    break; // ended: the driver was disconnected or closed
                }
                deliver(SubscriptionBatch.parse(text));
            }
        } catch (Throwable e) {
            LOG.log(System.Logger.Level.ERROR, "ciplink: subscription thread failed", e);
        } finally {
            CiplinkLib.LIB.ciplink_subscription_free(handle);
            List<FlowSubscription> all;
            synchronized (this) {
                ended = true;
                all = new ArrayList<>(subscribers);
                subscribers.clear();
            }
            for (FlowSubscription s : all) {
                s.complete();
            }
        }
    }

    private void deliver(SubscriptionBatch batch) {
        List<FlowSubscription> targets;
        synchronized (this) {
            for (Tag t : batch.tags()) {
                latest.put(t.name(), t);
            }
            targets = new ArrayList<>(subscribers);
        }
        for (Consumer<SubscriptionBatch> listener : listeners) {
            if (closed) {
                return;
            }
            try {
                listener.accept(batch);
            } catch (Throwable e) {
                LOG.log(System.Logger.Level.WARNING, "ciplink: a subscription listener threw", e);
            }
        }
        for (FlowSubscription s : targets) {
            s.merge(batch.tags(), batch.dropped());
        }
    }

    private synchronized void forget(FlowSubscription s) {
        subscribers.remove(s);
    }

    /** One {@link Flow.Subscriber}: its demand and its merged pending changes. */
    private final class FlowSubscription implements Flow.Subscription {
        private final Flow.Subscriber<? super SubscriptionBatch> subscriber;
        // guarded by this
        private final LinkedHashMap<String, Tag> pending = new LinkedHashMap<>();
        private long pendingDropped;
        private long demand;
        private boolean complete;
        private boolean done;
        private boolean draining;

        FlowSubscription(Flow.Subscriber<? super SubscriptionBatch> subscriber) {
            this.subscriber = subscriber;
        }

        synchronized void merge(List<Tag> changed, long dropped) {
            for (Tag t : changed) {
                if (pending.put(t.name(), t) != null) {
                    pendingDropped++;
                }
            }
            pendingDropped += dropped;
            drain();
        }

        synchronized void complete() {
            complete = true;
            drain();
        }

        @Override
        public synchronized void request(long n) {
            if (done) {
                return;
            }
            if (n <= 0) {
                done = true;
                forget(this);
                subscriber.onError(new IllegalArgumentException("request(" + n + "): demand must be positive"));
                return;
            }
            demand = demand + n < 0 ? Long.MAX_VALUE : demand + n;
            drain();
        }

        @Override
        public synchronized void cancel() {
            done = true;
            pending.clear();
            forget(this);
        }

        // holds the monitor; a request() from inside onNext only adds demand, which this loop then uses
        private void drain() {
            if (draining) {
                return;
            }
            draining = true;
            try {
                while (!done && demand > 0 && !pending.isEmpty()) {
                    SubscriptionBatch batch = new SubscriptionBatch(List.copyOf(pending.values()), pendingDropped);
                    pending.clear();
                    pendingDropped = 0;
                    demand--;
                    try {
                        subscriber.onNext(batch);
                    } catch (Throwable e) {
                        LOG.log(System.Logger.Level.WARNING, "ciplink: a Flow subscriber threw", e);
                        cancel();
                    }
                }
                if (complete && !done && pending.isEmpty()) {
                    done = true;
                    subscriber.onComplete();
                }
            } finally {
                draining = false;
            }
        }
    }
}
