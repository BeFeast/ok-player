using System.Collections.Concurrent;
using System.Diagnostics;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Mpv;
using OkPlayer.Mpv.Interop;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>A test with a real libmpv: libmpv-2.dll next to the tests on Windows, the system's elsewhere.
/// <c>OKP_TEST_LIBMPV=required</c> turns a missing library from a skip into a failure.</summary>
internal sealed class LibmpvFactAttribute : FactAttribute
{
    public static readonly string Path = OperatingSystem.IsWindows()
        ? System.IO.Path.Combine(AppContext.BaseDirectory, "libmpv-2.dll")
        : OperatingSystem.IsMacOS() ? "libmpv.2.dylib" : "libmpv.so.2";

    private static readonly bool Found = NativeLibrary.TryLoad(Path, out _);

    public LibmpvFactAttribute()
    {
        if (!Found && Environment.GetEnvironmentVariable("OKP_TEST_LIBMPV") != "required")
            Skip = "There is no libmpv here.";
    }
}

/// <summary>Playing from Jellyfin through an engine this process owns, as the Windows app does.</summary>
public sealed class JellyfinStreamProtocolTests : IDisposable
{
    private const string Film = "51d0a6ed629f4ef78fbe19b4c451952b";
    private const string Token = "private-token";
    private const int Seconds = 60;

    private static readonly byte[] File = Tone();

    private readonly LoopbackServer _server = new(Answer);
    private readonly ConcurrentQueue<string> _log = new();
    private readonly JellyfinService _service;

    static JellyfinStreamProtocolTests() => MpvContext.SetLibraryPath(LibmpvFactAttribute.Path);

    public JellyfinStreamProtocolTests() =>
        _service = new JellyfinService(() => new CoreJellyfinTransport(), new NoStore(), () => false, _log.Enqueue);

    public void Dispose()
    {
        _service.Dispose();
        _server.Dispose();
    }

    private static HttpAnswer Answer(HttpCall call) => call.Target switch
    {
        "/Users/AuthenticateByName" => HttpAnswer.Json(
            $$$"""{"User":{"Name":"Ada","Id":"{{{Film}}}"},"AccessToken":"{{{Token}}}","ServerId":"{{{Film}}}"}"""),
        "/Sessions/Logout" => HttpAnswer.Json("", 204),
        $"/Items/{Film}/Ancestors" => HttpAnswer.Json(
            """[{"Id":"00000000000000000000000000000001","Name":"Films","Type":"CollectionFolder"}]"""),
        $"/Items/{Film}/PlaybackInfo" => HttpAnswer.Json(
            """
            {"MediaSources":[{"Id":"edition1","Protocol":"File","SupportsDirectPlay":true,"Container":"wav","MediaStreams":[
              {"Type":"Subtitle","Index":2,"IsExternal":true,"Language":"rus","Codec":"srt","IsForced":true},
              {"Type":"Subtitle","Index":3,"IsExternal":true,"Language":"rus","Codec":"webvtt","IsHearingImpaired":true},
              {"Type":"Subtitle","Index":4,"IsExternal":true,"Language":"deu","Codec":"ass"}]}]}
            """),
        var target when target.EndsWith("Stream.srt") => HttpAnswer.Json("1\n00:00:01,000 --> 00:00:45,000\nSample\n"),
        var target when target.EndsWith("Stream.ass") => HttpAnswer.Json(
            """
            [Script Info]
            ScriptType: v4.00+
            [Events]
            Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
            Dialogue: 0,0:00:01.00,0:00:45.00,Default,,0,0,0,,Server text
            """),
        var target when target.StartsWith("/Videos/") => HttpAnswer.Part(call, File),
        var target when target.Contains("Views") => HttpAnswer.Json("""{"Items":[]}"""),
        var target when target.Contains("Items") => HttpAnswer.Json(
            $$"""{"Items":[{"Id":"{{Film}}","Name":"Tone","Type":"Movie"}]}"""),
        _ => HttpAnswer.Json("", 404),
    };

    /// <summary>A mono 440 Hz WAV file of more than two blocks the core reads at once.</summary>
    internal static byte[] Tone()
    {
        const int rate = 22050, samples = rate * Seconds;
        using var bytes = new MemoryStream();
        using var writer = new BinaryWriter(bytes);
        writer.Write("RIFF"u8);
        writer.Write(36 + samples * 2);
        writer.Write("WAVEfmt "u8);
        writer.Write(16);
        writer.Write((short)1);
        writer.Write((short)1);
        writer.Write(rate);
        writer.Write(rate * 2);
        writer.Write((short)2);
        writer.Write((short)16);
        writer.Write("data"u8);
        writer.Write(samples * 2);
        for (var i = 0; i < samples; i++)
            writer.Write((short)(Math.Sin(i * 440 * Math.Tau / rate) * 4000));
        return bytes.ToArray();
    }

    private async Task<JellyfinPlayback> PlayAsync()
    {
        if (_service.User is null)
            await _service.SignInAsync(_server.Address, "Ada", "p", remember: false);
        var film = Assert.Single(await _service.RecentAsync());
        var result = await _service.PlayAsync(film);
        Assert.NotNull(result.Playback);
        return result.Playback;
    }

