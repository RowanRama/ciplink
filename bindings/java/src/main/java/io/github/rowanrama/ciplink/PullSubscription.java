package io.github.rowanrama.ciplink;

import com.sun.jna.Pointer;
import com.sun.jna.ptr.PointerByReference;
import java.time.Duration;
import java.util.List;

/**
 * A subscription without a thread of its own, from {@link Driver#subscribePull}: take its changes with
 * {@link #next(Duration)}. It holds one pending result per tag, the latest, so a slow caller always gets the current
 * state of every tag and learns from {@link SubscriptionBatch#dropped()} how many changes it missed. It keeps its
 * driver reachable until closed. Thread-safe.
 */
public final class PullSubscription implements AutoCloseable {
    // keeps the driver reachable, so its cleaner never frees it under a live subscription
    private final Driver driver;
    final NativeHandle handle;
    private final List<String> tags;

    PullSubscription(Driver driver, Pointer pointer, List<String> tags) {
        this.driver = driver;
        this.handle = new NativeHandle("subscription", pointer, CiplinkLib.LIB::ciplink_subscription_free, null);
        this.tags = tags;
    }

    /** The subscribed tags, in order. */
    public List<String> tags() {
        return tags;
    }

    /**
     * The next batch of changes, waiting up to {@code timeout} for one ({@link Duration#ZERO} does not wait, null
     * waits until a change, the end or {@link #close()}); null if nothing changed in time.
     *
     * @throws CommException         the subscription has ended: its driver was disconnected or closed
     * @throws IllegalStateException the subscription was closed (also thrown, within a quarter of a second, to a
     *                               {@code next} waiting on another thread)
     */
    public SubscriptionBatch next(Duration timeout) {
        long total = timeout == null ? 0 : Math.max(0, timeout.toMillis());
        long start = System.nanoTime();
        while (true) {
            long elapsed = (System.nanoTime() - start) / 1_000_000;
            long left = timeout == null ? Subscription.SLICE_MS : Math.max(0, total - elapsed);
            // waits in slices so close() ends it soon; the handle stays alive during a slice
            String text = handle.use(p -> {
                PointerByReference out = new PointerByReference();
                int status = CiplinkLib.LIB.ciplink_subscription_next(p, Math.min(left, Subscription.SLICE_MS), out);
                String json = CiplinkLib.takeString(out.getValue());
                if (status == Status.TIMEOUT.ordinal()) {
                    return null;
                }
                CiplinkLib.check(status);
                return json;
            });
            if (text != null) {
                return SubscriptionBatch.parse(text);
            }
            if (timeout != null && (System.nanoTime() - start) / 1_000_000 >= total) {
                return null;
            }
        }
    }

    /** Unsubscribes. Idempotent. */
    @Override
    public void close() {
        handle.close();
    }
}
