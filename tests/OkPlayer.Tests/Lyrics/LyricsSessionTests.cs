using System.Net;
using System.Text;
using OkPlayer.Core.Lyrics;

namespace OkPlayer.Tests.Lyrics;

/// <summary>When LRCLIB may be asked, and what becomes of its answers. No test here reaches the real LRCLIB.</summary>
public sealed class LyricsSessionTests : IDisposable
{
    private const string Synced = """{"trackName":"Song","artistName":"Singer","duration":200,"instrumental":false,"syncedLyrics":"[00:01.00] one\n[00:02.00] two","plainLyrics":"one\ntwo"}""";

    private readonly string _folder = Directory.CreateTempSubdirectory("okp-lyrics-").FullName;
    private readonly FakeLrcLib _server = new();
    private readonly LyricsSession _lyrics;

    public LyricsSessionTests() => _lyrics = NewSession();

    public void Dispose()
    {
        _lyrics.Dispose();
        Directory.Delete(_folder, recursive: true);
    }

    private LyricsSession NewSession() => new(Path.Combine(_folder, "cache"), "1.0", _server);

    private LyricsTrack Track(string file = "song.flac", string? title = "Song", string? artist = "Singer", double seconds = 200)
        => new(Path.Combine(_folder, file), title, artist, "Album", seconds);

    private static LyricsTrack Stream(string? title) => new("https://radio.example/live.mp3", title, "Singer", null, 0);

    private int Kept => Directory.Exists(Path.Combine(_folder, "cache"))
        ? Directory.GetFiles(Path.Combine(_folder, "cache")).Length : 0;

    [Fact]
    public async Task Opening_the_panel_asks_nobody_and_offers_to_look_online()
    {
        await _lyrics.ObserveAsync(Track(), isPrivate: false);

        Assert.Empty(_server.Requests);
        Assert.Equal(LyricsState.Missing, _lyrics.View.State);
        Assert.Equal("No lyrics found for this track", _lyrics.View.Message);
        Assert.Equal("Look up online with LRCLIB or place a matching .lrc file next to the audio file.", _lyrics.View.Detail);
        Assert.Equal("Look up online", _lyrics.View.ActionText);
    }

    [Fact]
    public async Task Karaoke_brings_lyrics_for_its_own_song_only()
    {
        LyricsTrack song = Track();
        await _lyrics.ObserveAsync(song, isPrivate: true);

        _lyrics.SetKaraoke(song.Path, "[00:01.00]one\n[00:02.00]two");

        Assert.Equal((LyricsState.Synced, "KARAOKE", LyricsAction.None),
            (_lyrics.View.State, _lyrics.View.Badge, _lyrics.View.Action));
        Assert.Equal(2, _lyrics.View.Sheet.Lines.Count);
        await _lyrics.ObserveAsync(Track("next.flac"), isPrivate: true);
        Assert.Equal(LyricsState.Missing, _lyrics.View.State);
        await _lyrics.ObserveAsync(song, isPrivate: true);
        _lyrics.SetKaraoke(null, null);
        Assert.Equal(LyricsState.Missing, _lyrics.View.State);
        Assert.Empty(_server.Requests);
    }

    [Fact]
    public async Task The_same_lyrics_of_karaoke_again_leave_the_list_as_it_is()
    {
        LyricsTrack song = Track();
        await _lyrics.ObserveAsync(song, isPrivate: true);
        _lyrics.SetKaraoke(song.Path, "[00:01.00]one\n[00:02.00]two");
        LrcDocument sheet = _lyrics.View.Sheet;
        int changed = 0;
        _lyrics.Changed += () => changed++;

        _lyrics.SetKaraoke(song.Path, "[00:01.00]one\n[00:02.00]two"); // the voice was made louder

        Assert.Equal(0, changed);
        Assert.Same(sheet, _lyrics.View.Sheet);
        _lyrics.SetKaraoke(song.Path, "[00:01.00]other");
        Assert.Equal("other", Assert.Single(_lyrics.View.Sheet.Lines).Text);
    }

