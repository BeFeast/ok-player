using System.Runtime.CompilerServices;

namespace OkPlayer.Core.Ffi;

/// <summary>Lifecycle state of the player. Values are fixed by the ABI, as in every enum here.</summary>
public enum PlaybackStatus
{
    Idle = 0,
    Opening = 1,
    Playing = 2,
    Paused = 3,
    Ended = 4,
}

public enum TrackKind
{
    Audio = 0,
    Subtitle = 1,
}

public enum SeekMode
{
    Absolute = 0,
    Relative = 1,
}

/// <summary>Why the current media stopped.</summary>
public enum EndReason
{
    Eof = 0,
    Stopped = 1,
    Quit = 2,
    Error = 3,
    Redirect = 4,
}

public enum CommandOutcomeKind
{
    /// <summary>Forward the command to the engine.</summary>
    Accepted = 0,

    /// <summary>Valid, but nothing to do; do not forward it.</summary>
    NoOp = 1,

    /// <summary>Not valid now; do not forward it.</summary>
    Rejected = 2,
}

public enum RejectReason
{
    None = 0,
    NoActiveMedia = 1,
    NotFinite = 2,
    InvalidArgument = 3,
}

/// <param name="Kind">What to do with the command.</param>
/// <param name="RequestId">Correlates the engine's reply to an accepted command; 0 otherwise.</param>
/// <param name="RejectReason">Set for a rejected command.</param>
public readonly record struct CommandOutcome(CommandOutcomeKind Kind, ulong RequestId, RejectReason RejectReason);

/// <summary>
/// The shared player state machine (<c>okp_core::player::PlayerMachine</c>), run by the Rust core. It
/// decides whether a command is valid now and which state follows; it does not drive an engine.
/// Safe to call from several threads: calls on one machine are serialized, as the ABI requires.
/// </summary>
public sealed class PlayerMachine : IDisposable
{
    private readonly PlayerMachineHandle _handle;
    private readonly Lock _gate = new();

    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public PlayerMachine()
    {
        OkpCore.EnsureLoaded();
        _handle = NativeMethods.okp_player_machine_new();
    }

    public PlaybackStatus Status
    {
        get
        {
            lock (_gate)
                return NativeMethods.okp_player_machine_status(_handle);
        }
    }

    /// <summary>Open a local path.</summary>
    /// <param name="resumeFrom">Seconds to resume at.</param>
    public CommandOutcome OpenFile(string path, double? resumeFrom = null, long? audioTrack = null, long? subtitleTrack = null) =>
        Open(path, nameof(path), isUrl: false, resumeFrom, audioTrack, subtitleTrack);

    /// <summary>Open a stream URL.</summary>
    /// <param name="resumeFrom">Seconds to resume at.</param>
    public CommandOutcome OpenUrl(string url, double? resumeFrom = null, long? audioTrack = null, long? subtitleTrack = null) =>
        Open(url, nameof(url), isUrl: true, resumeFrom, audioTrack, subtitleTrack);

    public CommandOutcome Close() => Apply(OkpCommand.Of(OkpCommandKind.Close));

    public CommandOutcome Seek(double seconds, SeekMode mode = SeekMode.Absolute)
    {
        var command = OkpCommand.Of(OkpCommandKind.Seek);
        command.Value = seconds;
        command.SeekMode = Defined(mode);
        return Apply(command);
    }

    public CommandOutcome SetPaused(bool paused) => Apply(OkpCommandKind.SetPaused, paused);

    public CommandOutcome TogglePause() => Apply(OkpCommand.Of(OkpCommandKind.TogglePause));

    /// <summary>Select a track, or turn that kind off with null.</summary>
    public CommandOutcome SelectTrack(TrackKind kind, long? id)
    {
        var command = OkpCommand.Of(OkpCommandKind.SelectTrack);
        command.TrackKind = Defined(kind);
        command.TrackId = OrNone(id);
        return Apply(command);
    }

    public CommandOutcome SetSubtitleDelay(double seconds) => Apply(OkpCommandKind.SetSubtitleDelay, seconds);

    public CommandOutcome SetSpeed(double speed) => Apply(OkpCommandKind.SetSpeed, speed);

    public CommandOutcome SetVolume(double percent) => Apply(OkpCommandKind.SetVolume, percent);

    public CommandOutcome RequestScreenshot(bool includeSubtitles) =>
        Apply(OkpCommandKind.RequestScreenshot, includeSubtitles);

    /// <summary>The engine finished loading the current media.</summary>
    /// <param name="duration">Seconds, or null when unknown.</param>
    public void NotifyLoaded(double? duration)
    {
        var seconds = OrNone(duration);
        lock (_gate)
            NativeMethods.okp_player_machine_notify_loaded(_handle, seconds);
    }

    /// <summary>Playback of the current media ended.</summary>
    public void NotifyEnded(EndReason reason)
    {
        Defined(reason);
        lock (_gate)
            NativeMethods.okp_player_machine_notify_ended(_handle, reason);
    }

    public void Dispose() => _handle.Dispose();

    private unsafe CommandOutcome Open(
        string source, string parameter, bool isUrl, double? resumeFrom, long? audioTrack, long? subtitleTrack)
    {
        var text = Utf8Text.Encode(source, parameter);
        var command = OkpCommand.Of(OkpCommandKind.Open);
        command.SourceIsUrl = isUrl ? (byte)1 : (byte)0;
        command.ResumeFrom = OrNone(resumeFrom);
        command.InitialAudio = OrNone(audioTrack);
        command.InitialSubtitle = OrNone(subtitleTrack);
        fixed (byte* pointer = text)
        {
            command.Source = pointer;
            return Apply(command);
        }
    }

    private CommandOutcome Apply(OkpCommandKind kind, double value)
    {
        var command = OkpCommand.Of(kind);
        command.Value = value;
        return Apply(command);
    }

    private CommandOutcome Apply(OkpCommandKind kind, bool flag)
    {
        var command = OkpCommand.Of(kind);
        command.Flag = flag ? (byte)1 : (byte)0;
        return Apply(command);
    }

    private unsafe CommandOutcome Apply(OkpCommand command)
    {
        OkpCommandOutcome outcome;
        lock (_gate)
            outcome = NativeMethods.okp_player_machine_apply_command(_handle, &command);
        return new CommandOutcome(outcome.Kind, outcome.RequestId, outcome.RejectReason);
    }

    // An out-of-range discriminant is undefined behaviour in Rust, so a cast integer must not get there.
    private static T Defined<T>(T value, [CallerArgumentExpression(nameof(value))] string? parameter = null)
        where T : struct, Enum =>
        Enum.IsDefined(value) ? value : throw new ArgumentOutOfRangeException(parameter, value, null);

    // The ABI reads a negative number, or NaN, as "none"; passing one on would silently drop it.
    private static double OrNone(double? value, [CallerArgumentExpression(nameof(value))] string? parameter = null) =>
        value is null ? -1
        : value >= 0 ? value.Value
        : throw new ArgumentOutOfRangeException(parameter, value, null);

    private static long OrNone(long? value, [CallerArgumentExpression(nameof(value))] string? parameter = null) =>
        value is null ? -1
        : value >= 0 ? value.Value
        : throw new ArgumentOutOfRangeException(parameter, value, null);
}
