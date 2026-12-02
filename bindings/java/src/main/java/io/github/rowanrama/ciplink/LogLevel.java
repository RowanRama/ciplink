package io.github.rowanrama.ciplink;

/** A log level of {@link Ciplink#setLogListener} ({@code CiplinkLogLevel} in ciplink.h), least to most verbose. */
public enum LogLevel {
    /** Nothing. */
    OFF,
    /** Failures. */
    ERROR,
    /** Something went wrong and was handled: a lost link, a failed reconnect attempt, a full queue. */
    WARN,
    /** Connections opened and closed, connection state changes. */
    INFO,
    /** Details of each request; with the driver option {@code hexDump}, every frame as hex (target "ciplink::traffic"). */
    DEBUG,
    /** The most verbose: every packet. */
    TRACE;

    static LogLevel of(int level) {
        LogLevel[] all = values();
        return level >= 0 && level < all.length ? all[level] : TRACE;
    }
}