    [Fact]
    public async Task The_lyrics_file_of_the_viewer_comes_before_those_of_karaoke()
    {
        File.WriteAllText(Path.Combine(_folder, "song.lrc"), "[00:01.00]mine");
        await _lyrics.ObserveAsync(Track(), isPrivate: false);

        _lyrics.SetKaraoke(Track().Path, "[00:01.00]theirs");

        Assert.Equal("mine", Assert.Single(_lyrics.View.Sheet.Lines).Text);
        Assert.Null(_lyrics.View.Badge);
    }

    [Fact]
    public async Task The_next_song_and_late_tags_ask_nobody_either()
    {
        _server.Reply(Synced);
        await _lyrics.ObserveAsync(Track(), false);
        await _lyrics.LookUpAsync();
        Assert.Single(_server.Requests);

        _lyrics.Reset();
        await _lyrics.ObserveAsync(Track("next.flac", title: null), false);
        await _lyrics.ObserveAsync(Track("next.flac", title: "Next"), false);
        await _lyrics.ObserveAsync(Track("next.flac", title: "Next", seconds: 90), false);

        Assert.Single(_server.Requests); // the consent was for the first song
        Assert.Equal(LyricsAction.LookUp, _lyrics.View.Action);
    }

    [Fact]
    public async Task The_button_asks_once_for_this_song_and_keeps_the_answer()
    {
        _server.Reply(Synced);
        await _lyrics.ObserveAsync(Track(), false);
        await _lyrics.LookUpAsync();

        string request = Assert.Single(_server.Requests);
        Assert.Equal("https://lrclib.net/api/get?artist_name=Singer&track_name=Song&album_name=Album&duration=200", request);
        Assert.Equal((LyricsState.Synced, "LRCLIB"), (_lyrics.View.State, _lyrics.View.Badge));
        Assert.Equal(["one", "two"], _lyrics.View.Sheet.Lines.Select(line => line.Text));
        Assert.Null(_lyrics.View.ActionText);

        using LyricsSession later = NewSession();
        await later.ObserveAsync(Track(), isPrivate: true); // reading what is here is no trace and no request
        Assert.Equal((LyricsState.Synced, "CACHED"), (later.View.State, later.View.Badge));
        Assert.Single(_server.Requests);
    }

    [Fact]
    public async Task A_file_next_to_the_song_comes_first_and_needs_no_button()
    {
        File.WriteAllText(Path.Combine(_folder, "song.lrc"), "[00:05.00] mine");
        await _lyrics.ObserveAsync(Track(), false);
        await _lyrics.LookUpAsync();

        Assert.Empty(_server.Requests);
        Assert.Equal("mine", Assert.Single(_lyrics.View.Sheet.Lines).Text);
        Assert.Equal((null, LyricsAction.None), (_lyrics.View.Badge, _lyrics.View.Action));
    }

    [Theory]
    [InlineData(new byte[] { 0xCF, 0xE5, 0xF1, 0xED, 0xFF })] // Windows-1251
    [InlineData(new byte[0])]
    public async Task A_file_that_cannot_be_read_is_not_a_missing_one(byte[] content)
    {
        File.WriteAllBytes(Path.Combine(_folder, "song.lrc"), content);
        await _lyrics.ObserveAsync(Track(), false);

        Assert.Equal((LyricsState.Invalid, LyricsAction.None), (_lyrics.View.State, _lyrics.View.Action));
    }

    [Fact]
    public async Task A_song_without_a_title_is_not_looked_up_by_its_file_name()
    {
        await _lyrics.ObserveAsync(Track("Singer - Song.flac", title: null), false);
        await _lyrics.LookUpAsync();

        Assert.Empty(_server.Requests);
        Assert.Null(_lyrics.View.ActionText);
        Assert.Equal("Place a matching .lrc file next to the audio file.", _lyrics.View.Detail);
    }

    [Fact]
    public async Task A_private_session_offers_nothing_and_says_why()
    {
        await _lyrics.ObserveAsync(Track(), isPrivate: true);
        await _lyrics.LookUpAsync();

        Assert.Empty(_server.Requests);
        Assert.Null(_lyrics.View.ActionText);
        Assert.Equal("Online lyrics lookup is disabled in a private session", _lyrics.View.Message);

        _lyrics.SetPrivate(false);
        Assert.Equal(LyricsAction.LookUp, _lyrics.View.Action);
    }

