package io.github.rowanrama.ciplink;

import java.time.Duration;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * Options every driver kind shares: the session's socket timeout, reconnect, keep-alive, queue limits and hex dump.
 * Setters chain ({@code new LogixOptions().socketTimeout(Duration.ofSeconds(3)).reconnect(false)}); an option
 * left unset keeps the driver's default.
 *
 * @param <T> the concrete options class, so the setters chain
 */
public abstract class DriverOptions<T extends DriverOptions<T>> {
    private final Map<String, Object> json = new LinkedHashMap<>();

    DriverOptions() {
    }

    @SuppressWarnings("unchecked")
    final T put(String key, Object value) {
        json.put(key, value);
        return (T) this;
    }

    static Double seconds(Duration d) {
        return d == null ? null : d.toNanos() / 1e9;
    }

    /** The options object of the C ABI: only the keys that were set. */
    final String toJson() {
        return Json.write(json);
    }

    /**
     * The socket timeout: how long a reply may take. Null blocks forever (Logix, SLC, CIP and S7comm-plus).
     * Defaults: 5 s, Modbus 1 s, S7comm-plus 10 s. OPC UA uses {@link OpcUaOptions#timeout} instead, and refuses
     * this one (an {@link InvalidArgumentException}).
     */
    public T socketTimeout(Duration timeout) {
        return put("socket_timeout", seconds(timeout));
    }

    /**
     * Reconnect in the background after an open link is lost (default true). Requests made while it reconnects fail
     * at once with a {@link CommException} "not connected, reconnecting: ...".
     */
    public T reconnect(boolean reconnect) {
        return put("reconnect", reconnect);
    }

    /** Wait before the first reconnect attempt, doubled after each failed one (default 100 ms). */
    public T reconnectMin(Duration wait) {
        return put("reconnect_min", seconds(wait));
    }

    /** Longest wait between reconnect attempts (default 10 s). */
    public T reconnectMax(Duration wait) {
        return put("reconnect_max", seconds(wait));
    }

    /**
     * Send a small keep-alive request after this long without traffic; null never sends one. Default 30 s
     * (S7comm-plus 15 s; Modbus: 30 s over TCP, never over a serial port).
     */
    public T keepAlive(Duration idle) {
        return put("keep_alive", seconds(idle));
    }

    /**
     * Most requests that may wait in the driver's queue: one more fails at once with a {@link CommException}
     * "request queue full: N requests waiting". 1 or more; null (the default) has no limit.
     */
    public T maxQueue(Integer requests) {
        return put("max_queue", requests);
    }

    /**
     * Longest a request may wait in the driver's queue: one taken later fails with a {@link CommException} without
     * being sent. Null (the default) has no limit.
     */
    public T requestDeadline(Duration deadline) {
        return put("request_deadline", seconds(deadline));
    }

    /**
     * Log every request and reply frame as hex at {@link LogLevel#DEBUG}, target {@code ciplink::traffic}, naming the
     * endpoint; see it with {@link Ciplink#setLogListener}. Default false.
     */
    public T hexDump(boolean hexDump) {
        return put("hex_dump", hexDump);
    }

    /**
     * Sets any key of the native options object by name (see ciplink.h), for options this class has no setter for.
     * A key the driver does not take makes its constructor throw an {@link InvalidArgumentException} naming it.
     */
    public T option(String key, Object value) {
        return put(key, value);
    }
}
