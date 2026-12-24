namespace OkPlayer.Core.Ffi;

/// <summary>Why the shared Rust core could not be used.</summary>
public enum OkpCoreFailure
{
    /// <summary>The library is not next to the application.</summary>
    LibraryMissing,

    /// <summary>The file is there but the system refused to load it: damaged, or built for another
    /// architecture.</summary>
    LoadFailed,

    /// <summary>A library loaded, but it does not report an okp-ffi ABI version.</summary>
    NotOkpCore,

    /// <summary>The library reports an ABI version these bindings were not written for.</summary>
    AbiMismatch,

    /// <summary>A call returned something the ABI does not allow.</summary>
    InvalidResponse,

    /// <summary>The library works, but was built without the <c>live-mpv</c> feature this call needs.</summary>
    LiveMpvMissing,
}

/// <summary>The shared core is unavailable or broke its contract. Bad arguments are reported as
/// <see cref="ArgumentException"/> instead.</summary>
public sealed class OkpCoreException : Exception
{
    public OkpCoreException(OkpCoreFailure failure, string message, Exception? inner = null)
        : base(message, inner) => Failure = failure;

    public OkpCoreFailure Failure { get; }
}