    [Fact]
    public async Task An_answer_after_a_private_session_began_is_neither_shown_nor_kept()
    {
        await _lyrics.ObserveAsync(Track(), false);
        Task lookUp = await StartLookUpAsync();

        _lyrics.SetPrivate(true);
        _server.Release(Synced);
        await lookUp;

        Assert.Equal((LyricsState.Missing, LyricsAction.None), (_lyrics.View.State, _lyrics.View.Action));
        Assert.Equal(0, Kept);
    }

    [Fact]
    public async Task An_answer_for_the_previous_song_is_neither_shown_nor_kept()
    {
        await _lyrics.ObserveAsync(Track(), false);
        Task lookUp = await StartLookUpAsync();

        _lyrics.Reset();
        await _lyrics.ObserveAsync(Track("next.flac", title: "Next"), false);
        _server.Release(Synced);
        await lookUp;

        Assert.Equal((LyricsState.Missing, LyricsAction.LookUp), (_lyrics.View.State, _lyrics.View.Action));
        Assert.Equal(0, Kept);
    }

    [Fact]
    public async Task On_a_stream_other_tags_are_another_song()
    {
        _server.Reply($"[{Synced}]"); // no length, so it is a search
        await _lyrics.ObserveAsync(Stream("Song"), false);
        await _lyrics.LookUpAsync();
        Assert.Equal(LyricsState.Synced, _lyrics.View.State);

        await _lyrics.ObserveAsync(Stream("Next"), false);

        Assert.Equal((LyricsState.Missing, LyricsAction.LookUp), (_lyrics.View.State, _lyrics.View.Action));
        Assert.Single(_server.Requests);
    }

    [Fact]
    public async Task Cancel_stops_the_lookup_and_leaves_the_button()
    {
        await _lyrics.ObserveAsync(Track(), false);
        Task lookUp = await StartLookUpAsync();
        Assert.Equal("Cancel", _lyrics.View.ActionText);

        _lyrics.CancelLookUp();
        _server.Release(Synced);
        await lookUp;

        Assert.Equal(("Lyrics lookup cancelled", "Look up online"), (_lyrics.View.Message, _lyrics.View.ActionText));
        Assert.Equal(0, Kept);
    }

    [Fact]
    public async Task Not_found_and_no_answer_differ_and_both_can_be_tried_again()
    {
        await _lyrics.ObserveAsync(Track(), false);

        _server.Reply("""{"code":404}""", HttpStatusCode.NotFound).Reply("[]");
        await _lyrics.LookUpAsync();
        Assert.Equal((LyricsState.NotFound, "No lyrics found on LRCLIB", "Try again"),
            (_lyrics.View.State, _lyrics.View.Message, _lyrics.View.ActionText));

        _server.Fail(new HttpRequestException("offline"));
        await _lyrics.LookUpAsync();
        Assert.Equal((LyricsState.Failed, "Online lyrics lookup failed", "Try again"),
            (_lyrics.View.State, _lyrics.View.Message, _lyrics.View.ActionText));

        _server.Reply("busy", HttpStatusCode.ServiceUnavailable);
        await _lyrics.LookUpAsync();
        Assert.Equal(LyricsState.Failed, _lyrics.View.State);

        _server.Reply("<html>sign in to this network</html>");
        await _lyrics.LookUpAsync();
        Assert.Equal(LyricsState.Failed, _lyrics.View.State);

        _server.Fail(new TaskCanceledException("timeout"));
        await _lyrics.LookUpAsync();
        Assert.Equal((LyricsState.Failed, "Lyrics lookup timed out"), (_lyrics.View.State, _lyrics.View.Message));
        Assert.Equal(0, Kept);

        _server.Reply(Synced);
        await _lyrics.LookUpAsync();
        Assert.Equal(LyricsState.Synced, _lyrics.View.State);
    }