    private static List<string>? _protocols;

    /// <summary>Stands in for <c>mpv_stream_cb_add_ro</c>.</summary>
    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    private static int AddReadOnly(nint mpv, nint protocol, nint userData, nint open)
    {
        if (mpv != 0x1234 || userData != 0 || open == 0 || _protocols!.Count > 0)
            return -4;
        _protocols.Add(Marshal.PtrToStringUTF8(protocol)!);
        return 0;
    }

    [Fact]
    public unsafe void An_engine_gets_the_protocol_once()
    {
        _protocols = [];
        var add = (nint)(delegate* unmanaged[Cdecl]<nint, nint, nint, nint, int>)&AddReadOnly;

        Assert.False(JellyfinStreamProtocol.TryAdd(0, add, out var problem));
        Assert.Equal("libmpv error -4", problem);
        Assert.False(JellyfinStreamProtocol.TryAdd(0x1234, 0, out _));
        Assert.Empty(_protocols);

        Assert.True(JellyfinStreamProtocol.TryAdd(0x1234, add, out problem), problem);
        Assert.Null(problem);
        Assert.Equal(["okpjellyfin"], _protocols);
        Assert.False(JellyfinStreamProtocol.TryAdd(0x1234, add, out _));
    }

    /// <summary>A library without the export, as an older okp-ffi is.</summary>
    [Fact]
    public void A_core_without_the_export_is_refused()
    {
        var older = NativeLibrary.Load(
            OperatingSystem.IsWindows() ? "kernel32.dll" : OperatingSystem.IsMacOS() ? "libSystem.dylib" : "libc.so.6");
        Assert.False(JellyfinStreamProtocol.TryAdd(older, 0x1234, 1, out var problem));
        Assert.Contains("too old", problem);
    }

    [Fact]
    public async Task The_server_is_asked_for_a_stream_only_when_the_engine_can_open_it()
    {
        await _service.SignInAsync(_server.Address, "Ada", "p", remember: false);
        var film = Assert.Single(await _service.RecentAsync());
        var opens = false;
        using var browser = new JellyfinBrowser(_service, () => opens);

        Assert.Null(await browser.PlayAsync(film));
        Assert.Equal(JellyfinBrowser.PlaybackUnavailable, browser.Notice);
        Assert.DoesNotContain(_server.Calls, call => call.Target.Contains("PlaybackInfo"));

        opens = true;
        Assert.True(JellyfinPlayback.IsStream((await browser.PlayAsync(film))?.Playback?.Stream));
    }

    [LibmpvFact]
    public async Task Server_tracks_are_local_to_list_and_keep_their_identity_across_a_reopen()
    {
        var playback = await PlayAsync();
        using var engine = new Engine();
        Assert.True(engine.AddProtocol(out _));
        engine.Open(playback.Stream);
        engine.Until(() => engine.Loaded == 1, "the film loads");
        var tracks = JellyfinMedia.SubtitleTracks(playback.Stream)!;
        Assert.Equal(["Русский · Jellyfin · Forced", "Русский · Jellyfin · SDH", "German · Jellyfin"],
            tracks.Select(track => track.Label));
        Assert.DoesNotContain(_server.Calls, call => call.Target.Contains("/Subtitles/"));
        foreach (var track in tracks)
        {
            var text = JellyfinMedia.SubtitleAsWritten(playback.Stream, track.Index);
            Assert.NotNull(text);
            if (track.Index == 4)
                Assert.Contains("Dialogue:", text);
            engine.Mpv.CommandAsync("sub-add", "memory://" + text, "auto", track.EngineTitle, track.Language);
        }
        engine.Until(() => engine.Mpv.GetPropertyLong("track-list/count") == 4, "all three subtitles load");
        // Asynchronous sub-add commands can complete in any order.
        var titles = Enumerable.Range(0, 4)
            .Where(i => engine.Mpv.GetPropertyString($"track-list/{i}/type") == "sub")
            .Select(i => engine.Mpv.GetPropertyString($"track-list/{i}/title"));
        Assert.Equal(tracks.Select(track => track.EngineTitle).Order(StringComparer.Ordinal), titles.Order(StringComparer.Ordinal));
        engine.Open(playback.Stream);
        engine.Until(() => engine.Loaded == 2, "the film reopens");
        Assert.Equal(tracks.Select(t => t.Key), JellyfinMedia.SubtitleTracks(playback.Stream)!.Select(t => t.Key));
    }

