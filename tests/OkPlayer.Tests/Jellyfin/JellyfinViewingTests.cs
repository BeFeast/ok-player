using System.Collections.Concurrent;
using System.Diagnostics;
using System.Text.Json;
using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>What the shared core is told about a film that plays, and when it is told nothing.</summary>
public sealed class JellyfinViewingTests : IDisposable
{
    private const double Length = 7200;
    private static readonly JellyfinPlayback Film = new(FakeJellyfin.Stream, "Half seen", 0);
    private static readonly JellyfinPlayback Other = new("okpjellyfin://other/Jellyfin.mkv", "Other", 0);
    private static readonly TimeSpan Soon = TimeSpan.FromSeconds(10);

    private readonly string _directory = Directory.CreateTempSubdirectory("okp-viewing").FullName;
    private readonly JellyfinFixture _app;
    private int _retention;
    private FakeJellyfin Core => _app.Core;
    private JellyfinService Service => _app.Service;

    public JellyfinViewingTests()
    {
        _app = new JellyfinFixture(new JellyfinHistoryPlace(_directory, () => _retention));
        Core["visibility"] = request => Policy(viewing: request.TryGetProperty("viewing", out _));
    }

    public void Dispose()
    {
        _app.Dispose();
        Directory.Delete(_directory, recursive: true);
    }

    private static string Policy(bool viewing = true, bool writable = true, bool sync = false, bool pending = false) =>
        JsonSerializer.Serialize(new { libraries = Array.Empty<object>(), viewing, writable, sync, revokePending = pending });

    private sealed record Told(string Stream, double Position, bool Playing, bool Stopped, bool Finished);

    private IReadOnlyList<Told> Observed => [.. Core.Requests("observe").Select(r => new Told(
        r.GetProperty("stream").GetString()!, r.GetProperty("position").GetDouble(), r.GetProperty("playing").GetBoolean(),
        r.GetProperty("stopped").GetBoolean(), r.GetProperty("finished").GetBoolean()))];

    private static async Task Until(Func<bool> done)
    {
        for (var clock = Stopwatch.StartNew(); !done(); await Task.Delay(5))
            Assert.True(clock.Elapsed < Soon, "It did not happen in time.");
    }

    /// <summary>Signed in, with a film at this place that the core knows about.</summary>
    private async Task WatchAsync(double position = 600)
    {
        await _app.SignInAsync();
        Service.Watch(Film);
        Service.Observe(position, Length, playing: true);
        await Until(() => Observed.Count == 1);
    }

    /// <summary>The playhead is there, and the player is done with the answer of the core, which refuses it. Without a window
    /// that takes place on another thread, also after the request was seen, and step by step.</summary>
    private async Task RefusedAsync(double position, bool playing)
    {
        int done = 0;
        void Done() => Interlocked.Increment(ref done);
        Service.ViewingChanged += Done; // the last step
        Service.Observe(position, Length, playing);
        await Until(() => Volatile.Read(ref done) > 0);
        Service.ViewingChanged -= Done;
    }

    /// <summary>The server is away when the private session begins (#1673): the film goes on, and nobody hears of it.</summary>
    [Fact]
    public async Task A_film_in_a_private_session_without_a_policy_is_not_reported()
    {
        await WatchAsync();
        Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");
        _app.Private = true;
        await Assert.ThrowsAsync<JellyfinException>(Service.PrivateChangedAsync);
        int before = Observed.Count;

        Service.Observe(700, Length, playing: true);
        Service.Observe(800, Length, playing: false);
        Service.StopWatching();
        Service.Watch(Other);
        Service.Observe(10, Length, playing: true);
        Service.StopWatching();
        Assert.True(Service.Saved(Soon));
        Assert.Equal(before, Observed.Count);

        _app.Private = false;
        await Assert.ThrowsAsync<JellyfinException>(Service.PrivateChangedAsync);
        Assert.Equal("Progress sharing waits for your Jellyfin server.", Service.ReportingSummary);
        Assert.False(Service.CanChangeSync);
    }

    /// <summary>The first of two policies gets through, and the second does not.</summary>
    [Fact]
    public Task Nothing_of_an_earlier_policy_stays_when_a_later_one_fails() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        using var release = new ManualResetEventSlim();
        int asked = 0;
        Core["visibility"] = _ =>
        {
            release.Wait(Soon);
            return Interlocked.Increment(ref asked) == 1 ? Policy(sync: true) : FakeJellyfin.Error("Unreachable.");
        };
        _app.Private = true;
        Task first = Service.PrivateChangedAsync();
        _app.Private = false;
        Task second = Service.PrivateChangedAsync();
        release.Set();
        foreach (Task one in new[] { first, second })
            await Record.ExceptionAsync(() => one);

