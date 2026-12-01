package io.github.rowanrama.ciplink;

import com.sun.jna.Pointer;
import com.sun.jna.ptr.DoubleByReference;
import com.sun.jna.ptr.PointerByReference;
import java.lang.ref.Cleaner;
import java.lang.ref.WeakReference;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.Consumer;

/**
 * The calls every driver kind shares: open, read, write, their async forms, subscriptions, connection events and
 * diagnostics. Drivers are thread-safe: one instance can serve several threads.
 *
 * <p>A driver queues every call for its own session thread, which does all of its I/O: reads queued together (by
 * any thread, {@link #readAsync} call or {@link Subscription}) go out as one read, and writes run in the order
 * queued. After an open link is lost it reconnects in the background (option {@code reconnect}); connection
 * listeners hear about it. Connection listeners run on the driver's callback thread, one at a time; async results
 * complete their futures on the common {@link java.util.concurrent.ForkJoinPool}.
 *
 * <p>{@link #close()} frees the native driver (use try-with-resources); {@link #disconnect()} only closes the
 * link, and {@link #open()} can open it again.
 */
public abstract class Driver implements AutoCloseable {
    private static final System.Logger LOG = System.getLogger(Driver.class.getName());
    private static final Cleaner CLEANER = Cleaner.create();
    private static final AtomicLong NEXT_ID = new AtomicLong(1);
    // the drivers with a connection listener, by the id the native callback gets as user data
    private static final Map<Long, WeakReference<Driver>> OWNERS = new ConcurrentHashMap<>();
    private static final CiplinkLib.ConnectionCallback ON_CONNECTION = Driver::onConnection;

    /** A native constructor such as {@code ciplink_logix_new}. */
    @FunctionalInterface
    interface Create {
        int create(String path, String options, PointerByReference out);
    }

    final NativeHandle handle;
    private final Cleaner.Cleanable cleanable;
    private final String path;
    private final long id = NEXT_ID.getAndIncrement();
    private final List<Consumer<ConnectionEvent>> connectionListeners = new CopyOnWriteArrayList<>();
    private final List<Subscription> subscriptions = new CopyOnWriteArrayList<>();
    private boolean callbackSet;

    Driver(String path, DriverOptions<?> options, Create create) {
        Objects.requireNonNull(path, "path");
        Objects.requireNonNull(options, "options");
        Ciplink.ensureAbi();
        PointerByReference out = new PointerByReference();
        int status = create.create(path, options.toJson(), out);
        if (status != 0) {
            CiplinkLib.LIB.ciplink_driver_free(out.getValue());
            CiplinkLib.check(status);
        }
        this.path = path;
        long owner = id;
        handle = new NativeHandle(getClass().getSimpleName(), out.getValue(), p -> {
            CiplinkLib.LIB.ciplink_driver_free(p);
            OWNERS.remove(owner);
        }, CiplinkLib.LIB::ciplink_close);
        cleanable = CLEANER.register(this, handle);
    }

    /** The path the driver was made with, such as "192.0.2.10/0". */
    public String getPath() {
        return path;
    }

    /** True while the session is open; false after {@link #close()}. */
    public boolean isConnected() {
        try {
            return handle.use(p -> CiplinkLib.LIB.ciplink_connected(p) != 0);
        } catch (IllegalStateException e) {
            return false;
        }
    }

    /**
     * Opens the session (a Logix driver also uploads its tag list, an S7comm-plus driver browses its symbols,
     * unless told not to).
     *
     * @throws CommException         the connection failed
     * @throws IllegalStateException the driver was closed
     */
    public void open() {
        handle.check(CiplinkLib.LIB::ciplink_open);
    }

    /**
     * Closes the link and stops reconnecting; {@link #open()} can open it again. The request in flight finishes;
     * requests still queued fail with a {@link CommException} "driver closed", and every {@link Subscription} ends.
     */
    public void disconnect() {
        handle.check(CiplinkLib.LIB::ciplink_close);
        endSubscriptions();
    }

    /**
     * Closes the link and frees the native driver. Pending async requests fail and every subscription ends; the
     * native driver is freed once calls running on other threads return. Later calls throw
     * {@link IllegalStateException}. Idempotent.
     */
    @Override
    public void close() {
        cleanable.clean();
        endSubscriptions();
    }

