using System.Runtime.InteropServices;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>The shared player state machine, driven from C# through the real library. The cases follow
/// the Rust tests of the same exports.</summary>
public sealed class PlayerMachineTests : IDisposable
{
    private readonly PlayerMachine _machine = new();

    public void Dispose() => _machine.Dispose();

    private static CommandOutcome Accepted(ulong id) => new(CommandOutcomeKind.Accepted, id, RejectReason.None);

    private static CommandOutcome Rejected(RejectReason reason) => new(CommandOutcomeKind.Rejected, 0, reason);

    [Fact]
    public void Open_load_pause_and_end_round_trip()
    {
        Assert.Equal(PlaybackStatus.Idle, _machine.Status);

        Assert.Equal(Accepted(1), _machine.OpenFile("/media/a.mkv", resumeFrom: 12.5, audioTrack: 1, subtitleTrack: 2));
        Assert.Equal(PlaybackStatus.Opening, _machine.Status);

        _machine.NotifyLoaded(120);
        Assert.Equal(PlaybackStatus.Playing, _machine.Status);

        Assert.Equal(Accepted(2), _machine.SetPaused(true));
        Assert.Equal(PlaybackStatus.Paused, _machine.Status);
        Assert.Equal(Accepted(3), _machine.TogglePause());
        Assert.Equal(PlaybackStatus.Playing, _machine.Status);

        _machine.NotifyEnded(EndReason.Eof);
        Assert.Equal(PlaybackStatus.Ended, _machine.Status);

        Assert.Equal(Accepted(4), _machine.Close());
        Assert.Equal(PlaybackStatus.Idle, _machine.Status);
    }

    [Fact]
    public void Commands_that_need_media_are_accepted_only_while_it_is_loaded()
    {
        var commands = new Func<CommandOutcome>[]
        {
            () => _machine.Seek(-5, SeekMode.Relative),
            () => _machine.SelectTrack(TrackKind.Subtitle, null),
            () => _machine.SelectTrack(TrackKind.Audio, 3),
            () => _machine.SetSubtitleDelay(-0.25),
            () => _machine.RequestScreenshot(includeSubtitles: true),
        };
        Assert.All(commands, command => Assert.Equal(Rejected(RejectReason.NoActiveMedia), command()));

        _machine.OpenUrl("https://example.com/a.m3u8");
        _machine.NotifyLoaded(duration: null);

        ulong id = 1;
        Assert.All(commands, command => Assert.Equal(Accepted(++id), command()));
    }

    [Fact]
    public void Volume_and_speed_apply_without_media()
    {
        Assert.Equal(Accepted(1), _machine.SetVolume(80));
        Assert.Equal(Accepted(2), _machine.SetSpeed(1.5));
        Assert.Equal(Rejected(RejectReason.NotFinite), _machine.SetVolume(double.NaN));
    }

    [Fact]
    public void Close_while_idle_has_nothing_to_do() =>
        Assert.Equal(new CommandOutcome(CommandOutcomeKind.NoOp, 0, RejectReason.None), _machine.Close());

    [Fact]
    public void The_core_refuses_an_infinite_resume_point()
    {
        Assert.Equal(Rejected(RejectReason.NotFinite), _machine.OpenFile("/media/a.mkv", double.PositiveInfinity));
        Assert.Equal(PlaybackStatus.Idle, _machine.Status);
    }

    [Fact]
    public void Non_ascii_paths_cross_as_utf8() =>
        Assert.Equal(Accepted(1), _machine.OpenFile("/медиа/映画 🎬.mkv"));

    [Fact]
    public void Text_that_would_change_on_the_way_is_refused()
    {
        Assert.Throws<ArgumentNullException>("path", () => _machine.OpenFile(null!));
        Assert.Throws<ArgumentException>("path", () => _machine.OpenFile("/media/a.mkv\0.txt"));
        Assert.Throws<ArgumentException>("url", () => _machine.OpenUrl("https://example.com/\ud800"));
        Assert.Equal(PlaybackStatus.Idle, _machine.Status);
    }

