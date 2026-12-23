using System.Diagnostics.CodeAnalysis;
using System.Reflection;
using System.Runtime.InteropServices;

namespace OkPlayer.Core.Ffi;

/// <summary>
/// Loads the shared Rust core (<c>okp-ffi</c>) and checks that it speaks the ABI these bindings were
/// written for. Every wrapper calls <see cref="EnsureLoaded"/> first, so a missing, damaged or
/// mismatched library is an <see cref="OkpCoreException"/> and never a call into the wrong code.
/// </summary>
public static class OkpCore
{
    /// <summary>The <c>okp_core_abi_version</c> these bindings match. Change it together with them.</summary>
    public const uint ExpectedAbiVersion = 1;

    // The outcome is final for the process, a failure included: every caller sees the same answer.
    private static readonly Lazy<nint> Library = new(LoadAndRegister);

    /// <summary>The library's file name on this system, as cargo builds it.</summary>
    public static string LibraryFileName =>
        OperatingSystem.IsWindows() ? "okp_ffi.dll"
        : OperatingSystem.IsMacOS() ? "libokp_ffi.dylib"
        : "libokp_ffi.so";

    /// <summary>The loaded library, for an export that an older core may lack.</summary>
    /// <exception cref="OkpCoreException">The core cannot be used.</exception>
    internal static nint Handle => Library.Value;

    /// <summary>Load and verify the core. Cheap after the first call.</summary>
    /// <exception cref="OkpCoreException">The core cannot be used.</exception>
    public static void EnsureLoaded() => _ = Library.Value;

    /// <summary>Whether the core can be used; <paramref name="failure"/> says why not. For a caller that
    /// has a managed path to fall back to.</summary>
    public static bool TryLoad([NotNullWhen(false)] out OkpCoreException? failure)
    {
        try
        {
            EnsureLoaded();
            failure = null;
            return true;
        }
        catch (OkpCoreException e)
        {
            failure = e;
            return false;
        }
    }

    /// <summary>Whether the core was built with the <c>live-mpv</c> feature: playback, music, the local
    /// catalog, posters, subtitle services, scene and picture search, signed updates.</summary>
    /// <exception cref="OkpCoreException">The core cannot be used at all.</exception>
    public static bool HasLiveMpv => ExportsLiveMpv(Library.Value);

    /// <summary>Load the core and require <see cref="HasLiveMpv"/>.</summary>
    /// <exception cref="OkpCoreException">The core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static void EnsureLiveMpv()
    {
        if (!HasLiveMpv)
            throw new OkpCoreException(OkpCoreFailure.LiveMpvMissing,
                $"The shared core library {LibraryFileName} was built without the live-mpv feature.");
    }

    // The feature adds all of its exports or none, so one stands for the rest.
    private static bool ExportsLiveMpv(nint library) =>
        NativeLibrary.TryGetExport(library, nameof(LiveMpvMethods.okp_session_new), out _);

    private static nint LoadAndRegister()
    {
        // Only the application directory: the system search path could supply somebody else's file.
        var library = Load(Path.Combine(AppContext.BaseDirectory, LibraryFileName), ExpectedAbiVersion);
        NativeLibrary.SetDllImportResolver(typeof(OkpCore).Assembly, Resolve);
        return library;
    }

    private static nint Resolve(string name, Assembly assembly, DllImportSearchPath? searchPath) =>
        name == NativeMethods.Library ? Library.Value : 0;

    /// <summary>Load one library file and verify its ABI version. A rejected library is unloaded.</summary>
    internal static unsafe nint Load(string path, uint expectedAbi)
    {
        var file = Path.GetFileName(path);
        if (!File.Exists(path))
            throw new OkpCoreException(OkpCoreFailure.LibraryMissing, $"The shared core library {file} is missing.");

        nint library;
        try
        {
            library = NativeLibrary.Load(path);
        }
        catch (Exception e) when (e is DllNotFoundException or BadImageFormatException)
        {
            throw new OkpCoreException(OkpCoreFailure.LoadFailed, $"The shared core library {file} could not be loaded.", e);
        }

        try
        {
            if (!NativeLibrary.TryGetExport(library, "okp_core_abi_version", out var export))
                throw new OkpCoreException(OkpCoreFailure.NotOkpCore, $"{file} is not the shared core library.");

            var actual = ((delegate* unmanaged[Cdecl]<uint>)export)();
            if (actual != expectedAbi)
                throw new OkpCoreException(OkpCoreFailure.AbiMismatch,
                    $"The shared core library has ABI version {actual}; this build needs {expectedAbi}.");
            return library;
        }
        catch
        {
            NativeLibrary.Free(library);
            throw;
        }
    }
}