    /** Where the link is: closed, connected or reconnecting. Never waits for I/O. */
    public ConnectionState getConnectionState() {
        try {
            return handle.use(p -> ConnectionState.of(CiplinkLib.LIB.ciplink_connection_state(p)));
        } catch (IllegalStateException e) {
            return ConnectionState.CLOSED;
        }
    }

    /**
     * The connection diagnostics: request, reply, error and timeout counts, reconnects, round trips, the queue and
     * the last error. Never waits for I/O.
     *
     * @throws UnsupportedException a {@link CipDriver}
     */
    public SessionStats stats() {
        return SessionStats.parse(handle.json(CiplinkLib.LIB::ciplink_stats));
    }

    /** Zeroes the counters of {@link #stats()} and forgets the last error and reconnect cause. */
    public void resetStats() {
        handle.check(CiplinkLib.LIB::ciplink_reset_stats);
    }

    /**
     * Adds a listener told when the link changes: {@link ConnectionEvent.Type#CONNECTED} ({@link #open()} or a
     * reconnect succeeded), {@link ConnectionEvent.Type#DISCONNECTED} (an open link was lost) and
     * {@link ConnectionEvent.Type#RECONNECTING} (before each attempt). {@link #disconnect()} and a failed
     * {@link #open()} send nothing. Listeners run on the driver's callback thread: keep them short (the driver's
     * other callbacks wait); they may call the driver. An exception a listener throws is logged and dropped.
     *
     * @throws UnsupportedException a {@link CipDriver}
     */
    public void addConnectionListener(Consumer<ConnectionEvent> listener) {
        Objects.requireNonNull(listener);
        synchronized (connectionListeners) {
            if (!callbackSet) {
                // weak: an unclosed driver can still be collected (its cleaner frees the native driver)
                OWNERS.put(id, new WeakReference<>(this));
                try {
                    handle.check(p -> CiplinkLib.LIB.ciplink_set_connection_callback(p, ON_CONNECTION, new Pointer(id)));
                } catch (RuntimeException e) {
                    OWNERS.remove(id);
                    throw e;
                }
                callbackSet = true;
            }
            connectionListeners.add(listener);
        }
    }

    /** Removes a connection listener. */
    public void removeConnectionListener(Consumer<ConnectionEvent> listener) {
        connectionListeners.remove(listener);
    }

    private static void onConnection(Pointer user, Pointer eventJson) {
        try {
            WeakReference<Driver> ref = OWNERS.get(Pointer.nativeValue(user));
            Driver driver = ref == null ? null : ref.get();
            if (driver == null) {
                return;
            }
            ConnectionEvent event = ConnectionEvent.parse(CiplinkLib.string(eventJson));
            for (Consumer<ConnectionEvent> listener : driver.connectionListeners) {
                try {
                    listener.accept(event);
                } catch (Throwable e) {
                    LOG.log(System.Logger.Level.WARNING, "ciplink: a connection listener threw", e);
                }
            }
        } catch (Throwable e) {
            LOG.log(System.Logger.Level.WARNING, "ciplink: connection event delivery failed", e);
        }
    }

    /**
     * The socket timeout; null blocks forever.
     *
     * @throws UnsupportedException an OPC UA driver (its timeout is {@link OpcUaOptions#timeout})
     */
    public Duration getSocketTimeout() {
        DoubleByReference out = new DoubleByReference();
        handle.check(p -> CiplinkLib.LIB.ciplink_socket_timeout(p, out));
        return out.getValue() < 0 ? null : Duration.ofNanos(Math.round(out.getValue() * 1e9));
    }

    /**
     * Sets the socket timeout (positive; null blocks forever, where the driver allows it). It applies to an open
     * connection at once.
     *
     * @throws IllegalArgumentException the timeout is zero or negative
     */
    public void setSocketTimeout(Duration timeout) {
        if (timeout != null && (timeout.isZero() || timeout.isNegative())) {
            throw new IllegalArgumentException("the socket timeout must be positive, or null for no timeout");
        }
        double seconds = timeout == null ? -1.0 : DriverOptions.seconds(timeout);
        handle.check(p -> CiplinkLib.LIB.ciplink_set_socket_timeout(p, seconds));
    }

    // reads and writes

