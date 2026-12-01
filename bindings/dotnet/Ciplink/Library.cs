using System.Threading;

namespace Ciplink;

/// <summary>The native library as a whole: its C ABI version.</summary>
public static class Library
{
    /// <summary>The C ABI version this wrapper was written for (<c>CIPLINK_ABI_VERSION</c> of its ciplink.h).</summary>
    public const uint WrapperAbiVersion = 1;

    private static bool s_abiChecked;

    /// <summary>The C ABI version of the loaded native library.</summary>
    public static uint AbiVersion => Native.ciplink_abi_version();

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
        CheckAbi(Native.ciplink_abi_version(), WrapperAbiVersion);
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