    [LibmpvFact]
    public async Task A_real_engine_plays_and_seeks_a_film_from_the_server()
    {
        var playback = await PlayAsync();
        using var engine = new Engine();
        Assert.True(engine.AddProtocol(out var problem), problem);
        Assert.False(engine.AddProtocol(out _));

        engine.Open(playback.Stream);
        engine.Until(() => engine.Loaded == 1, "the film loads");
        Assert.Equal(Seconds, engine.Mpv.GetPropertyDouble("duration")!.Value, 1);
        Assert.Equal(File.Length, engine.Mpv.GetPropertyLong("file-size"));
        engine.Until(() => engine.Mpv.GetPropertyDouble("time-pos") > 0.5, "the film plays");

        engine.Mpv.CommandAsync("seek", "50", "absolute+exact");
        engine.Until(() => engine.Mpv.GetPropertyDouble("time-pos") is > 50.3 and < Seconds, "the film plays after a seek");
        Assert.Empty(engine.Errors);

        var media = _server.Calls.Where(call => call.Target.StartsWith("/Videos/")).ToList();
        Assert.NotEmpty(media);
        Assert.All(media, call => Assert.Contains(Token, call.Authorization));
        Assert.All(_server.Calls, call => Assert.DoesNotContain(Token, call.Target));
        Assert.DoesNotContain(engine.Log, line => line.Contains(Token) || line.Contains(_server.Address) || line.Contains(Film));
    }

    [LibmpvFact]
    public async Task A_film_reopens_with_a_fresh_grant_and_the_log_can_be_kept_clean_of_it()
    {
        var playback = await PlayAsync();
        var ticket = playback.Stream["okpjellyfin://".Length..].Split('/')[0];
        using var engine = new Engine();
        Assert.True(engine.AddProtocol(out _));
        engine.Open(playback.Stream);
        engine.Until(() => engine.Loaded == 1, "the film loads");

        int before = _server.Calls.Count;
        engine.Open(playback.Stream);
        engine.Until(() => engine.Loaded == 2 || !engine.Errors.IsEmpty, "the film reopens");

        Assert.Empty(engine.Errors);
        Assert.Equal(2, engine.Loaded);
        var again = _server.Calls.Skip(before).ToList();
        Assert.Contains(again, call => call.Target == $"/Items/{Film}/PlaybackInfo");
        Assert.Contains(again, call => call.Target.StartsWith("/Videos/") && call.Authorization.Contains(Token));
        Assert.Contains(engine.Log, line => line.Contains(ticket)); // libmpv does quote it
        Assert.DoesNotContain(engine.Log, line => JellyfinPlayback.Redact(line).Contains(ticket));
        Assert.DoesNotContain(_log, line => line.Contains(ticket));
    }

    [LibmpvFact]
    public async Task An_engine_without_the_protocol_cannot_open_a_stream()
    {
        var playback = await PlayAsync();
        using var engine = new Engine();
        engine.Open(playback.Stream);
        engine.Until(() => engine.Errors.Count == 1, "the open fails");
        Assert.Equal(0, engine.Loaded);
    }

    [LibmpvFact]
    public async Task An_engine_closes_cleanly_after_the_account_is_gone()
    {
        var playback = await PlayAsync();
        var engine = new Engine();
        Assert.True(engine.AddProtocol(out _));
        engine.Open(playback.Stream);
        engine.Until(() => engine.Loaded == 1, "the film loads");

        _service.Dispose(); // frees the client under the open stream
        engine.Mpv.CommandAsync("seek", "50", "absolute+exact");
        await Task.Run(engine.Dispose).WaitAsync(TimeSpan.FromSeconds(20));

        Assert.False(engine.AddProtocol(out _));
    }

    /// <summary>An engine without a window or a sound device, set up through the app's own wrapper.</summary>
    internal sealed class Engine : IDisposable
    {
        private int _loaded;

        public Engine()
        {
            foreach (var (name, value) in new[] { ("vo", "null"), ("ao", "null"), ("config", "no"), ("keep-open", "yes") })
                Mpv.SetOption(name, value);
            Mpv.FileLoaded += (_, _) => Interlocked.Increment(ref _loaded);
            Mpv.EndFile += (_, reason) =>
            {
                if (reason == MpvEndFileReason.Error)
                    Errors.Enqueue(reason);
            };
            Mpv.LogMessageReceived += (_, prefix, text) => Log.Enqueue($"{prefix}: {text}");
            Mpv.Initialize();
            Mpv.RequestLogMessages(MpvLogLevel.V);
        }

        public MpvContext Mpv { get; } = new();

        public int Loaded => Volatile.Read(ref _loaded);

        public ConcurrentQueue<MpvEndFileReason> Errors { get; } = new();

        public ConcurrentQueue<string> Log { get; } = new();

        public bool AddProtocol(out string? problem)
        {
            string? why = null;
            var added = Mpv.AddStreamProtocol((mpv, add) => JellyfinStreamProtocol.TryAdd(mpv, add, out why));
            problem = why;
            return added;
        }

        public void Open(string location) => Mpv.Loadfile(location);

        public void Until(Func<bool> condition, string what)
        {
            var clock = Stopwatch.StartNew();
            while (!condition())
            {
                if (clock.Elapsed > TimeSpan.FromSeconds(30))
                    Assert.Fail($"Timed out: {what}.\n{string.Join("", Log)}");
                Thread.Sleep(10);
            }
        }

        public void Dispose() => Mpv.Dispose();
    }

    private sealed class NoStore : IJellyfinSessionStore
    {
        public JellyfinSavedSession? Load() => null;

        public bool Save(JellyfinSavedSession session) => false;

        public bool Forget() => true;
    }
}