    /** Reads one tag, such as "dint1", "ary[2]{3}", "N7:0", "DB1.DBW2:INT" or "ns=2;s=Line1.Speed". */
    public Tag read(String tag) {
        return read(List.of(tag)).get(0);
    }

    /** Reads several tags in as few requests as possible; one result per tag, in order. */
    public List<Tag> read(String... tags) {
        return read(Arrays.asList(tags));
    }

    /** Reads several tags in as few requests as possible; one result per tag, in order. */
    public List<Tag> read(List<String> tags) {
        String[] names = names(tags);
        return Tag.listFromJson(handle.jsonText((p, out) ->
            CiplinkLib.LIB.ciplink_read(p, names, CiplinkLib.size(names.length), out)));
    }

    /**
     * Writes one tag. Values are those of {@link Tag#value()}; any integer or float type works, as do arrays,
     * {@link Iterable}s and {@link Map}s (structures, members by name).
     *
     * @throws IllegalArgumentException the value has a type with no PLC equivalent
     */
    public Tag write(String tag, Object value) {
        return write(List.of(Map.entry(tag, value == null ? NULL : value))).get(0);
    }

    /** Writes several tags, in the map's order; one result per tag, in order. */
    public List<Tag> write(Map<String, ?> items) {
        return write(new ArrayList<>(items.entrySet()));
    }

    /** Writes several tags (the same tag may repeat); one result per tag, in order. */
    @SafeVarargs
    public final List<Tag> write(Map.Entry<String, ?>... items) {
        List<Map.Entry<String, ?>> list = new ArrayList<>();
        for (Map.Entry<String, ?> e : items) {
            list.add(e);
        }
        return write(list);
    }

    /** Writes several tags (the same tag may repeat); one result per tag, in order. */
    public List<Tag> write(List<? extends Map.Entry<String, ?>> items) {
        String json = writeItems(items);
        return Tag.listFromJson(handle.jsonText((p, out) -> CiplinkLib.LIB.ciplink_write(p, json, out)));
    }

    /**
     * Queues a read (as {@link #read(List)}) and returns at once, without a thread waiting. Reads queued together
     * go out as one read. Cancelling the future while the read still waits in the driver's queue takes it back: it is
     * never sent.
     */
    public CompletableFuture<List<Tag>> readAsync(String... tags) {
        return readAsync(Arrays.asList(tags));
    }

    /** {@link #readAsync(String...)} of a list. */
    public CompletableFuture<List<Tag>> readAsync(List<String> tags) {
        try {
            String[] names = names(tags);
            return handle.use(p -> RequestFuture.start((done, user, out) ->
                CiplinkLib.LIB.ciplink_read_async(p, names, CiplinkLib.size(names.length), done, user, out)));
        } catch (RuntimeException e) {
            return CompletableFuture.failedFuture(e);
        }
    }

    /**
     * Queues a write (as {@link #write(List)}) and returns at once. Writes run in the order queued, after everything
     * queued before them, and are never sent twice: a write whose link is lost fails with that error. Cancelling the
     * future while the write still waits in the queue takes it back; a write already sent still runs.
     */
    @SafeVarargs
    public final CompletableFuture<List<Tag>> writeAsync(Map.Entry<String, ?>... items) {
        List<Map.Entry<String, ?>> list = new ArrayList<>();
        for (Map.Entry<String, ?> e : items) {
            list.add(e);
        }
        return writeAsync(list);
    }

    /** {@link #writeAsync(Map.Entry...)} of one tag. */
    public CompletableFuture<List<Tag>> writeAsync(String tag, Object value) {
        return writeAsync(List.of(Map.entry(tag, value == null ? NULL : value)));
    }

    /** {@link #writeAsync(Map.Entry...)} of a map, in its order. */
    public CompletableFuture<List<Tag>> writeAsync(Map<String, ?> items) {
        return writeAsync(new ArrayList<>(items.entrySet()));
    }

    /** {@link #writeAsync(Map.Entry...)} of a list. */
    public CompletableFuture<List<Tag>> writeAsync(List<? extends Map.Entry<String, ?>> items) {
        try {
            String json = writeItems(items);
            return handle.use(p -> RequestFuture.start((done, user, out) ->
                CiplinkLib.LIB.ciplink_write_async(p, json, done, user, out)));
        } catch (RuntimeException e) {
            return CompletableFuture.failedFuture(e);
        }
    }

