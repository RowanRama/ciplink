package io.github.rowanrama.ciplink;

import java.time.Duration;
import java.util.Map;

/** A change of a driver's link, passed to the listeners of {@link Driver#addConnectionListener}. */
public final class ConnectionEvent {
    /** What happened. */
    public enum Type {
        /** {@link Driver#open()} or a reconnect succeeded. */
        CONNECTED,
        /** An open link was lost. */
        DISCONNECTED,
        /** A reconnect attempt is about to start. */
        RECONNECTING
    }

    private final Type type;
    private final String error;
    private final CommKind commKind;
    private final Integer attempt;
    private final Duration delay;

    ConnectionEvent(Type type, String error, CommKind commKind, Integer attempt, Duration delay) {
        this.type = type;
        this.error = error;
        this.commKind = commKind;
        this.attempt = attempt;
        this.delay = delay;
    }

    /** The event of the native JSON. */
    static ConnectionEvent parse(String json) {
        Map<?, ?> m = (Map<?, ?>) Json.parse(json);
        Object event = m.get("event");
        Type type = "disconnected".equals(event) ? Type.DISCONNECTED
            : "reconnecting".equals(event) ? Type.RECONNECTING : Type.CONNECTED;
        Object attempt = m.get("attempt");
        Object delay = m.get("delay");
        return new ConnectionEvent(type, (String) m.get("error"), CommKind.fromName((String) m.get("comm")),
            attempt instanceof Number ? ((Number) attempt).intValue() : null,
            delay instanceof Number ? Duration.ofNanos(Math.round(((Number) delay).doubleValue() * 1e9)) : null);
    }

    /** What happened. */
    public Type type() {
        return type;
    }

    /**
     * For {@link Type#DISCONNECTED}: the error that lost the link. For {@link Type#RECONNECTING}: why the link is
     * still down (the loss for attempt 1, the previous attempt's failure after that). Null for
     * {@link Type#CONNECTED}.
     */
    public String error() {
        return error;
    }

    /** The kind of that failure when it is a communication failure, else null. */
    public CommKind commKind() {
        return commKind;
    }

    /** For {@link Type#RECONNECTING}: the attempt number, from 1; else null. */
    public Integer attempt() {
        return attempt;
    }

    /** For {@link Type#RECONNECTING}: the wait before this attempt; else null. */
    public Duration delay() {
        return delay;
    }

    @Override
    public String toString() {
        switch (type) {
            case DISCONNECTED:
                return "disconnected: " + error;
            case RECONNECTING:
                return "reconnecting (attempt " + attempt + ", after " + delay.toMillis() + " ms): " + error;
            default:
                return "connected";
        }
    }
}
