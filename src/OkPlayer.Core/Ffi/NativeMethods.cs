using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace OkPlayer.Core.Ffi;

/// <summary>
/// The raw okp-ffi declarations. Call <see cref="OkpCore.EnsureLoaded"/> before any of them: it
/// registers the resolver that maps <see cref="Library"/> to the verified library.
/// </summary>
internal static partial class NativeMethods
{
    internal const string Library = "okp_ffi";

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_string_free(nint text);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial PlayerMachineHandle okp_player_machine_new();

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_player_machine_free(nint machine);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial PlaybackStatus okp_player_machine_status(PlayerMachineHandle machine);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OkpCommandOutcome okp_player_machine_apply_command(
        PlayerMachineHandle machine, OkpCommand* command);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_player_machine_notify_loaded(PlayerMachineHandle machine, double duration);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_player_machine_notify_ended(PlayerMachineHandle machine, EndReason reason);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_library_navigation(byte* json);
}

internal enum OkpCommandKind
{
    Open = 0,
    Close = 1,
    Seek = 2,
    SetPaused = 3,
    TogglePause = 4,
    SelectTrack = 5,
    SetSubtitleDelay = 6,
    SetSpeed = 7,
    SetVolume = 8,
    RequestScreenshot = 9,
}

/// <summary><c>OkpCommand</c>. Rust <c>bool</c> is one byte, hence the <c>byte</c> fields; only 0 and 1
/// are valid.</summary>
[StructLayout(LayoutKind.Sequential)]
internal unsafe struct OkpCommand
{
    public OkpCommandKind Kind;
    public byte* Source;
    public byte SourceIsUrl;
    public double ResumeFrom;
    public long InitialAudio;
    public long InitialSubtitle;
    public double Value;
    public SeekMode SeekMode;
    public byte Flag;
    public TrackKind TrackKind;
    public long TrackId;

    /// <summary>A command with every optional field at its "none" sentinel.</summary>
    public static OkpCommand Of(OkpCommandKind kind) => new()
    {
        Kind = kind,
        ResumeFrom = -1,
        InitialAudio = -1,
        InitialSubtitle = -1,
        TrackId = -1,
    };
}

[StructLayout(LayoutKind.Sequential)]
internal struct OkpCommandOutcome
{
    public CommandOutcomeKind Kind;
    public ulong RequestId;
    public RejectReason RejectReason;
}