    // subscriptions

    /**
     * Subscribes to {@code tags}: they are read every {@code interval} (packed with the driver's other reads) and the
     * ones whose value or error changed are delivered by the returned {@link Subscription}, to its listeners and
     * Flow subscribers. Close it to unsubscribe.
     *
     * @param tags     the tags to read
     * @param interval the poll period (more than zero); OPC UA: the monitored items' sampling interval
     * @param deadband numeric tags: the smallest change delivered, or null for every change
     * @param listener a listener attached before the first poll, so it gets the first values too; or null
     * @throws UnsupportedException a {@link CipDriver}
     */
    public Subscription subscribe(List<String> tags, Duration interval, Double deadband,
        Consumer<SubscriptionBatch> listener) {
        String[] names = names(tags);
        String options = subscribeOptions(interval, deadband);
        Pointer native_ = handle.use(p -> {
            PointerByReference out = new PointerByReference();
            CiplinkLib.check(CiplinkLib.LIB.ciplink_subscribe(p, names, CiplinkLib.size(names.length), options, null,
                null, out));
            return out.getValue();
        });
        Subscription s = new Subscription(List.of(names), native_, listener);
        subscriptions.removeIf(Subscription::isClosed);
        subscriptions.add(s);
        return s;
    }

    /** {@link #subscribe(List, Duration, Double, Consumer)} without a deadband. */
    public Subscription subscribe(List<String> tags, Duration interval, Consumer<SubscriptionBatch> listener) {
        return subscribe(tags, interval, null, listener);
    }

    /** {@link #subscribe(List, Duration, Double, Consumer)} without a deadband or a first listener. */
    public Subscription subscribe(List<String> tags, Duration interval) {
        return subscribe(tags, interval, null, null);
    }

    /**
     * Subscribes as {@link #subscribe(List, Duration, Double, Consumer)} does, without a thread: take the changes
     * with {@link PullSubscription#next(Duration)}. Close it to unsubscribe.
     */
    public PullSubscription subscribePull(List<String> tags, Duration interval, Double deadband) {
        String[] names = names(tags);
        String options = subscribeOptions(interval, deadband);
        Pointer native_ = handle.use(p -> {
            PointerByReference out = new PointerByReference();
            CiplinkLib.check(CiplinkLib.LIB.ciplink_subscribe(p, names, CiplinkLib.size(names.length), options, null,
                null, out));
            return out.getValue();
        });
        return new PullSubscription(native_, List.of(names));
    }

    /** {@link #subscribePull(List, Duration, Double)} without a deadband. */
    public PullSubscription subscribePull(List<String> tags, Duration interval) {
        return subscribePull(tags, interval, null);
    }

    private static String subscribeOptions(Duration interval, Double deadband) {
        Objects.requireNonNull(interval, "interval");
        Map<String, Object> o = new LinkedHashMap<>();
        o.put("interval", DriverOptions.seconds(interval));
        o.put("deadband", deadband);
        return Json.write(o);
    }

    private void endSubscriptions() {
        for (Subscription s : subscriptions) {
            s.close();
        }
        subscriptions.removeIf(Subscription::isClosed);
    }

    // helpers

    /** Stands for a null value in {@link Map#entry}, which refuses nulls. */
    private static final Object NULL = new Object();

    static String[] names(List<String> tags) {
        String[] names = tags.toArray(new String[0]);
        for (String n : names) {
            Objects.requireNonNull(n, "tag name");
        }
        return names;
    }

    static String writeItems(List<? extends Map.Entry<String, ?>> items) {
        List<Object> pairs = new ArrayList<>(items.size());
        for (Map.Entry<String, ?> e : items) {
            Object value = e.getValue() == NULL ? null : e.getValue();
            pairs.add(Arrays.asList(Objects.requireNonNull(e.getKey(), "tag name"), value));
        }
        return Json.write(pairs);
    }

    @SuppressWarnings("unchecked")
    static Map<String, Object> asMap(Object json) {
        return (Map<String, Object>) json;
    }

    @SuppressWarnings("unchecked")
    static List<Object> asList(Object json) {
        return (List<Object>) json;
    }

    @Override
    public String toString() {
        return getClass().getSimpleName() + "(" + path + ")";
    }
}
