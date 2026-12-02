using System;
using System.Runtime.InteropServices;
using System.Threading;

namespace Ciplink;

/// <summary>A log level of <see cref="Library.SetLogCallback"/> (<c>CiplinkLogLevel</c> in ciplink.h), from least to most verbose.</summary>
public enum CiplinkLogLevel
{
    /// <summary>Nothing.</summary>
    Off = 0,
    /// <summary>Failures.</summary>
    Error = 1,
    /// <summary>Something went wrong and was handled: a lost link, a failed reconnect attempt, a full queue.</summary>
    Warn = 2,
    /// <summary>Connections opened and closed, connection state changes.</summary>
    Info = 3,
    /// <summary>Details of each request; with <see cref="DriverOptions.HexDump"/>, every frame as hex (target "ciplink::traffic").</summary>
    Debug = 4,
    /// <summary>The most verbose: every packet.</summary>
    Trace = 5,
}

/// <summary>The native library as a whole: its C ABI version and its log.</summary>
public static class Library
{
    /// <summary>The C ABI version this wrapper was written for (<c>CIPLINK_ABI_VERSION</c> of its ciplink.h).</summary>
    public const uint WrapperAbiVersion = 1;

    private static bool s_abiChecked;
    private static readonly object s_logLock = new();
    // read by the native callback; a static field keeps the delegate alive while the library may call it
    private static Action<CiplinkLogLevel, string, string>? s_log;

    /// <summary>The C ABI version of the loaded native library.</summary>
    public static uint AbiVersion => Native.ciplink_abi_version();

    /// <summary>
    /// Passes the native library's log records at <paramref name="level"/> or more severe to
    /// <paramref name="callback"/> (level, target, message), for the whole process and every driver; null turns
    /// logging off. The target is the Rust module, such as "ciplink::session", or "ciplink::traffic" for the hex dump of
    /// <see cref="DriverOptions.HexDump"/>. The callback runs on the library thread that logs, possibly on several
    /// threads at once and sometimes while the library holds a driver's lock, so it must be thread-safe and short; an
    /// exception it throws is dropped. It must not call into the library, neither <see cref="SetLogCallback"/> nor a
    /// driver (that can deadlock): copy the record and hand it to another thread for anything more. Once this returns the old callback is not running and will not be called again; a record logged while one callback replaces another may be lost.
    /// </summary>
    /// <exception cref="CiplinkException">Another Rust logger runs in this process (<see cref="CiplinkStatus.Unsupported"/>).</exception>
    public static unsafe void SetLogCallback(Action<CiplinkLogLevel, string, string>? callback, CiplinkLogLevel level = CiplinkLogLevel.Info)
    {
        EnsureAbi();
        lock (s_logLock)
        {
            if (callback is null)
            {
                Native.Check(Native.ciplink_set_log_callback(null, IntPtr.Zero, 0));
                s_log = null;
                return;
            }
            // the native callback is always OnLog, so the native wait covers the old delegate only if logging is
            // turned off first: once that returns no record is still in the old delegate (records logged until the
            // new one is installed are lost)
            if (s_log is not null)
            {
                Native.Check(Native.ciplink_set_log_callback(null, IntPtr.Zero, 0));
            }
            Volatile.Write(ref s_log, callback);
            try
            {
                Native.Check(Native.ciplink_set_log_callback(&OnLog, IntPtr.Zero, (int)level));
            }
            catch
            {
                Volatile.Write(ref s_log, null);
                throw;
            }
        }
    }

    [UnmanagedCallersOnly]
    private static void OnLog(IntPtr user, int level, IntPtr target, IntPtr message)
    {
        try
        {
            Volatile.Read(ref s_log)?.Invoke(
                (CiplinkLogLevel)level, Marshal.PtrToStringUTF8(target) ?? "", Marshal.PtrToStringUTF8(message) ?? "");
        }
        catch
        {
            // an exception must not cross into native code, and logging it could log again
        }
    }

    /// <summary>
    /// Checks once, before the first call that makes a native handle, that the loaded library has this wrapper's ABI
    /// version; throws <see cref="CiplinkException"/> (<see cref="CiplinkStatus.Unsupported"/>) if not, again on
    /// every later attempt.
    /// </summary>
    internal static void EnsureAbi()
    {
        if (Volatile.Read(ref s_abiChecked))
        {
            return;
        }
        uint library;
        try
        {
            library = Native.ciplink_abi_version();
        }
        catch (EntryPointNotFoundException)
        {
            library = 0; // built before the ABI version existed
        }
        CheckAbi(library, WrapperAbiVersion);
        Volatile.Write(ref s_abiChecked, true);
    }

    /// <summary>Throws the mismatch error unless <paramref name="library"/> is <paramref name="expected"/>.</summary>
    internal static void CheckAbi(uint library, uint expected)
    {
        if (library != expected)
        {
            throw new CiplinkException(CiplinkStatus.Unsupported, $"ciplink.dll ABI {library}, wrapper expects {expected}");
        }
    }
}
