package io.github.rowanrama.ciplink;

/** Where a driver's link is ({@link Driver#getConnectionState()}). */
public enum ConnectionState {
    /** Never opened, closed, or lost with reconnect off. */
    CLOSED,
    /** Opened and not lost since. */
    CONNECTED,
    /** Lost; reconnecting in the background. Reads, writes and subscription polls fail at once meanwhile. */
    RECONNECTING;

    static ConnectionState of(int code) {
        return code == 1 ? CONNECTED : code == 2 ? RECONNECTING : CLOSED;
    }

    static ConnectionState of(String name) {
        return "connected".equals(name) ? CONNECTED : "reconnecting".equals(name) ? RECONNECTING : CLOSED;
    }
}
