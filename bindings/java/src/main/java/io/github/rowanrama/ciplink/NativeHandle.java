package io.github.rowanrama.ciplink;

import com.sun.jna.Pointer;
import com.sun.jna.ptr.PointerByReference;
import java.util.function.Consumer;

/**
 * Owns a native pointer that calls borrow while they run: {@link #close()} marks it closed at once (later calls
 * throw {@link IllegalStateException}) and frees it as soon as no call is using it, so a free never races a call on
 * another thread.
 */
final class NativeHandle implements Runnable {
    private final String what;
    private final Consumer<Pointer> free;
    private final Consumer<Pointer> interrupt;
    private Pointer pointer;
    private int users;
    private boolean closed;

    /**
     * @param what      the name in the "is closed" message
     * @param pointer   the native pointer
     * @param free      frees it
     * @param interrupt called at close while other threads still use the pointer, to make them return soon; or null
     */
    NativeHandle(String what, Pointer pointer, Consumer<Pointer> free, Consumer<Pointer> interrupt) {
        this.what = what;
        this.pointer = pointer;
        this.free = free;
        this.interrupt = interrupt;
    }

    /** A call that uses the pointer. */
    @FunctionalInterface
    interface Call<R> {
        R call(Pointer p);
    }

    /** Runs {@code call} with the pointer, which stays valid until it returns. */
    <R> R use(Call<R> call) {
        Pointer p;
        synchronized (this) {
            if (closed) {
                throw new IllegalStateException(what + " is closed");
            }
            users++;
            p = pointer;
        }
        try {
            return call.call(p);
        } finally {
            Pointer toFree = null;
            synchronized (this) {
                if (--users == 0 && closed) {
                    toFree = pointer;
                    pointer = null;
                }
            }
            if (toFree != null) {
                free.accept(toFree);
            }
        }
    }

    /** Runs a call returning a status, and throws the exception of a non-OK status. */
    void check(Call<Integer> call) {
        CiplinkLib.check(use(call));
    }

    /** A call that writes JSON text to {@code out}. */
    @FunctionalInterface
    interface JsonCall {
        int call(Pointer p, PointerByReference out);
    }

    /** Runs a call returning JSON text and returns the text. */
    String jsonText(JsonCall call) {
        return use(p -> CiplinkLib.json(out -> call.call(p, out)));
    }

    /** Runs a call returning JSON text and parses it (see {@link Json}). */
    Object json(JsonCall call) {
        return Json.parse(jsonText(call));
    }

    /** How many calls use the pointer now (for tests). */
    synchronized int users() {
        return users;
    }

    synchronized boolean isClosed() {
        return closed;
    }

    /** Closes: frees now if no call is running, else when the last one returns. Idempotent. */
    void close() {
        Pointer toFree = null;
        Pointer busy = null;
        synchronized (this) {
            if (closed) {
                return;
            }
            closed = true;
            if (users == 0) {
                toFree = pointer;
                pointer = null;
            } else {
                busy = pointer;
                users++; // keeps it alive for the interrupt call
            }
        }
        if (toFree != null) {
            free.accept(toFree);
            return;
        }
        try {
            if (interrupt != null) {
                interrupt.accept(busy);
            }
        } finally {
            synchronized (this) {
                if (--users == 0) {
                    toFree = pointer;
                    pointer = null;
                }
            }
            if (toFree != null) {
                free.accept(toFree);
            }
        }
    }

    /** The cleaner's action: {@link #close()}. */
    @Override
    public void run() {
        close();
    }
}
