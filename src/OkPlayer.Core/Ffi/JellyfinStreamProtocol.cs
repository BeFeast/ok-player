using System.Diagnostics.CodeAnalysis;
using System.Runtime.InteropServices;

namespace OkPlayer.Core.Ffi;

/// <summary>
/// The <c>okpjellyfin://</c> stream protocol of the shared core, for a libmpv engine this process created itself.
/// The engine then opens the locations a <see cref="JellyfinClient"/> <c>play</c> request returns. The export is
/// newer than ABI version 1, so it is looked up and may be absent.
/// </summary>
public static class JellyfinStreamProtocol
{
    internal const string Export = "okp_jellyfin_add_stream_protocol";

    /// <summary>Add the protocol to an engine, once for each engine. It stays until the engine is destroyed.</summary>
    /// <param name="mpv">A live <c>mpv_handle*</c>. The caller keeps it alive during the call.</param>
    /// <param name="addReadOnly">The address of <c>mpv_stream_cb_add_ro</c> in the libmpv that created it.</param>
    /// <param name="problem">Why the engine cannot open the locations.</param>
    public static bool TryAdd(nint mpv, nint addReadOnly, [NotNullWhen(false)] out string? problem)
    {
        if (OkpCore.TryLoad(out var failure))
            return TryAdd(OkpCore.Handle, mpv, addReadOnly, out problem);
        problem = failure.Message;
        return false;
    }

    internal static unsafe bool TryAdd(
        nint library, nint mpv, nint addReadOnly, [NotNullWhen(false)] out string? problem)
    {
        if (!NativeLibrary.TryGetExport(library, Export, out var export))
        {
            problem = $"{OkpCore.LibraryFileName} is too old: it has no {Export}";
            return false;
        }
        var error = ((delegate* unmanaged[Cdecl]<nint, nint, int>)export)(mpv, addReadOnly);
        problem = error == 0 ? null : $"libmpv error {error}";
        return error == 0;
    }
}
