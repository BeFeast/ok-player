using System.Collections.Concurrent;
using System.Text;
using System.Text.Json;
using OkPlayer.Mpv;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Karaoke through the real core, with a separation service on this computer.</summary>
public sealed class KaraokeSessionTests : IDisposable
{
    private const string Token = "a-long-service-token-1234";
    private const string Song = """[{"id":1,"type":"audio","selected":true}]""";
    private const string Upload = "POST /jobs/upload";
    private const string CancelJob = "POST /jobs/7/cancel";

    private readonly MediaScratch _files = new();
    private readonly LoopbackServer _service;
    private readonly ManualResetEventSlim _answersUploads = new(true);
    private readonly ConcurrentQueue<IReadOnlyList<string>> _commands = new();
    private readonly ConcurrentQueue<string> _log = new();
    private KaraokeSession _karaoke;
    private volatile string _tracks = Song;
    private volatile bool _finishes = true;
    private volatile bool _breaks;
    private byte[] _stem = Encoding.ASCII.GetBytes("stem");

    static KaraokeSessionTests() => MpvContext.SetLibraryPath(LibmpvFactAttribute.Path);

    public KaraokeSessionTests()
    {
        _service = new LoopbackServer(Answer);
        _files.Write("song.mp3", "song");
        _files.Write("other.mp3", "other");
        _karaoke = Open();
    }

    public void Dispose()
    {
        _answersUploads.Set();
        _karaoke.Dispose();
        _service.Dispose();
        _files.Dispose();
    }

    private KaraokeSession Open()
    {
        var karaoke = new KaraokeSession(_files.Path, _files.File("cache"), () => null, _log.Enqueue);
        karaoke.Attach(() => _tracks, _commands.Enqueue);
        return karaoke;
    }

    private HttpAnswer Answer(HttpCall call)
    {
        if (call.Authorization != $"Bearer {Token}")
            return HttpAnswer.Json("", 401);
        switch ($"{call.Method} {call.Target}")
        {
            case "GET /me":
                return HttpAnswer.Json("""{"state":"machine_bearer"}""");
            case Upload:
                _answersUploads.Wait();
                return Job("separating");
            case "GET /jobs/7/status":
                return Job(_finishes ? "completed" : "separating");
            case CancelJob:
                return HttpAnswer.Json("{}");
            case "GET /share/tok/karaoke.mp3" when _breaks:
                throw new IOException("The connection breaks.");
            case "GET /share/tok/karaoke.mp3" or "GET /share/tok/vocals.mp3":
                return new HttpAnswer(200, _stem);
            case "GET /share/tok/lyrics.lrc":
                return HttpAnswer.Json("[00:01.00]One\n[00:02.00]Two\n");
            default:
                return HttpAnswer.Json("", 404);
        }

        static HttpAnswer Job(string status) =>
            HttpAnswer.Json($$"""{"id":7,"job_token":"tok","status":"{{status}}","progress":40}""");
    }

    private bool Saw(string call) => _service.Calls.Any(seen => $"{seen.Method} {seen.Target}" == call);

    private async Task UntilAsync(Func<bool> condition, string what)
    {
        for (var start = DateTime.UtcNow; !condition(); await Task.Delay(10))
            Assert.True(DateTime.UtcNow - start < TimeSpan.FromSeconds(40), $"No {what}: {_karaoke.View}");
    }

    private Task UntilAsync(KaraokeState state) => UntilAsync(() => _karaoke.View.State == state, state.ToString());

    private async Task PlayAsync(string song = "song.mp3", string token = Token)
    {
        Assert.Null(await _karaoke.SaveServiceAsync(_service.Address, token));
        _karaoke.Leave();
        await _karaoke.ObserveAsync(_files.File(song), "Song", isPrivate: false);
        Assert.Equal(KaraokeState.Idle, _karaoke.View.State);
    }

    private string[] Kept() => Directory.Exists(_files.File("cache/karaoke"))
        ? Directory.GetFileSystemEntries(_files.File("cache/karaoke")) : [];

