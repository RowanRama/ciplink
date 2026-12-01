package io.github.rowanrama.ciplink;

import com.sun.jna.Pointer;
import java.util.Objects;

/**
 * The native library as a whole: its versions, the ABI check and its log.
 *
 * <p>The library is loaded with JNA the first time any class of this package needs it. JNA looks for
 * {@code ciplink.dll} / {@code libciplink.so} / {@code libciplink.dylib} in, in order: the system property
 * {@code ciplink.library.path} (a directory, or the library file itself), {@code jna.library.path}, the system's
 * library path, and the jar's own resources ({@code win32-x86-64/}, {@code linux-x86-64/},
 * {@code linux-aarch64/}, {@code darwin-aarch64/}, {@code darwin-x86-64/}), which the published jar carries.
 */
public final class Ciplink {
    /** The C ABI version this wrapper was written for ({@code CIPLINK_ABI_VERSION} of its ciplink.h). */
    public static final int WRAPPER_ABI_VERSION = 1;

    private static final Object LOG_LOCK = new Object();
    private static volatile boolean abiChecked;
    // the native callback reads it; a static field keeps the listener alive while the library may call it
    private static volatile LogListener logListener;
    // one callback object for the life of the process: JNA keeps its native trampoline while it is reachable
    private static final CiplinkLib.LogCallback LOG_CALLBACK = Ciplink::onLog;

    private Ciplink() {
    }

    /** The native library version, such as {@code "0.3.7"}. */
    public static String version() {
        return CiplinkLib.LIB.ciplink_version();
    }

    /** The C ABI version of the loaded native library. */
    public static int abiVersion() {
        return CiplinkLib.LIB.ciplink_abi_version();
    }

    /**
     * Passes the native library's log records at {@code level} or more severe to {@code listener}, for the whole
     * process and every driver; null turns logging off. The target is the Rust module, such as
     * {@code ciplink::session}, or {@code ciplink::traffic} for the hex dump of the driver option {@code hexDump}.
     *
     * <p>The listener runs on the library thread that logs, possibly on several threads at once and sometimes
     * while the library holds a driver's lock, so it must be thread-safe and short; an exception it throws is
     * dropped. It must not call into the library, neither this method nor a driver (that can deadlock): copy the
     * record and hand it to another thread for anything more. Once a call with null returns, no listener is running
     * or will be called again; a record logged while the listener is being replaced may still reach the old one.
     *
     * @throws UnsupportedException another Rust logger runs in this process
     * @throws InvalidArgumentException called from the listener
     */
    public static void setLogListener(LogListener listener, LogLevel level) {
        Objects.requireNonNull(level);
        ensureAbi();
        synchronized (LOG_LOCK) {
            if (listener == null) {
                CiplinkLib.check(CiplinkLib.LIB.ciplink_set_log_callback(null, null, 0));
                logListener = null;
                return;
            }
            // published only once the library took the callback, so a failed call never reaches the new listener
            CiplinkLib.check(CiplinkLib.LIB.ciplink_set_log_callback(LOG_CALLBACK, null, level.ordinal()));
            logListener = listener;
        }
    }

    /** {@link #setLogListener(LogListener, LogLevel)} at {@link LogLevel#INFO}. */
    public static void setLogListener(LogListener listener) {
        setLogListener(listener, LogLevel.INFO);
    }

    /** Sets the native log level directly (for tests of an out-of-range level). */
    static int setLogLevelRaw(int level) {
        return CiplinkLib.LIB.ciplink_set_log_callback(LOG_CALLBACK, null, level);
    }

    private static void onLog(Pointer user, int level, Pointer target, Pointer message) {
        try {
            LogListener listener = logListener;
            if (listener != null) {
                listener.log(LogLevel.of(level), CiplinkLib.string(target), CiplinkLib.string(message));
            }
        } catch (Throwable e) {
            // an exception must not cross into native code, and logging it could log again
        }
    }

    /**
     * Checks once, before the first call that makes a native handle, that the loaded library has this wrapper's ABI
     * version; throws {@link UnsupportedException} if not, again on every later attempt.
     */
    static void ensureAbi() {
        if (abiChecked) {
            return;
        }
        int library;
        try {
            library = abiVersion();
        } catch (UnsatisfiedLinkError e) {
            library = 0; // built before the ABI version existed
        }
        checkAbi(library, WRAPPER_ABI_VERSION);
        abiChecked = true;
    }

    /** Throws the mismatch error unless {@code library} is {@code expected}. */
    static void checkAbi(int library, int expected) {
        if (library != expected) {
            throw new UnsupportedException("ciplink native library ABI " + library + ", wrapper expects " + expected);
        }
    }
}
