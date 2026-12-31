using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace OkPlayer.Core.Ffi;

/// <summary>Owns an <c>OkpPlayerMachine*</c>.</summary>
internal sealed class PlayerMachineHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public PlayerMachineHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_player_machine_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpJellyfin*</c>. A call in progress keeps it alive.</summary>
internal sealed class JellyfinHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public JellyfinHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_jellyfin_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpPlaylistPreview*</c>.</summary>
internal sealed class PlaylistPreviewHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public PlaylistPreviewHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_playlist_preview_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpQueueResume*</c>.</summary>
internal sealed class QueueResumeHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public QueueResumeHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_queue_resume_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpPlaybackPoster*</c>.</summary>
internal sealed class PlaybackPosterHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public PlaybackPosterHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_playback_poster_free(handle);
        return true;
    }
}

/// <summary>Text the core allocated. Each kind goes back through its own function. Invalid when the core
/// returned null.</summary>
internal abstract class CoreTextHandle() : SafeHandleZeroOrMinusOneIsInvalid(ownsHandle: true)
{
    /// <summary>Copy the text out.</summary>
    /// <exception cref="OkpCoreException">The core returned no text, or not UTF-8.</exception>
    public unsafe string Read()
    {
        ObjectDisposedException.ThrowIf(IsClosed, this);
        if (IsInvalid)
            throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned no text.");
        return Utf8Text.Decode(MemoryMarshal.CreateReadOnlySpanFromNullTerminated((byte*)handle));
    }
}

/// <summary>Released with <c>okp_string_free</c>.</summary>
internal sealed class OwnedUtf8Handle : CoreTextHandle
{
    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_string_free(handle);
        return true;
    }
}

/// <summary>Released with <c>okp_feedback_free</c>.</summary>
internal sealed class FeedbackTextHandle : CoreTextHandle
{
    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_feedback_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpYoutube*</c>. A call in progress keeps it alive.</summary>
internal sealed class YouTubePageHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public YouTubePageHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_youtube_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpSaveVideo*</c>. A call in progress keeps it alive.</summary>
internal sealed class SaveVideoHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public SaveVideoHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_save_video_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpLocalCatalog*</c>. A call in progress keeps it alive.</summary>
internal sealed class LocalCatalogHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public LocalCatalogHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_local_catalog_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpKaraoke*</c>. A call in progress keeps it alive.</summary>
internal sealed class KaraokeHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public KaraokeHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_karaoke_free(handle);
        return true;
    }
}

internal sealed class PlayheadHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public PlayheadHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_playhead_free(handle);
        return true;
    }
}