    [Fact]
    public async Task A_song_is_sent_when_asked_for_and_then_plays_without_its_voice()
    {
        await PlayAsync();
        Assert.Empty(_service.Calls);
        var shown = new ConcurrentQueue<KaraokeView>();
        var finished = 0;
        _karaoke.Changed += () => shown.Enqueue(_karaoke.View);
        _karaoke.FinishedChanged += () => finished++;

        await _karaoke.StartAsync();
        await UntilAsync(KaraokeState.Ready);
        await UntilAsync(() => !_commands.IsEmpty, "command");

        Assert.Contains(shown, view => view is { State: KaraokeState.Processing, Progress: 0.4, CanCancel: true, Message: not null });
        Assert.True(_karaoke.View.IsOn);
        var add = Assert.Single(_commands);
        Assert.Equal(["audio-add", "select"], [add[0], add[2]]);
        Assert.True(KaraokeSession.IsStem(external: true, add[3])); // or the list of tracks and History would take it for one
        Assert.Equal(_stem, File.ReadAllBytes(add[1]));
        Assert.Equal((_files.File("song.mp3"), "[00:01.00]One\n[00:02.00]Two\n"), _karaoke.Lyrics);
        Assert.Equal(1, finished);
        Assert.True(_karaoke.TakeTouchedAudio());
        Assert.False(_karaoke.TakeTouchedAudio());
    }

    [Fact]
    public async Task The_voice_and_the_original_are_what_the_engine_is_told_to_play()
    {
        await PlayAsync();
        await _karaoke.StartAsync();
        await UntilAsync(() => !_commands.IsEmpty, "command");
        _tracks = Tracks(selected: 2, stems: 1);

        Task first = _karaoke.SetVocalLevelAsync(5);
        await Task.WhenAll(first, _karaoke.SetVocalLevelAsync(20), _karaoke.SetVocalLevelAsync(35));
        await UntilAsync(() => _commands.Count == 2, "vocals");
        Assert.True(KaraokeSession.IsStem(external: true, _commands.Last()[3]));
        _tracks = Tracks(selected: 2, stems: 2);
        await UntilAsync(() => _commands.Count == 3, "mix");
        Assert.Contains("volume=0.35", _commands.Last()[2]);
        await _karaoke.SetModeAsync(KaraokeMode.Original);

        Assert.Equal(["set", "file-local-options/lavfi-complex", "[aid1]anull[ao]"], _commands.Last());
        Assert.False(_karaoke.View.IsOn);
        Assert.NotNull(_karaoke.View.AudioGraph);
    }

    private static string Tracks(int selected, int stems) => JsonSerializer.Serialize(
        new[] { null, "Karaoke instrumental", "Karaoke vocals" }.Take(stems + 1).Select((title, i) => new
        {
            id = i + 1, type = "audio", title, external = title is not null, selected = i + 1 == selected,
        }));

    [Fact]
    public async Task The_second_time_a_song_comes_from_this_computer()
    {
        await PlayAsync();
        await _karaoke.StartAsync();
        await UntilAsync(KaraokeState.Ready);
        string[] songs = [_files.File("song.mp3"), _files.File("other.mp3"), "https://example.test/song.mp3"];
        Assert.Equal([songs[0]], await _karaoke.FinishedAsync(songs));
        _karaoke.Dispose();
        int calls = _service.Calls.Count;

        _karaoke = Open();
        await _karaoke.ObserveAsync(songs[0], "Song", isPrivate: true);
        await _karaoke.StartAsync();
        await UntilAsync(KaraokeState.Ready);

        Assert.Equal(calls, _service.Calls.Count);
        Assert.Contains("keeps its own", await _karaoke.ClearCacheAsync());
        _karaoke.Leave();
        Assert.Equal("Karaoke of 1 song removed", await _karaoke.ClearCacheAsync());
        Assert.Empty(await _karaoke.FinishedAsync(songs));
        Assert.Empty(Kept());
    }

