using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace OkPlayer.Core.Ffi;

/// <summary>Owns an <c>OkpSession*</c> and the wakeup installed in it. A call in progress keeps it alive.</summary>
internal sealed class SessionHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    private GCHandle _wakeup;

    /// <summary>1 while a <see cref="SessionRenderer"/> exists.</summary>
    public int Rendering;

    public SessionHandle() : base(ownsHandle: true) { }

    /// <summary>Install a wakeup, or remove it. Callers take turns, and none is inside a callback.</summary>
    public unsafe void InstallWakeup(Action? wakeup)
    {
        var next = wakeup is null ? default : GCHandle.Alloc(wakeup);
        try
        {
            if (wakeup is null)
                LiveMpvMethods.okp_session_set_wakeup(this, null, 0);
            else
                LiveMpvMethods.okp_session_set_wakeup(this, &SessionCallbacks.Wakeup, GCHandle.ToIntPtr(next));
        }
        catch
        {
            if (next.IsAllocated)
                next.Free();
            throw;
        }
        // The replaced wakeup is not running any more, so its context can go.
        (var replaced, _wakeup) = (_wakeup, next);
        if (replaced.IsAllocated)
            replaced.Free();
    }

    protected override bool ReleaseHandle()
    {
        LiveMpvMethods.okp_session_free(handle);
        if (_wakeup.IsAllocated)
            _wakeup.Free();
        return true;
    }
}

/// <summary>Owns an <c>OkpMusic*</c>.</summary>
internal sealed class MusicHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public MusicHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        LiveMpvMethods.okp_music_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpLocalCatalog*</c>. A call in progress keeps it alive.</summary>
internal sealed class LocalCatalogHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public LocalCatalogHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        LiveMpvMethods.okp_local_catalog_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpSubtitleServices*</c>. A call in progress keeps it alive.</summary>
internal sealed class SubtitleServicesHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public SubtitleServicesHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        LiveMpvMethods.okp_subtitle_services_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpTranscriptionCancel*</c>, which outlives the services it came from.</summary>
internal sealed class TranscriptionCancelHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public TranscriptionCancelHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        LiveMpvMethods.okp_transcription_cancel_free(handle);
        return true;
    }
}

/// <summary>Owns an <c>OkpZipUpdates*</c>.</summary>
internal sealed class SignedUpdatesHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public SignedUpdatesHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        LiveMpvMethods.okp_zip_updates_free(handle);
        return true;
    }
}