    [Fact]
    public void Values_the_abi_would_misread_are_refused()
    {
        Assert.Throws<ArgumentOutOfRangeException>("resumeFrom", () => _machine.OpenFile("/media/a.mkv", resumeFrom: -1));
        Assert.Throws<ArgumentOutOfRangeException>("resumeFrom", () => _machine.OpenFile("/media/a.mkv", resumeFrom: double.NaN));
        Assert.Throws<ArgumentOutOfRangeException>("audioTrack", () => _machine.OpenFile("/media/a.mkv", audioTrack: -1));
        Assert.Throws<ArgumentOutOfRangeException>("duration", () => _machine.NotifyLoaded(-1));
        Assert.Throws<ArgumentOutOfRangeException>("mode", () => _machine.Seek(1, (SeekMode)7));
        Assert.Throws<ArgumentOutOfRangeException>("kind", () => _machine.SelectTrack((TrackKind)7, 1));
        Assert.Throws<ArgumentOutOfRangeException>("reason", () => _machine.NotifyEnded((EndReason)7));
        Assert.Equal(PlaybackStatus.Idle, _machine.Status);
    }

    [Fact]
    public void A_disposed_machine_cannot_be_used()
    {
        _machine.Dispose();
        _machine.Dispose();

        Assert.Throws<ObjectDisposedException>(() => _machine.Status);
        Assert.Throws<ObjectDisposedException>(() => _machine.Close());
        Assert.Throws<ObjectDisposedException>(() => _machine.NotifyLoaded(1));
    }

    [Fact]
    public void Concurrent_commands_each_get_their_own_request_id()
    {
        const int threads = 4;
        const int perThread = 250_000;
        using var start = new Barrier(threads);
        var ids = new ulong[threads][];

        var workers = Enumerable.Range(0, threads).Select(t => new Thread(() =>
        {
            var own = new ulong[perThread];
            start.SignalAndWait();
            for (var i = 0; i < perThread; i++)
                own[i] = _machine.SetVolume(50).RequestId;
            ids[t] = own;
        })).ToList();
        workers.ForEach(worker => worker.Start());
        workers.ForEach(worker => worker.Join());

        // Unsynchronized calls lose increments, so the last ID falls short.
        Assert.Equal((ulong)(threads * perThread), ids.Max(own => own[^1]));
        Assert.Equal(threads * perThread, ids.SelectMany(own => own).Distinct().Count());
    }

    [Fact]
    public unsafe void The_library_itself_rejects_a_null_handle_a_null_command_and_bad_utf8()
    {
        using var none = new PlayerMachineHandle();
        using var machine = NativeMethods.okp_player_machine_new();
        var close = OkpCommand.Of(OkpCommandKind.Close);
        var open = OkpCommand.Of(OkpCommandKind.Open);

        Assert.Equal(PlaybackStatus.Idle, NativeMethods.okp_player_machine_status(none));
        AssertInvalidArgument(NativeMethods.okp_player_machine_apply_command(none, &close));
        AssertInvalidArgument(NativeMethods.okp_player_machine_apply_command(machine, null));
        AssertInvalidArgument(NativeMethods.okp_player_machine_apply_command(machine, &open));
        fixed (byte* invalid = new byte[] { 0xFF, 0 })
        {
            open.Source = invalid;
            AssertInvalidArgument(NativeMethods.okp_player_machine_apply_command(machine, &open));
        }

        static void AssertInvalidArgument(OkpCommandOutcome outcome)
        {
            Assert.Equal(CommandOutcomeKind.Rejected, outcome.Kind);
            Assert.Equal(RejectReason.InvalidArgument, outcome.RejectReason);
        }
    }

    /// <summary>No export echoes most of <c>OkpCommand</c> back, so a shifted field could go unnoticed
    /// above. These are the C offsets on every 64-bit target.</summary>
    [Fact]
    public void Structs_have_the_c_layout()
    {
        Assert.Equal(
            "Kind=0 Source=8 SourceIsUrl=16 ResumeFrom=24 InitialAudio=32 InitialSubtitle=40 Value=48 "
            + "SeekMode=56 Flag=60 TrackKind=64 TrackId=72 size=80",
            Layout<OkpCommand>());
        Assert.Equal("Kind=0 RequestId=8 RejectReason=16 size=24", Layout<OkpCommandOutcome>());

        static string Layout<T>() where T : struct =>
            string.Join(' ', typeof(T).GetFields().Select(field => $"{field.Name}={Marshal.OffsetOf<T>(field.Name)}"))
            + $" size={Marshal.SizeOf<T>()}";
    }
}