    [Fact]
    public async Task Cancel_another_song_and_a_private_session_end_the_job_on_the_service()
    {
        _finishes = false;
        Func<Task>[] ends =
        [
            _karaoke.CancelAsync,
            () => { _karaoke.Leave(); return Task.CompletedTask; },
            () => _karaoke.SetPrivateAsync(true),
        ];
        foreach (var end in ends)
        {
            _service.Calls.Clear();
            await PlayAsync();
            await _karaoke.StartAsync();
            await UntilAsync(KaraokeState.Processing);

            await end();

            Assert.False(_karaoke.View.CanCancel);
            await UntilAsync(() => Saw(CancelJob), CancelJob);
        }
        Assert.Empty(_commands);
        Assert.Empty(Kept());
    }

    [Fact]
    public async Task The_next_song_gets_nothing_of_the_one_before()
    {
        _answersUploads.Reset();
        await PlayAsync();
        await _karaoke.StartAsync();
        await UntilAsync(() => Saw(Upload), Upload);

        _karaoke.Leave();
        Task observed = _karaoke.ObserveAsync(_files.File("other.mp3"), "Other", isPrivate: false);
        _answersUploads.Set();
        await observed;
        await UntilAsync(() => Saw(CancelJob), CancelJob);

        await Task.Delay(400); // a poll would have come by now
        Assert.Equal(KaraokeState.Idle, _karaoke.View.State);
        Assert.Null(_karaoke.Lyrics);
        Assert.Empty(_commands);
    }

    [Fact]
    public async Task Requests_for_a_song_that_is_gone_are_dropped()
    {
        using var asked = new ManualResetEventSlim();
        using var answer = new ManualResetEventSlim();
        _karaoke.Attach(() => { asked.Set(); answer.Wait(); return _tracks; }, _commands.Enqueue);
        Task observed = _karaoke.ObserveAsync(_files.File("song.mp3"), "Song", isPrivate: false);
        await UntilAsync(() => asked.IsSet, "question to the engine"); // which takes its time

        _karaoke.Leave();
        answer.Set();
        await observed;
        await _karaoke.SetPrivateAsync(false); // shows what the core has now

        Assert.Equal(KaraokeState.Unavailable, _karaoke.View.State);
    }

    [Theory]
    [InlineData(true, Token, "Karaoke service is unreachable")]
    [InlineData(false, "wrong", "Karaoke service refused access")]
    public async Task A_broken_connection_and_a_wrong_token_are_told_and_leave_nothing(bool breaks, string token, string message)
    {
        _breaks = breaks;
        await PlayAsync(token: token);

        await _karaoke.StartAsync();
        await UntilAsync(KaraokeState.Failed);

        Assert.Equal(message, _karaoke.View.Message);
        Assert.True(_karaoke.View.CanStart);
        Assert.Empty(_commands);
        Assert.Empty(Kept());
    }

    [Fact]
    public async Task Closing_the_player_waits_until_the_service_knows()
    {
        _finishes = false;
        await PlayAsync();
        await _karaoke.StartAsync();
        await UntilAsync(KaraokeState.Processing);

        _karaoke.Dispose();

        Assert.True(Saw(CancelJob));
        Assert.Empty(Kept());
    }

    [Fact]
    public async Task A_restart_that_fails_leaves_karaoke_usable()
    {
        _finishes = false;
        await PlayAsync();
        await _karaoke.StartAsync();
        await UntilAsync(KaraokeState.Processing);

        _karaoke.Stop();

        Assert.True(Saw(CancelJob));
        await UntilAsync(KaraokeState.Cancelled);
        _finishes = true;
        await _karaoke.StartAsync();
        await UntilAsync(KaraokeState.Ready);
    }

    [Fact]
    public async Task Without_a_service_nothing_is_sent_and_the_viewer_is_told_where_to_name_one()
    {
        await _karaoke.ObserveAsync(_files.File("song.mp3"), "Song", isPrivate: false);
        await _karaoke.StartAsync();
        await UntilAsync(KaraokeState.Failed);

        Assert.False(_karaoke.View.Configured);
        Assert.Contains("Settings", _karaoke.View.Detail);
    }

