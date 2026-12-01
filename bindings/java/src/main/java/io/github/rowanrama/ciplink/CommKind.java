package io.github.rowanrama.ciplink;

import java.util.Locale;

/** The kind of a communication failure, of a tag ({@link TagError#commKind()}) or a link ({@link ConnectionEvent}). */
public enum CommKind {
    /** The connection could not be made. */
    CONNECT,
    /** The device refused the connection or session. */
    REFUSED,
    /** The host name did not resolve. */
    DNS,
    /** No reply in time. */
    TIMEOUT,
    /** An open link was lost. */
    LOST,
    /** Not connected (never opened). */
    NOT_CONNECTED,
    /** The driver is reconnecting in the background. */
    RECONNECTING,
    /** The driver was closed. */
    CLOSED,
    /** A TLS failure (S7comm-plus). */
    TLS,
    /** The device broke the protocol. */
    PROTOCOL,
    /** The request queue was full (option {@code maxQueue}). */
    QUEUE_FULL,
    /** The request waited in the queue past its deadline (option {@code requestDeadline}). */
    DEADLINE,
    /** The request was cancelled while queued. */
    CANCELLED,
    /** An internal failure. */
    INTERNAL,
    /** Anything else. */
    OTHER;

    /** The kind of a native name such as {@code "queue_full"}; null for null, {@link #OTHER} if unknown. */
    public static CommKind fromName(String name) {
        if (name == null) {
            return null;
        }
        try {
            return valueOf(name.toUpperCase(Locale.ROOT));
        } catch (IllegalArgumentException e) {
            return OTHER;
        }
    }

    /** The native name, such as {@code "queue_full"}. */
    public String nativeName() {
        return name().toLowerCase(Locale.ROOT);
    }
}