    [Fact]
    public async Task The_search_prefers_times_then_names_then_length()
    {
        _server.Reply("", HttpStatusCode.NotFound).Reply("""
            [{"trackName":"Song","artistName":"Singer","duration":200,"instrumental":true,"syncedLyrics":null,"plainLyrics":null},
             {"trackName":"Song","artistName":"Singer","duration":200,"instrumental":false,"syncedLyrics":null,"plainLyrics":"plain"},
             {"trackName":"Other","artistName":"Nobody","duration":200,"instrumental":false,"syncedLyrics":"[00:01.00] other song","plainLyrics":null},
             {"trackName":"Song","artistName":"Singer","duration":260,"instrumental":false,"syncedLyrics":"[00:01.00] live","plainLyrics":null},
             {"trackName":"song","artistName":"singer","duration":201,"instrumental":false,"syncedLyrics":"[00:01.00] right","plainLyrics":null}]
            """);
        await _lyrics.ObserveAsync(Track(), false);
        await _lyrics.LookUpAsync();

        Assert.Equal("right", Assert.Single(_lyrics.View.Sheet.Lines).Text);
    }

    [Fact]
    public async Task An_instrumental_song_is_remembered_as_one()
    {
        _server.Reply("""{"trackName":"Song","duration":200,"instrumental":true,"syncedLyrics":null,"plainLyrics":null}""");
        await _lyrics.ObserveAsync(Track(), false);
        await _lyrics.LookUpAsync();
        Assert.Equal((LyricsState.Instrumental, null), (_lyrics.View.State, _lyrics.View.ActionText));

        using LyricsSession later = NewSession();
        await later.ObserveAsync(Track(), false);
        Assert.Equal((LyricsState.Instrumental, "CACHED"), (later.View.State, later.View.Badge));
        Assert.Single(_server.Requests);
    }

    [Fact]
    public async Task Closing_the_player_during_a_lookup_ends_it_quietly()
    {
        await _lyrics.ObserveAsync(Track(), false);
        Task lookUp = await StartLookUpAsync();

        _lyrics.Dispose();
        _server.Release(Synced);
        await lookUp;

        Assert.Equal(0, Kept);
    }

    /// <summary>Press the button and wait until the request is on its way.</summary>
    private async Task<Task> StartLookUpAsync()
    {
        Task arrived = _server.Hold();
        Task lookUp = _lyrics.LookUpAsync();
        await arrived.WaitAsync(TimeSpan.FromSeconds(10));
        Assert.Equal(LyricsState.Searching, _lyrics.View.State);
        return lookUp;
    }

    /// <summary>Counts what would have left the computer. It ignores cancellation, like an answer already on the wire.</summary>
    private sealed class FakeLrcLib : HttpMessageHandler
    {
        private readonly Queue<Func<Task<HttpResponseMessage>>> _replies = new();
        private readonly TaskCompletionSource<string> _held = new(TaskCreationOptions.RunContinuationsAsynchronously);
        private readonly TaskCompletionSource _arrived = new(TaskCreationOptions.RunContinuationsAsynchronously);

        public List<string> Requests { get; } = new();

        public FakeLrcLib Reply(string body, HttpStatusCode status = HttpStatusCode.OK)
        {
            _replies.Enqueue(() => Task.FromResult(Json(body, status)));
            return this;
        }

        public void Fail(Exception error) => _replies.Enqueue(() => Task.FromException<HttpResponseMessage>(error));

        public Task Hold()
        {
            _replies.Enqueue(async () =>
            {
                _arrived.SetResult();
                return Json(await _held.Task, HttpStatusCode.OK);
            });
            return _arrived.Task;
        }

        public void Release(string body) => _held.SetResult(body);

        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancel)
        {
            Requests.Add(request.RequestUri!.AbsoluteUri);
            return _replies.TryDequeue(out var reply) ? reply()
                : Task.FromResult(Json("", HttpStatusCode.NotFound));
        }

        private static HttpResponseMessage Json(string body, HttpStatusCode status)
            => new(status) { Content = new StringContent(body, Encoding.UTF8, "application/json") };
    }
}
