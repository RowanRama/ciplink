package io.github.rowanrama.ciplink;

/** Receives the native library's log records (see {@link Ciplink#setLogListener}). */
@FunctionalInterface
public interface LogListener {
    /**
     * One log record.
     *
     * @param level   its level
     * @param target  the Rust module that logged it, such as {@code ciplink::session} or {@code ciplink::traffic}
     * @param message the text
     */
    void log(LogLevel level, String target, String message);
}