    [Fact]
    public async Task The_service_is_checked_kept_and_tested_and_its_token_stays_in_the_core()
    {
        Assert.Contains("http", await _karaoke.SaveServiceAsync("example.test", Token));
        Assert.False(_karaoke.Service.HasToken);
        Assert.Null(await _karaoke.SaveServiceAsync(_service.Address + "/", Token));
        Assert.Null(await _karaoke.SaveServiceAsync(_service.Address, "")); // a blank box keeps it

        await _karaoke.TestServiceAsync();
        await UntilAsync(() => _karaoke.Service.Connection == KaraokeConnection.Connected, "connection");

        Assert.Equal((_service.Address, "••••1234"), (_karaoke.Service.ServiceUrl, _karaoke.Service.TokenHint));
        Assert.DoesNotContain(Token, _karaoke.Service.ToString());
        Assert.Null(await _karaoke.SaveServiceAsync(_service.Address, null, removeToken: true));
        Assert.False(_karaoke.Service.HasToken);
        Assert.Empty(_log);
    }

    /// <summary>As the Windows app does it: an engine of its own, further tracks of the same file, and a filter graph.
    /// </summary>
    [LibmpvFact]
    public async Task A_real_engine_plays_on_from_the_same_place()
    {
        _stem = MediaScratch.Tone(60);
        File.WriteAllBytes(_files.File("song.wav"), MediaScratch.Tone(60));
        File.WriteAllBytes(_files.File("next.wav"), MediaScratch.Tone(60));
        using var engine = new MpvContext();
        engine.SetOption("ao", "null");
        engine.SetOption("vo", "null");
        engine.Initialize();
        _karaoke.Attach(() => engine.GetPropertyString("track-list"), command => engine.CommandAsync([.. command]));
        engine.Loadfile(_files.File("song.wav"));
        await UntilAsync(() => engine.GetPropertyDouble("time-pos") > 0.2, "sound");
        engine.CommandAsync("seek", "20", "absolute");
        await UntilAsync(() => engine.GetPropertyDouble("time-pos") > 20.2, "seek");
        await PlayAsync("song.wav");

        await _karaoke.StartAsync();
        await UntilAsync(() => Selected() == "2", "instrumental");
        await PlaysOnAsync();
        await _karaoke.SetVocalLevelAsync(35);
        await UntilAsync(() => Selected() == "2 3", "mix");
        await PlaysOnAsync();
        await _karaoke.SetModeAsync(KaraokeMode.Original);
        await UntilAsync(() => Selected() == "1", "original");
        await PlaysOnAsync();
        Assert.True(_karaoke.View.CanBlend is false && _karaoke.View.BlendNote is null);
        await _karaoke.SetModeAsync(KaraokeMode.Instrumental);
        await UntilAsync(() => Selected() == "2 3", "mix");

        _karaoke.Leave();
        engine.Loadfile(_files.File("next.wav"));
        if (_karaoke.TakeTouchedAudio())
            engine.CommandAsync("set", "aid", "auto");
        await UntilAsync(() => engine.GetPropertyString("path")!.EndsWith("next.wav") && Selected() == "1", "next song");
        Assert.Equal(1, engine.GetPropertyLong("track-list/count"));

        string Selected() => string.Join(' ', Enumerable.Range(0, (int)(engine.GetPropertyLong("track-list/count") ?? 0))
            .Where(i => engine.GetPropertyBool($"track-list/{i}/selected") == true)
            .Select(i => engine.GetPropertyLong($"track-list/{i}/id")));

        async Task PlaysOnAsync()
        {
            double from = engine.GetPropertyDouble("time-pos") ?? 0;
            Assert.InRange(from, 20, 55);
            await UntilAsync(() => engine.GetPropertyDouble("time-pos") > from + 0.3, "sound");
            Assert.EndsWith("song.wav", engine.GetPropertyString("path"));
        }
    }
}