        Assert.True(Service.AwaitsServer);
        Assert.False(Service.CanChangeSync);
        Assert.False(Service.SyncEnabled);
        Assert.Null(Service.PlaylistProfile);
    });

    [Fact]
    public async Task A_title_of_a_queue_that_came_back_is_followed_from_its_first_play()
    {
        var back = new JellyfinPlayback("okpjellyfin://back/Jellyfin.mkv", "Back", 77.5) { FromPlaylist = true };
        await _app.SignInAsync();
        int saved = 0;
        Service.ViewingSaved += () => Interlocked.Increment(ref saved);
        Service.Watch(back);
        Service.Observe(77.5, Length, playing: false); // it is only shown
        Service.SetPlaying(false);
        Service.StopWatching();
        await _app.SettleAsync();
        Assert.Empty(Observed);

        Service.Watch(back);
        Service.Observe(77.5, Length, playing: false);
        Service.Observe(78, Length, playing: true);
        Service.Observe(500, Length, playing: false); // from now on a pause counts too
        Service.StopWatching(); // another film opens
        await Until(() => Volatile.Read(ref saved) == 1);
        Assert.Equal(new Told(back.Stream, 78, true, false, false), Observed[0]);
        Assert.Equal(new Told(back.Stream, 500, false, true, false), Observed[^1]);
    }

    [Theory]
    [InlineData("okpjellyfin://p/Music.flac", false)] // a song of a saved playlist
    [InlineData("okpjellyfin://p/Jellyfin.mkv", true)]
    public async Task Neither_a_song_of_a_queue_nor_a_film_in_a_private_session_is_followed(string stream, bool isPrivate)
    {
        await _app.SignInAsync();
        _app.Private = isPrivate;
        await Service.PrivateChangedAsync();
        Service.Watch(new JellyfinPlayback(stream, "Title", 0) { FromPlaylist = true });
        Service.Observe(100, Length, playing: true);
        Service.StopWatching();
        await _app.SettleAsync();
        Assert.Empty(Observed);
    }

    /// <summary>Holds the answer to an action until <see cref="Release"/>, like a server that does not reply.</summary>
    private sealed class Stuck : IDisposable
    {
        private readonly ManualResetEventSlim _arrived = new(), _release = new();

        public Stuck(FakeJellyfin core, string action, string answer) => core[action] = _ =>
        {
            _arrived.Set();
            _release.Wait(TimeSpan.FromSeconds(30));
            return answer;
        };

        public Task Arrived => Task.Run(() => Assert.True(_arrived.Wait(Soon)));

        public void Release() => _release.Set();

        public void Dispose() => Release();
    }

    // ---- 1. the place is kept and used ----

    [Fact]
    public async Task The_core_is_told_the_position_a_pause_and_the_end_of_watching()
    {
        await WatchAsync(600);
        Service.SetPlaying(false);
        await Until(() => Observed.Count == 2);
        Service.SetPlaying(true);
        await Until(() => Observed.Count == 3);
        Service.Observe(612.5, Length, playing: true);
        Service.StopWatching();
        await Until(() => Observed.Count == 4);

        Assert.Equal(
            [new(Film.Stream, 600, true, false, false), new(Film.Stream, 600, false, false, false),
             new(Film.Stream, 600, true, false, false), new(Film.Stream, 612.5, false, true, false)], Observed);
        Assert.All(Core.Requests("observe"), r => Assert.Equal(Length, r.GetProperty("duration").GetDouble()));
    }

    [Fact]
    public async Task The_core_gets_the_folder_and_the_retention_of_the_history()
    {
        _retention = 30;
        await _app.SignInAsync();
        var viewing = Core.Requests("visibility")[0].GetProperty("viewing");
        Assert.Equal(_directory, viewing.GetProperty("directory").GetString());
        Assert.Equal(30, viewing.GetProperty("retention_days").GetInt32());

        await Service.RetentionChangedAsync(); // another setting changed
        Assert.Empty(Core.Requests("retainviewing"));
        _retention = 7;
        await Service.RetentionChangedAsync();
        Assert.Equal(7, Core.Requests("retainviewing").Single().GetProperty("days").GetInt32());
    }

    [Fact]
    public async Task Playback_starts_at_the_place_the_core_kept()
    {
        await _app.SignInAsync();
        var video = new JellyfinVideo("a1", "Half seen", "Movie", Position: 600);

        Core["play"] = _ => $$"""{"stream":"{{FakeJellyfin.Stream}}","canResume":true,"resumeAt":905.5}""";
        Assert.Equal(905.5, (await Service.PlayAsync(video)).Playback!.Start);
        Core["play"] = _ => $$"""{"stream":"{{FakeJellyfin.Stream}}","canResume":true,"resumeAt":0.0}""";
        Assert.Equal(0, (await Service.PlayAsync(video)).Playback!.Start); // seen to the end here since
    }

    [Fact]
    public async Task A_film_with_several_editions_goes_on_in_the_one_its_place_was_kept_in()
    {
        await _app.SignInAsync();
        Core["history"] = _ => """
            {"items":[],"home":{"continuing":[{"id":"a1","title":"Half seen","kind":"Movie","duration":7200,
            "position":905.5,"progress":0.1,"artwork":false,"multiple":true,"edition":"cut-2"}],"recent":[]}}
            """;
        Core["play"] = _ => $$"""{"stream":"{{FakeJellyfin.Stream}}","canResume":false,"version":"v2","resumeAt":905.5}""";

        var playback = (await Service.PlayAsync((await Service.HomeAsync())!.Continuing.Single())).Playback!;
        Assert.Equal("cut-2", Core.Requests("play").Single().GetProperty("edition").GetString());
        Assert.Equal(905.5, playback.Start);
        Assert.Equal("v2", playback.Version);

        await Service.PlayAsync(playback.Video!, playback.Version); // the stream opens once
        Assert.False(Core.Requests("play")[^1].TryGetProperty("edition", out _));
    }

    [Fact]
    public Task Home_offers_the_kept_place_and_follows_a_stopped_film() => Ui.RunAsync(async () =>
    {
        using var browser = new JellyfinBrowser(Service, () => true);
        double Place() => browser.Current.Sections.Single(s => s.Title == "Continue watching").Entries.Single().Video!.Position;
        await _app.SignInAsync();
        await browser.Background;
        Assert.Equal(900, Place()); // the server says 600

        Core["history"] = _ => FakeJellyfin.Home([FakeJellyfin.Video("a1", "Half seen", position: 1200)], []);
        Service.Watch(Film);
        Service.Observe(1200, Length, playing: true);
        Service.StopWatching();
        await Until(() => Core.Requests("history").Count == 2);
        await browser.Background;
        Assert.Equal(1200, Place());
    });

    [Fact]
    public async Task Every_frame_may_be_observed_but_the_core_is_not_asked_every_time()
    {
        await WatchAsync(600);
        var clock = Stopwatch.StartNew();
        for (int i = 0; i < 60; i++)
        {
            Service.Observe(600 + i / 25.0, Length, playing: true);
            await Task.Delay(5); // long enough for an answer
        }
        Service.StopWatching();
        await Until(() => Observed.Any(told => told.Stopped));

        Assert.InRange(Observed.Count, 2, 3 + (int)clock.Elapsed.TotalSeconds); // 1 a second, not 60
        Assert.Equal(600 + 59 / 25.0, Observed[^1].Position);
    }

    [Theory]
    [InlineData(double.NaN, 7200)]
    [InlineData(-1, 7200)]
    [InlineData(5, 0)]
    [InlineData(5, double.PositiveInfinity)]
    public async Task A_playhead_that_is_not_known_yet_is_not_a_place(double position, double length)
    {
        await _app.SignInAsync();
        Service.Watch(Film);
        Service.Observe(position, length, playing: true);
        Service.StopWatching();
        await Service.RecentAsync(); // everything before it was sent

        Assert.Empty(Observed);
    }

    [Fact]
    public async Task Refreshing_the_libraries_does_not_drop_the_film()
    {
        await WatchAsync();
        var error = await Assert.ThrowsAsync<JellyfinException>(Service.RefreshAsync);
        Assert.Contains("after playback finishes", error.Message);
    }

    /// <summary>A new policy makes the core forget the film, and nothing asks for one, not after the film either.</summary>
    [Fact]
    public async Task A_library_that_is_refused_ends_neither_the_film_nor_its_place()
    {
        await WatchAsync();
        int saved = 0;
        Service.ViewingSaved += () => saved++;
        Core["children"] = _ => FakeJellyfin.Refusal;
        await Assert.ThrowsAsync<JellyfinException>(() => Service.ChildrenAsync("r", "p", 0));
        int before = Observed.Count;
        Service.Observe(700, Length, playing: true);
        Service.StopWatching();
        await Until(() => saved == 1);
        Assert.True(Observed.Count > before);
        Assert.Equal(700, Observed[^1].Position);
        Assert.Single(Core.Requests("visibility"));
    }

    [Fact]
    public async Task Clearing_the_history_clears_the_places_too()
    {
        await Service.ClearViewingAsync("okpjellyfin://parked/Jellyfin.mkv"); // nobody is signed in
        var told = JsonDocument.Parse(Assert.Single(Core.FilmEvents)).RootElement;
        Assert.Equal(("cleared", _directory, false), (told.GetProperty("event").GetString(),
            told.GetProperty("directory").GetString(), told.GetProperty("signed_in").GetBoolean()));
        Assert.Equal("okpjellyfin://parked/Jellyfin.mkv", told.GetProperty("streams")[0].GetString());

        await WatchAsync();
        await Service.ClearViewingAsync();
        Service.Observe(700, Length, playing: true);
        Service.StopWatching(); // the film that was playing leaves nothing either
        await Service.RecentAsync();
        Assert.Single(Core.Requests("clearviewing"));
        Assert.Single(Observed);
    }

    [Fact]
    public async Task The_places_are_gone_before_any_answer_of_a_server()
    {
        await WatchAsync();
        using var release = new ManualResetEventSlim();
        Core["recent"] = _ =>
        {
            release.Wait(Soon);
            return """{"items":[]}""";
        };
        var slow = Service.RecentAsync();
        Service.StopWatching(); // its last place waits behind that request
        var clearing = Service.ClearViewingAsync();
        Assert.Contains(Core.FilmEvents, told => told.Contains("cleared", StringComparison.Ordinal));
        release.Set();
        await slow;
        await clearing;
        Assert.Single(Observed); // and is not sent any more
    }

    [Fact]
    public async Task A_film_that_opens_while_the_places_are_cleared_starts_over()
    {
        await _app.SignInAsync();
        using var release = new ManualResetEventSlim();
        Core["play"] = _ =>
        {
            release.Wait(Soon);
            return $$"""{"stream":"{{Film.Stream}}","resumeAt":2400}""";
        };
        var film = new JellyfinVideo("51d0a6ed629f4ef78fbe19b4c451952b", "Film", "Movie");
        var opening = Service.PlayAsync(film);
        var clearing = Service.ClearViewingAsync();
        release.Set();
        Assert.Equal(0, (await opening).Playback!.Start);
        await clearing;
        Assert.Equal(2400, (await Service.PlayAsync(film)).Playback!.Start);
    }

    [Fact]
    public async Task The_core_hears_which_films_begin_and_where_they_are_in_a_private_session()
    {
        var film = new JellyfinPlayback("okpjellyfin://back/Jellyfin.mkv", "Back", 77.5) { FromPlaylist = true };
        string[] Told()
        {
            string[] told = [.. Core.FilmEvents.Select(text => JsonDocument.Parse(text).RootElement.GetProperty("event").GetString()!)];
            Core.FilmEvents.Clear();
            return told;
        }
        await _app.SignInAsync();
        Core.OnFilmEvent = told => told.GetProperty("event").GetString() != "private" || told.GetProperty("position").GetDouble() > 80;
        Service.Watch(film, begins: false); // the player brought it back
        Assert.Empty(Told());
        _app.Private = true;
        await Service.PrivateChangedAsync();
        Service.Observe(77.5, Length, playing: false);
        Service.Observe(500, Length, playing: false); // sought while it is paused
        Service.Observe(501, Length, playing: false); // known by now
        Assert.Equal(["private", "private"], Told());
        _app.Private = false;
        await Service.PrivateChangedAsync();
        Assert.Equal(["public"], Told());
        Service.Watch(film); // opened anew
        Assert.Equal(["begins"], Told());

        Service.Observe(600, Length, playing: true);
        Service.SetPlaying(false);
        _app.Private = true;
        await Service.PrivateChangedAsync(); // where it is now, before any seek
        var paused = JsonDocument.Parse(Assert.Single(Core.FilmEvents)).RootElement;
        Assert.Equal(("private", 600.0, false), (paused.GetProperty("event").GetString(),
            paused.GetProperty("position").GetDouble(), paused.GetProperty("playing").GetBoolean()));
    }

    /// <summary>One that is only shown there and never plays keeps its place, so the core hears what happens.</summary>
    [Fact]
    public async Task In_the_session_itself_a_film_begins_and_the_core_hears_whether_it_plays()
    {
        _app.FromPrivate = _ => true; // as History says of everything then
        await _app.SignInAsync();
        _app.Private = true;
        await Service.PrivateChangedAsync();
        Core.FilmEvents.Clear();
        Service.Watch(Film);
        Service.Observe(77.5, Length, playing: false);
        JsonElement[] told = [.. Core.FilmEvents.Select(text => JsonDocument.Parse(text).RootElement)];
        Assert.Equal(["begins", "private"], told.Select(film => film.GetProperty("event").GetString()!));
        Assert.Equal((77.5, false), (told[1].GetProperty("position").GetDouble(), told[1].GetProperty("playing").GetBoolean()));
    }

    /// <summary>The next title of a queue of a private session that is over, one chosen in its Up Next, Retry, and what comes
    /// back from under a song.</summary>
    [Theory]
    [InlineData(true, false)]
    [InlineData(true, true)]
    [InlineData(false, false)]
    [InlineData(false, true)]
    public async Task A_film_of_a_private_queue_leaves_no_place_after_the_session(bool begins, bool fromPlaylist)
    {
        var (history, resume) = (new HistoryService(null), new FakeQueueCore().Resume);
        _app.FromPrivate = history.IsPrivate;
        Core["activateplaylist"] = _ => "{}";
        Core["visibility"] = _ => Policy(sync: true);
        await _app.SignInAsync();
        async Task Private(bool on)
        {
            history.Private = _app.Private = on;
            resume.PrivateChanged(on);
            await Service.PrivateChangedAsync();
        }
        await Private(true);
        resume.QueueOpened(privateSession: true);
        await Private(false);
        Assert.True(Service.SyncEnabled);
        Core.FilmEvents.Clear();

        var film = new JellyfinPlayback("okpjellyfin://next/Jellyfin.mkv", "Next", 0) { FromPlaylist = fromPlaylist };
        // The title before it in the queue, or the location it had itself in the session.
        const string Before = "okpjellyfin://before/Jellyfin.mkv";
        var queue = begins ? new Playlist([Before, film.Stream], Before, sort: false)
            : new Playlist([film.Stream], film.Stream, sort: false);
        if (!begins)
        {
            history.Opened(Before, byViewer: true, fromPrivate: true);
            history.Renamed(Before, film.Stream);
        }
        history.Opened(film.Stream, byViewer: true, again: !begins,
            fromPrivate: resume.OpensFromPrivate(
                film.Stream, inQueue: begins, queue, Before, returning: !begins, history.IsFromPrivate(film.Stream)));
        Service.Watch(film, begins);
        Service.Observe(100, Length, playing: true);
        await Service.ActivatePlaylistAsync(new JellyfinPlaylist(Guid.NewGuid(), [film.Stream]));
        Service.Observe(200, Length, playing: true);
        Service.SetPlaying(false);
        await Service.RefreshAsync(); // another policy
        Service.Observe(Length, Length, playing: true);
        Service.ReachedEnd();
        Service.StopWatching();
        await _app.SettleAsync();
        Assert.Empty(Observed);
        var told = JsonDocument.Parse(Assert.Single(Core.FilmEvents)).RootElement;
        Assert.Equal(("private", film.Stream, 0.0, true), (told.GetProperty("event").GetString(), told.GetProperty("stream").GetString(),
            told.GetProperty("position").GetDouble(), told.GetProperty("playing").GetBoolean()));

        // Chosen in the library, on Home or in a saved playlist, it has another location and another queue.
        Core.FilmEvents.Clear();
        var anew = film with { Stream = "okpjellyfin://anew/Jellyfin.mkv" };
        history.Opened(anew.Stream, byViewer: true, fromPrivate: resume.OpensFromPrivate(
            anew.Stream, inQueue: false, queue, film.Stream, returning: false, history.IsFromPrivate(anew.Stream)));
        Service.Watch(anew);
        Service.Observe(300, Length, playing: true);
        await Until(() => Observed.Count == 1);
        Assert.Equal(new Told(anew.Stream, 300, true, false, false), Observed[0]);
        Assert.Equal("begins", JsonDocument.Parse(Assert.Single(Core.FilmEvents)).RootElement.GetProperty("event").GetString());
    }

    /// <summary>The core follows nothing of a session, so a film that was open in it needs another location first.</summary>
    [Fact]
    public async Task A_film_that_was_open_in_a_private_session_needs_a_new_location_to_be_followed()
    {
        await _app.SignInAsync();
        Service.Watch(Film);
        Assert.False(Service.NeedsNewLocation(Film.Stream));
        foreach (bool isPrivate in new[] { true, false }) // in the session it is not followed anyhow
        {
            using var stuck = new Stuck(Core, "visibility", Policy());
            _app.Private = isPrivate;
            var policy = Service.PrivateChangedAsync();
            await stuck.Arrived;
            Assert.Equal(!isPrivate, Service.NeedsNewLocation(Film.Stream)); // also before the server has answered
            stuck.Release();
            await policy;
            Assert.Equal(!isPrivate, Service.NeedsNewLocation(Film.Stream));
        }
        Assert.False(Service.NeedsNewLocation("okpjellyfin://another/Jellyfin.mkv"));

        _app.FromPrivate = _ => true;
        Service.Watch(Film); // the next one of the queue, after the session
        Assert.False(Service.NeedsNewLocation(Film.Stream));
        _app.FromPrivate = _ => false;
        Service.Watch(Film); // chosen on Home since
        Service.Observe(300, Length, playing: true);
        await Until(() => Observed.Count == 1);
    }

    /// <summary>The viewer clicks its card. The first new location may not come, so the next click asks again, and under a
    /// song the core knows already that the place is kept.</summary>
    [Fact]
    public async Task A_film_chosen_after_the_session_asks_until_it_has_a_new_location()
    {
        await _app.SignInAsync();
        _app.Private = true;
        await Service.PrivateChangedAsync();
        Service.Watch(Film);
        Core.FilmEvents.Clear();
        Assert.False(Service.KeepFromNow(Film)); // not in the session
        Assert.Empty(Core.FilmEvents);
        _app.Private = false;
        await Service.PrivateChangedAsync();
        Core.FilmEvents.Clear();

        Assert.True(Service.KeepFromNow(Film));
        Assert.Contains("begins", Assert.Single(Core.FilmEvents));
        Assert.True(Service.NeedsNewLocation(Film.Stream)); // nothing came
        Service.Observe(200, Length, playing: true);
        Assert.True(Service.KeepFromNow(Film));
        await _app.SettleAsync();
        Assert.Empty(Observed);

        var again = Film with { Stream = "okpjellyfin://again/Jellyfin.mkv" };
        Service.Watch(again, begins: false); // from under a song
        Assert.False(Service.NeedsNewLocation(again.Stream));
        Service.Observe(300, Length, playing: true);
        await Until(() => Observed.Count == 1);
        Service.StopWatching();
        Service.Watch(again, begins: false);
        Core.FilmEvents.Clear();
        Assert.False(Service.KeepFromNow(again)); // it is followed at once
        Assert.Contains("begins", Assert.Single(Core.FilmEvents));
    }

    // ---- 2. telling the server ----

    [Fact]
    public async Task Sharing_is_off_until_the_viewer_allows_it()
    {
        Assert.False(Service.CanChangeSync);
        await _app.SignInAsync();
        Assert.False(Service.SyncEnabled);
        Assert.True(Service.CanChangeSync);
        Assert.Equal("Saved to OK Player history. Jellyfin progress sharing is off.", Service.ReportingSummary);
        await Service.SetSyncAsync(false, Service.ConsentScope); // nothing to change
        await Service.SetSyncAsync(true, new object());          // an answer for another account
        Assert.Empty(Core.Requests("consent"));

        await Service.SetSyncAsync(true, Service.ConsentScope);

        Assert.True(Service.SyncEnabled);
        Assert.Equal("Sync on · Only verified single editions can update Jellyfin.", Service.ReportingSummary);
        Assert.True(Core.Requests("consent").Single().GetProperty("enabled").GetBoolean());
        Assert.Empty(Core.Cancelled);
    }

    [Fact]
    public async Task Switching_off_stops_reports_without_waiting_for_the_server()
    {
        Core["visibility"] = _ => Policy(sync: true);
        await WatchAsync();
        using var stuck = new Stuck(Core, "observe", """{"saved":true}""");
        Service.StopWatching(); // the report is on its way
        await stuck.Arrived;
        int asked = Core.Actions.Count;

        var off = Service.SetSyncAsync(false, Service.ConsentScope);

        Assert.Equal([asked], Core.Cancelled); // before any further request
        Assert.False(Service.SyncEnabled);
        Assert.False(off.IsCompleted);
        stuck.Release();
        await off.WaitAsync(Soon);
        Assert.False(Service.SyncEnabled);
        Assert.False(Core.Requests("consent").Single().GetProperty("enabled").GetBoolean());
    }

    /// <summary>It withdraws no location, unlike another policy.</summary>
    [Fact]
    public Task Switching_off_does_not_stop_a_film_that_was_chosen_before_it() => Ui.RunAsync(async () =>
    {
        Core["visibility"] = _ => Policy(sync: true);
        await _app.SignInAsync();
        using var stuck = new Stuck(Core, "play", $$"""{"stream":"{{FakeJellyfin.Stream}}"}""");
        var play = Service.PlayAsync(new JellyfinVideo("a1", "Film", "Movie"));
        await stuck.Arrived;

        var off = Service.SetSyncAsync(false, Service.ConsentScope);
        Assert.False(Service.SyncEnabled);
        stuck.Release();

        Assert.NotNull((await play.WaitAsync(Soon)).Playback);
        await off.WaitAsync(Soon);
    });

    [Theory]
    [InlineData(""","sync":false,"revokePending":true""")]
    [InlineData("")]
    public async Task Switching_off_that_cannot_be_saved_is_said_and_can_be_repeated(string more)
    {
        Core["visibility"] = _ => Policy(sync: true);
        await _app.SignInAsync();
        Core["consent"] = _ => FakeJellyfin.Error("Could not save.", more: more);

        await Assert.ThrowsAsync<JellyfinException>(() => Service.SetSyncAsync(false, Service.ConsentScope));

        Assert.True(Service.RevokePending);
        Assert.False(Service.SyncEnabled);
        Assert.StartsWith("Sharing is paused. Retry saving before quitting", Service.ReportingSummary);
        await Service.SetSyncAsync(true, Service.ConsentScope); // not before the refusal is saved
        Assert.Single(Core.Requests("consent"));
        Core["consent"] = _ => """{"sync":false}""";
        await Service.SetSyncAsync(false, Service.ConsentScope);
        Assert.False(Service.RevokePending);
        Assert.True(Service.CanChangeSync);
    }

    [Theory]
    [InlineData(false, false, "Direct Play · Progress sharing unavailable for this profile.")]
    [InlineData(true, false, "Could not save viewing history for this profile.")]
    public async Task A_history_that_cannot_be_kept_is_explained(bool viewing, bool writable, string summary)
    {
        Core["visibility"] = _ => Policy(viewing, writable, sync: true);
        await _app.SignInAsync();
        Service.Watch(Film);
        Service.Observe(600, Length, playing: true);
        Service.StopWatching();
        await Service.RecentAsync();

        Assert.Equal(summary, Service.ReportingSummary);
        Assert.False(Service.SyncEnabled || Service.CanChangeSync);
        Assert.Empty(Observed);
    }

    [Fact]
    public async Task A_report_the_server_did_not_get_is_said()
    {
        await WatchAsync();
        Core["observe"] = _ => """{"saved":true,"reported":false}""";
        Service.StopWatching();
        await Until(() => Service.Notice is not null);
        Assert.Equal("The Jellyfin edition or progress changed. Your local position is saved.", Service.Notice);
    }

    [Fact]
    public async Task A_place_that_cannot_be_saved_is_said_once()
    {
        await _app.SignInAsync();
        Core["observe"] = _ => FakeJellyfin.Error("Could not save this profile’s Jellyfin history or preference.");
        Service.Watch(Film);
        await RefusedAsync(600, playing: true);
        Service.Observe(601, Length, playing: false); // the core has let go of the stream
        await Service.RecentAsync();

        Assert.StartsWith("Could not save", Service.Notice);
        Assert.Single(Observed);
    }

    [Fact]
    public async Task A_film_the_core_no_longer_follows_is_no_error()
    {
        await _app.SignInAsync();
        Core["observe"] = _ => FakeJellyfin.Error("Check the Jellyfin request and try again.", more: ""","unknown":true""");
        Service.Watch(Film);
        await RefusedAsync(600, playing: true);
        Service.Observe(601, Length, playing: false);
        await Service.RecentAsync();
        Assert.Null(Service.Notice);
        Assert.Single(Observed); // it is not asked again
    }

    /// <summary>As in the window, where the answer and the playhead come to the same thread.</summary>
    [Fact]
    public Task A_pause_before_the_core_has_answered_does_not_ask_it_again_about_a_film_it_let_go() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        using var core = new Stuck(Core, "observe",
            FakeJellyfin.Error("Check the Jellyfin request and try again.", more: ""","unknown":true"""));
        Service.Watch(Film);
        Task refused = RefusedAsync(600, playing: true);
        await core.Arrived;
        Service.Observe(601, Length, playing: false);
        core.Release();
        await refused;
        Service.Observe(602, Length, playing: true);
        await Service.RecentAsync();
        Assert.Null(Service.Notice);
        Assert.Single(Observed);
    });

    [Fact]
    public async Task A_place_that_could_not_be_written_does_not_end_the_film()
    {
        await _app.SignInAsync();
        Func<JsonElement, string> fails = _ => FakeJellyfin.Error("Could not save the place.", more: ""","watching":true""");
        Core["observe"] = fails;
        Service.Watch(Film);
        Service.Observe(600, Length, playing: true);
        await Until(() => Service.Notice is not null);

        Service.DismissNotice();
        Service.Observe(601, Length, playing: false);
        await Service.RecentAsync();
        Assert.Equal(2, Observed.Count);
        Assert.Null(Service.Notice); // it was said already

        Core["observe"] = _ => """{"saved":true}""";
        Service.Observe(602, Length, playing: true);
        await Service.RecentAsync();
        Core["observe"] = fails;
        Service.Observe(603, Length, playing: false);
        await Until(() => Service.Notice is not null); // it had worked in between

        Service.StopWatching();
        await Until(() => Observed.Count == 5);
        Assert.Equal([new(Film.Stream, 603, false, true, false)], Observed.Skip(4));
    }

    // ---- 3. private session ----

    [Fact]
    public async Task A_private_session_keeps_nothing()
    {
        _app.Private = true;
        await _app.SignInAsync();
        Assert.False(Core.Requests("visibility")[0].TryGetProperty("viewing", out _));
        Service.Watch(Film);
        Service.Observe(600, Length, playing: true);
        Service.StopWatching();
        await Service.RecentAsync();

        Assert.Empty(Observed);
        Assert.False(Service.CanChangeSync);
        Assert.Equal("Private Session · No history or progress is saved.", Service.ReportingSummary);
        Assert.Null(await Service.HomeAsync());
    }

    [Fact]
    public async Task A_private_session_switched_on_in_the_middle_of_a_film_drops_it_at_once()
    {
        Core["visibility"] = request => Policy(viewing: request.TryGetProperty("viewing", out _), sync: true);
        await WatchAsync(600);
        using var stuck = new Stuck(Core, "recent", FakeJellyfin.Items());
        var recent = Service.RecentAsync();
        await stuck.Arrived;
        Service.SetPlaying(false); // waits for its turn
        int asked = Core.Actions.Count;

        _app.Private = true;
        var changed = Service.PrivateChangedAsync();
        Assert.Equal([asked], Core.Cancelled);
        _app.Private = false; // even when it was on for a moment only
        Service.Observe(700, Length, playing: true);
        Service.StopWatching();
        stuck.Release();
        await recent;
        await changed;
        await Service.RecentAsync();

        Assert.Equal([new(Film.Stream, 600, true, false, false)], Observed);
    }

    [Fact]
    public async Task Whatever_is_still_waiting_when_the_private_session_starts_is_not_saved()
    {
        await WatchAsync(600);
        using var stuck = new Stuck(Core, "recent", FakeJellyfin.Items());
        var recent = Service.RecentAsync();
        await stuck.Arrived;
        Service.StopWatching();
        _app.Private = true; // and nobody has told the service yet
        stuck.Release();
        await recent;
        await Assert.ThrowsAnyAsync<OperationCanceledException>(Service.RecentAsync);

        Assert.Single(Observed);
    }

    // ---- 4. the last place ----

    [Fact]
    public async Task Another_film_does_not_lose_the_place_in_the_first()
    {
        await WatchAsync(600);
        Service.Observe(640, Length, playing: true);
        Service.Watch(Other);
        Service.Observe(5, 100, playing: true);
        await Until(() => Observed.Count == 3);

        Assert.Equal([new(Film.Stream, 640, false, true, false), new(Other.Stream, 5, true, false, false)], Observed.Skip(1));
    }

    [Fact]
    public async Task Signing_out_saves_the_place_before_the_logout()
    {
        await WatchAsync(600);
        Service.Observe(640, Length, playing: true);
        await Service.SignOutAsync();
        await Service.Retiring;

        Assert.Equal(["observe", "logout"], Core.Actions.TakeLast(2));
        Assert.Equal(new(Film.Stream, 640, false, true, false), Observed[^1]);
    }

    /// <summary>Runs on one thread, as the window does, and that thread is blocked while the app closes.</summary>
    [Fact]
    public async Task Closing_the_app_saves_the_place_although_the_ui_thread_waits()
    {
        await Ui.RunAsync(async () =>
        {
            await _app.SignInAsync();
            Service.Watch(Film);
            Service.Observe(600, Length, playing: true);
            Core["recent"] = _ =>
            {
                Thread.Sleep(100);
                return FakeJellyfin.Items();
            };
            var recent = Service.RecentAsync(); // its answer would come back to this thread
            Service.Observe(640, Length, playing: true);
            var clock = Stopwatch.StartNew();
            Service.Shutdown(TimeSpan.FromSeconds(8));

            Assert.True(clock.Elapsed < TimeSpan.FromSeconds(4), "It waited for the UI thread.");
            Assert.Equal(new(Film.Stream, 640, false, true, false), Observed[^1]);
            Assert.Equal(1, Core.Closed);
            await Assert.ThrowsAnyAsync<OperationCanceledException>(() => recent);
        });
    }

    [Fact]
    public async Task Closing_the_app_does_not_wait_for_a_dead_server()
    {
        await WatchAsync(600);
        using var stuck = new Stuck(Core, "observe", """{"saved":true}""");
        var clock = Stopwatch.StartNew();
        await Task.Run(() => Service.Shutdown(TimeSpan.FromMilliseconds(300))).WaitAsync(Soon);

        Assert.InRange(clock.Elapsed.TotalSeconds, 0.25, 5);
        Assert.True(Observed[^1].Stopped); // the core has it
        Assert.Contains("jellyfin: closed without waiting for the server", _app.Log);
    }

    /// <summary>The window is stuck in the engine, and the process is about to end.</summary>
    [Fact]
    public async Task Another_thread_can_wait_for_the_last_place_and_not_for_ever()
    {
        await WatchAsync(600);
        using (var stuck = new Stuck(Core, "observe", """{"saved":true}"""))
        {
            Service.StopWatching();
            Assert.False(await Task.Run(() => Service.Saved(TimeSpan.FromMilliseconds(200))).WaitAsync(Soon));
            stuck.Release();
            Assert.True(await Task.Run(() => Service.Saved(Soon)).WaitAsync(Soon));
        }
        Assert.True(Observed[^1].Stopped);
    }

    // ---- the place goes ahead of requests that wait for the server (#1661) ----

    /// <summary>The core writes places at once.</summary>
    private void PlacesGoAhead() =>
        Core.OnAhead = request => request.GetProperty("action").GetString() == "observe" ? """{"saved":true}""" : null;

    [Fact]
    public async Task Closing_the_app_saves_the_place_although_another_request_hangs()
    {
        PlacesGoAhead();
        await _app.SignInAsync();
        using var stuck = new Stuck(Core, "recent", FakeJellyfin.Items());
        var recent = Service.RecentAsync();
        await stuck.Arrived;
        Service.Watch(Film); // it has only just opened
        Service.Observe(600, Length, playing: true);
        Service.Observe(640, Length, playing: true);
        var clock = Stopwatch.StartNew();
        await Task.Run(() => Service.Shutdown(Soon * 2)).WaitAsync(Soon * 3);

        Assert.True(clock.Elapsed < Soon, $"It waited for the server for {clock.Elapsed}.");
        Assert.Equal(["observe", "observe"], Core.Passed.Where(action => action == "observe"));
        Assert.Empty(Observed); // nothing was left for the request that waits
        Assert.DoesNotContain("jellyfin: closed without waiting for the server", _app.Log);
        stuck.Release();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => recent);
    }

    [Fact]
    public async Task Nothing_overtakes_a_place_that_is_being_written()
    {
        await WatchAsync(600);
        using var arrived = new ManualResetEventSlim();
        using var written = new ManualResetEventSlim();
        Core.OnAhead = request =>
        {
            if (request.GetProperty("action").GetString() != "observe")
                return null;
            arrived.Set();
            Assert.True(written.Wait(Soon)); // a slow disk
            return """{"saved":true}""";
        };
        Service.StopWatching();
        var recent = Service.RecentAsync();
        var left = Service.SignOutAsync();
        Assert.True(await Task.Run(() => arrived.Wait(Soon)));
        await Task.Delay(100);
        Assert.DoesNotContain("recent", Core.Actions);
        Assert.DoesNotContain("logout", Core.Actions);
        Assert.Equal("observe", Core.Passed[^1]);

        written.Set();
        await left;
        await Service.Retiring;
        Assert.Equal(["observe", "logout"], Core.Passed.TakeLast(2));
        Assert.Equal("logout", Core.Actions[^1]);
        Assert.DoesNotContain("recent", Core.Actions); // its account was left meanwhile
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => recent);
    }

    [Fact]
    public async Task A_request_that_the_core_gave_a_number_is_sent_with_it_and_that_answer_counts()
    {
        int number = 0;
        Core.OnAhead = request => request.GetProperty("action").GetString() switch
        {
            "observe" => $$"""{"saved":true,"ask":{{Interlocked.Increment(ref number)}}}""",
            "visibility" or "logout" => $$"""{"ask":{{Interlocked.Increment(ref number)}}}""",
            _ => null,
        };
        Core["observe"] = _ => """{"saved":true,"reported":false}""";
        await WatchAsync(600);
        await Until(() => Service.Notice is not null);
        Assert.Equal("The Jellyfin edition or progress changed. Your local position is saved.", Service.Notice);
        await Service.SignOutAsync();
        await Service.Retiring;

        ulong[] sent = [.. Core.Requests().Where(r => r.TryGetProperty("ask", out _)).Select(r => r.GetProperty("ask").GetUInt64())];
        Assert.Equal([1, 2, 3, 4], sent); // the policy, the place, the stop and the logout
        Assert.All(Core.Requests("login"), request => Assert.False(request.TryGetProperty("ask", out _)));
    }

    [Fact]
    public async Task A_place_that_is_not_wanted_any_more_is_neither_written_nor_sent()
    {
        await WatchAsync(600);
        using var arrived = new ManualResetEventSlim();
        using var goOn = new ManualResetEventSlim();
        Core.OnAhead = request =>
        {
            if (request.GetProperty("action").GetString() == "recent")
            {
                arrived.Set();
                Assert.True(goOn.Wait(Soon));
            }
            return null;
        };
        var recent = Service.RecentAsync();
        Assert.True(await Task.Run(() => arrived.Wait(Soon)));
        int passed = Core.Passed.Count(action => action == "observe");
        Service.StopWatching();
        _app.Private = true; // and nobody has told the service yet
        goOn.Set();
        await recent;
        await Assert.ThrowsAnyAsync<OperationCanceledException>(Service.RecentAsync);

        Assert.Equal(passed, Core.Passed.Count(action => action == "observe"));
        Assert.Single(Observed);
    }

    /// <summary>The pool can be busy when the player closes, and then it gives out no thread for seconds.</summary>
    [Fact]
    public async Task Neither_the_place_nor_a_request_needs_a_thread_of_the_pool()
    {
        ConcurrentBag<bool> pool = [];
        Core.OnAhead = _ =>
        {
            pool.Add(Thread.CurrentThread.IsThreadPoolThread);
            return null;
        };
        Core["observe"] = _ =>
        {
            pool.Add(Thread.CurrentThread.IsThreadPoolThread);
            return """{"saved":true}""";
        };
        await WatchAsync(600);
        Service.StopWatching();
        Assert.True(Service.Saved(Soon));
        Assert.True(pool.Count >= 4);
        Assert.DoesNotContain(true, pool);
    }

    [Fact]
    public async Task A_place_that_cannot_be_written_ahead_is_told_and_does_not_end_the_queue()
    {
        await WatchAsync(600);
        Core.OnAhead = request => request.GetProperty("action").GetString() == "observe"
            ? throw new InvalidOperationException() : null;
        Service.StopWatching();
        Assert.True(Service.Saved(Soon));
        await Until(() => Service.Notice is not null);
        Assert.Equal("Could not save your place in this film.", Service.Notice);
        Assert.NotEmpty(await Service.RecentAsync());
    }

    /// <summary>The viewer stops the sharing and closes the player or signs out at once. The core is still busy with something
    /// before that.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_consent_that_is_taken_back_reaches_the_core_before_the_account_is_gone(bool closes)
    {
        Core["visibility"] = _ => Policy(sync: true);
        await _app.SignInAsync();
        Assert.True(Service.SyncEnabled);
        using var arrived = new ManualResetEventSlim();
        using var goOn = new ManualResetEventSlim();
        Core.OnAhead = request =>
        {
            switch (request.GetProperty("action").GetString())
            {
                case "recent":
                    arrived.Set();
                    Assert.True(goOn.Wait(Soon));
                    return null;
                case "consent":
                    Thread.Sleep(200); // the disk
                    return """{"sync":false}""";
                default:
                    return null;
            }
        };
        var recent = Service.RecentAsync();
        Assert.True(await Task.Run(() => arrived.Wait(Soon)));
        var off = Service.SetSyncAsync(false, Service.ConsentScope);
        if (closes)
        {
            var closing = Task.Run(() => Service.Shutdown(Soon));
            await Task.Delay(100);
            Assert.False(closing.IsCompleted, "It closed before that was saved.");
            goOn.Set();
            await closing;
        }
        else
        {
            var left = Service.SignOutAsync();
            goOn.Set();
            await left;
            await Service.Retiring;
        }
        Assert.Contains("consent", Core.Passed);
        Assert.Empty(Core.Requests("consent")); // that was all
        foreach (Task asked in new Task[] { recent, off }) // the answer may come just before the account goes
        {
            Exception? ends = await Record.ExceptionAsync(() => asked);
            Assert.True(ends is null or OperationCanceledException, $"{ends}");
        }
    }

    [Fact]
    public async Task Closing_does_not_fail_with_a_consent_that_could_not_be_taken_back()
    {
        Core["visibility"] = _ => Policy(sync: true);
        await _app.SignInAsync();
        Core.OnAhead = request => request.GetProperty("action").GetString() == "consent"
            ? throw new InvalidOperationException() : null;
        var off = Service.SetSyncAsync(false, Service.ConsentScope);
        Assert.True(Service.Saved(Soon));
        await Assert.ThrowsAsync<JellyfinException>(() => off);
        Assert.True(Service.RevokePending);
    }

    /// <summary>An update restarts the app: nothing else is called after this.</summary>
    [Fact]
    public async Task The_place_is_saved_before_the_process_ends_without_a_shutdown()
    {
        await WatchAsync(600);
        Service.Observe(640, Length, playing: true);
        Core["observe"] = _ =>
        {
            Thread.Sleep(200);
            return """{"saved":true}""";
        };
        Service.StopWatching();
        Assert.True(Service.Saved(Soon));
        Assert.Equal(new(Film.Stream, 640, false, true, false), Observed[^1]);
        Assert.Equal(0, Core.Closed);
    }

    // ---- 5. only the end is the end ----

    [Fact]
    public async Task A_film_that_ran_to_its_end_is_finished()
    {
        await WatchAsync(600);
        Service.Observe(Length - 0.4, Length, playing: true);
        Service.ReachedEnd();
        Service.Observe(Length, Length, playing: false); // the last frame stays on screen
        Service.StopWatching();
        await Service.RecentAsync();

        Assert.Equal(new(Film.Stream, Length, false, true, true), Observed[^1]);
        Assert.Single(Observed, told => told.Stopped);
    }

    [Fact]
    public async Task A_stream_that_breaks_off_is_not_finished()
    {
        await WatchAsync(3600);
        Service.ReachedEnd(); // libmpv says so when the connection is gone
        Service.StopWatching();
        await Until(() => Observed.Count == 2);
        Assert.Equal(new(Film.Stream, 3600, false, true, false), Observed[^1]);
    }

    [Fact]
    public async Task A_decoder_error_with_the_end_right_behind_it_is_not_finished()
    {
        await WatchAsync(Length - 0.4);
        Service.StopWatching(); // the load failed
        Service.ReachedEnd();
        await Service.RecentAsync();
        Assert.Equal(new(Film.Stream, Length - 0.4, false, true, false), Observed[^1]);
        Assert.DoesNotContain(Observed, told => told.Finished);
    }

    [Fact]
    public async Task A_film_that_never_started_leaves_nothing()
    {
        await _app.SignInAsync();
        Service.Watch(Film);
        Service.StopWatching();
        Service.ReachedEnd();
        await Service.RecentAsync();
        Assert.Empty(Observed);
    }

    // ---- 6. the window stays responsive ----

    [Fact]
    public async Task No_request_runs_on_the_ui_thread_or_makes_it_wait()
    {
        await Ui.RunAsync(async () =>
        {
            int ui = Environment.CurrentManagedThreadId;
            var threads = new ConcurrentBag<int>();
            string Slow(string answer)
            {
                threads.Add(Environment.CurrentManagedThreadId);
                Thread.Sleep(150);
                return answer;
            }
            Core["observe"] = _ => Slow("""{"saved":true}""");
            Core["consent"] = _ => Slow("""{"sync":true}""");
            await _app.SignInAsync();
            var clock = Stopwatch.StartNew();
            Service.Watch(Film);
            Service.Observe(600, Length, playing: true);
            Service.SetPlaying(false);
            var consent = Service.SetSyncAsync(true, Service.ConsentScope);
            Service.StopWatching();
            Assert.True(clock.ElapsedMilliseconds < 140, $"The calls took {clock.ElapsedMilliseconds} ms.");
            await consent;
            await Service.RecentAsync();

            Assert.Equal(3, threads.Count);
            Assert.DoesNotContain(ui, threads);
        });
    }

    [Fact]
    public async Task Neither_the_log_nor_a_notice_names_the_stream()
    {
        await _app.SignInAsync();
        Core["observe"] = _ => throw new IOException(FakeJellyfin.Stream);
        Service.Watch(Film);
        Service.Observe(600, Length, playing: true);
        await Until(() => Service.Notice is not null);

        Assert.Equal("Could not save your place in this film.", Service.Notice);
        Assert.Contains("jellyfin: the place was not saved (IOException)", _app.Log);
        Assert.All(FakeJellyfin.Secrets, secret => Assert.DoesNotContain(_app.Log, line => line.Contains(secret)));
    }
}
