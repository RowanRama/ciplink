package io.github.rowanrama.ciplink;

import java.time.Duration;
import java.time.Instant;
import java.util.Map;

/**
 * A driver's connection diagnostics ({@link Driver#stats()}). Frame counters count what went over the wire (the
 * driver's own session, Forward Open and keep-alive frames included); {@link #errors()} counts requests that failed
 * as a whole.
 */
public final class SessionStats {
    private final Map<?, ?> m;

    private SessionStats(Map<?, ?> m) {
        this.m = m;
    }

    static SessionStats parse(Object json) {
        return new SessionStats((Map<?, ?>) json);
    }

    private long count(String key) {
        Object v = m.get(key);
        return v instanceof Number ? ((Number) v).longValue() : 0;
    }

    private Duration seconds(String key) {
        Object v = m.get(key);
        return v instanceof Number ? Duration.ofNanos(Math.round(((Number) v).doubleValue() * 1e9)) : null;
    }

    /** Where the link is now. */
    public ConnectionState state() {
        return ConnectionState.of((String) m.get("state"));
    }

    /** How long the link has been in {@link #state()}. */
    public Duration stateDuration() {
        Duration d = seconds("state_seconds");
        return d != null ? d : Duration.ZERO;
    }

    /** Request frames sent. */
    public long requests() {
        return count("requests");
    }

    /** Reply frames received. */
    public long replies() {
        return count("replies");
    }

    /**
     * Requests that failed as a whole (an error returned, a failed keep-alive or open); per-tag errors do not count.
     * Modbus: a request that failed on the wire comes back as per-tag errors and shows in {@link #timeouts()},
     * {@link #crcErrors()} and {@link #badFrames()}, not here.
     */
    public long errors() {
        return count("errors");
    }

    /** Request frames that got no reply within the socket timeout. */
    public long timeouts() {
        return count("timeouts");
    }

    /** Requests failed without being sent: queue full, past their deadline, made while reconnecting or closing. */
    public long rejected() {
        return count("rejected");
    }

    /** Background reconnects that succeeded. */
    public long reconnects() {
        return count("reconnects");
    }

    /** Why the link was last lost; null if it never was. */
    public String lastReconnectCause() {
        return (String) m.get("last_reconnect_cause");
    }

    /** The last error a request failed with; null if none did. */
    public String lastError() {
        return (String) m.get("last_error");
    }

    /** When {@link #lastError()} happened; null if none did. */
    public Instant lastErrorTime() {
        Object v = m.get("last_error_time");
        return v instanceof Number ? Instant.ofEpochMilli(Math.round(((Number) v).doubleValue() * 1000)) : null;
    }

    /** Round trip of the last request frame; null before the first reply. */
    public Duration rttLast() {
        return seconds("rtt_last");
    }

    /** Mean round trip of the request frames; null before the first reply. */
    public Duration rttAvg() {
        return seconds("rtt_avg");
    }

    /** Longest round trip of a request frame; null before the first reply. */
    public Duration rttMax() {
        return seconds("rtt_max");
    }

    /** Requests waiting in the queue now (not counting the one in flight). */
    public long queueDepth() {
        return count("queue_depth");
    }

    /** How long the oldest queued request has waited; null with an empty queue. */
    public Duration oldestQueued() {
        return seconds("oldest_queued");
    }

    /** Bytes of the request frames sent (S7comm-plus: the PDUs inside TLS). */
    public long bytesSent() {
        return count("bytes_sent");
    }

    /** Bytes of the reply frames received. */
    public long bytesReceived() {
        return count("bytes_received");
    }

    /** Modbus RTU replies with a bad CRC (0 for other drivers). */
    public long crcErrors() {
        return count("crc_errors");
    }

    /** Modbus replies that were malformed, short, from the wrong unit or not an answer (0 for other drivers). */
    public long badFrames() {
        return count("bad_frames");
    }

    /** Every field as the native JSON object has it. */
    public Map<?, ?> asMap() {
        return m;
    }

    @Override
    public String toString() {
        return "SessionStats" + m;
    }
}
