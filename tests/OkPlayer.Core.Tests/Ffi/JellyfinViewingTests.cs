using System.Diagnostics;
using System.Text.Json;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>The place in a film through the real library: kept on disk, found by the next start, and told to a small
/// server on this computer only with consent. A new <see cref="JellyfinService"/> stands for a restarted player.</summary>
public sealed class JellyfinViewingTests : IDisposable
{
    private const string Film = "51d0a6ed629f4ef78fbe19b4c451952b";
    private const string Library = "00000000000000000000000000000001";
    private const double Length = 7200;
    private const string Stopped = "/Sessions/Playing/Stopped";
    private static readonly byte[] File = new byte[1000];
    private static readonly TimeSpan Limit = TimeSpan.FromSeconds(20);

    /// <summary>The server is dead, so closing always waits this long. Within it the place has to reach the disk, also
    /// on a busy computer.</summary>
    private static readonly TimeSpan CloseLimit = TimeSpan.FromSeconds(6);

    private readonly string _directory = Directory.CreateTempSubdirectory("okp-place").FullName;
    private readonly List<ManualResetEventSlim> _held = []; // what an earlier _alive still holds up
    private volatile ManualResetEventSlim _alive = new(initialState: true); // reset: the server does not answer
    private readonly List<JellyfinService> _players = [];
    private readonly LoopbackServer _server;
    private bool _private;
    private volatile bool _expired;
    private string _user = Film;

    public JellyfinViewingTests() => _server = new LoopbackServer(call =>
    {
        _alive.Wait(TimeSpan.FromSeconds(60));
        return _expired ? HttpAnswer.Json("", 401) : Answer(call);
    });

    public void Dispose()
    {
        _alive.Set();
        foreach (var held in _held)
            held.Set();
        foreach (var player in _players)
            player.Shutdown(Limit);
        _server.Dispose();
        TestFolder.Delete(_directory);
    }

    private HttpAnswer Answer(HttpCall call) => call.Target switch
    {
        "/Users/AuthenticateByName" => HttpAnswer.Json(
            $$"""{"User":{"Name":"Ada","Id":"{{_user}}"},"AccessToken":"private-token","ServerId":"{{Film}}"}"""),
        "/Sessions/Logout" or Stopped => HttpAnswer.Json("", 204),
        $"/Items/{Film}/PlaybackInfo" => HttpAnswer.Json(
            """
            {"MediaSources":[{"Id":"edition1","Protocol":"File","SupportsDirectPlay":true,"Container":"mkv",
            "RunTimeTicks":72000000000,"Size":1000}]}
            """),
        $"/UserItems/{Film}/UserData" => HttpAnswer.Json(UserData),
        var target when target.StartsWith("/Videos/") => HttpAnswer.Part(call, File),
        var target when target.Contains("Views") => HttpAnswer.Json(
            $$"""{"Items":[{"Id":"{{Library}}","Name":"Films","Type":"CollectionFolder","CollectionType":"movies"}]}"""),
        var target when target.EndsWith("/Ancestors") => HttpAnswer.Json(
            $$"""[{"Id":"{{Library}}","Name":"Films","Type":"CollectionFolder","CollectionType":"movies"}]"""),
        var target when target.Contains("Items") => HttpAnswer.Json(
            $$"""{"Items":[{"Id":"{{Film}}","Name":"Night","Type":"Movie","RunTimeTicks":72000000000,"UserData":{{UserData}}}]}"""),
        _ => HttpAnswer.Json("", 404),
    };

    private const string UserData =
        $$"""{"ItemId":"{{Film}}","PlaybackPositionTicks":0,"PlayCount":0,"Played":false,"LastPlayedDate":null}""";

    private async Task<JellyfinService> StartAsync()
    {
        var player = new JellyfinService(() => new CoreJellyfinTransport(), new NoStore(), () => _private, _ => { },
            new JellyfinHistoryPlace(_directory, () => 0));
        _players.Add(player);
        await player.SignInAsync(_server.Address, "Ada", "p", remember: false);
        return player;
    }

    private static async Task<JellyfinPlayback> OpenAsync(JellyfinService player)
    {
        var film = (await player.RecentAsync()).Single();
        var playback = (await player.PlayAsync(film)).Playback!;
        player.Watch(playback);
        return playback;
    }

    private IEnumerable<HttpCall> Reports => _server.Calls.Where(call => call.Target.Contains("/Playing"));

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task Private_1899_expiry_or_sign_out_retires_the_old_queue_and_parked_film(bool expired)
    {
        using var resume = new QueueResume(_directory, _ => { });
        resume.Launch(named: true, privateSession: false, resume: true);
        var lanes = new MediaLanes();
        var player = new JellyfinService(() => new CoreJellyfinTransport(), new NoStore(), () => _private, _ => { },
            new JellyfinHistoryPlace(_directory, () => 0)) { KeepQueuePlaying = () => resume.HoldingJellyfin };
        _players.Add(player);
        player.SignedOut += () => resume.JellyfinSignedOut(lanes, path => path, _ => false);
        await player.SignInAsync(_server.Address, "Ada", "p", remember: false);
        var film = await OpenAsync(player);
        var list = new Playlist([film.Stream], film.Stream, sort: false);
        Assert.True(resume.HoldLocal(new FrontQueue(list, film.Stream, 77, AutoAdvance: true), resume: true));
        string checkpoint = Path.Combine(_directory, "queue-resume-jellyfin.json");
        Assert.True(SpinWait.SpinUntil(() => System.IO.File.Exists(checkpoint), Limit));
        _private = true;
        resume.PrivateChanged(true);
        await player.PrivateChangedAsync();
        lanes.PutBack(new ParkedLane(MediaLane.Video, film.Stream, list) { Title = film.Title });
        resume.Cancel();
        Assert.True(resume.ReturnsLocal);
        if (expired)
        {
            _expired = true;
            var failure = await Assert.ThrowsAsync<JellyfinException>(() => player.SearchAsync("Night"));
            Assert.Equal(JellyfinFailureKind.Expired, failure.Kind);
            _expired = false;
        }
        else
            await player.SignOutAsync();
        _user = "00000000000000000000000000000002";
        await player.SignInAsync(_server.Address, "Ada", "p", remember: false);
        Assert.False(resume.ReturnsLocal);
        Assert.Null(lanes.Parked);
        _private = false;
        Assert.Null(resume.PrivateChanged(false));
        await player.PrivateChangedAsync();
        resume.Finish();
        Assert.False(System.IO.File.Exists(checkpoint));
    }

    [Fact]
    public void Private_1899_sign_out_preserves_local_rows_beside_a_parked_song()
    {
        using var resume = new QueueResume(_directory, _ => { });
        const string song = "okpjellyfin://1/Music.audio";
        var local = Path.Combine(_directory, "local.wav");
        var lanes = new MediaLanes();
        var queue = new Playlist([song, local], song, sort: false);
        lanes.PutBack(new ParkedLane(MediaLane.Music, song, queue));
        resume.JellyfinSignedOut(lanes, path => path, _ => false);
        Assert.Equal(local, lanes.Parked?.Source);
        Assert.Equal(local, Assert.Single(queue.Items));
    }

    [Fact]
    public async Task Private_switch_keeps_the_live_grant_until_a_library_request()
    {
        var player = new JellyfinService(() => new CoreJellyfinTransport(), new NoStore(), () => _private, _ => { },
            new JellyfinHistoryPlace(_directory, () => 0)) { KeepQueuePlaying = () => true };
        _players.Add(player);
        await player.SignInAsync(_server.Address, "Ada", "p", remember: false);
        var profile = Assert.IsType<string>(player.PlaylistProfile);
        int before = _server.Calls.Count;
        _private = true;
        await player.PrivateChangedAsync();
        Assert.True(player.DeferringPolicy);
        Assert.Null(player.PlaylistProfile);
        _private = false;
        await player.PrivateChangedAsync();
        Assert.Equal(before, _server.Calls.Count);
        Assert.Equal(profile, player.PlaylistProfile);
        _private = true;
        await player.PrivateChangedAsync();
        using var browser = new JellyfinBrowser(player, () => true);
        using var posters = new JellyfinPosters(player);
        Assert.Null(posters.Get(Film));
        await posters.Background;
        Assert.Equal(before, _server.Calls.Count);
        await browser.SearchAsync("Night");
        Assert.Equal(JellyfinPageKind.Search, browser.Current.Kind);
        Assert.Null(browser.Current.Error);
        Assert.Single(browser.Current.Entries);
        Assert.False(player.DeferringPolicy);
        Assert.Null(player.PlaylistProfile);
        bool forgot = false;
        player.SignedOut += () => forgot = true;
        await player.SignOutAsync();
        Assert.True(forgot);
    }

    [Fact]
    public async Task A_restarted_player_finds_the_place_and_the_server_hears_nothing()
    {
        var player = await StartAsync();
        Assert.Equal(0, (await OpenAsync(player)).Start);
        player.Observe(1800, Length, playing: true);
        player.Observe(1834.5, Length, playing: true);
        player.StopWatching();
        player.Shutdown(Limit);

        var restarted = await StartAsync();
        Assert.Equal(1834.5, (await OpenAsync(restarted)).Start);
        Assert.Equal(1834.5, (await restarted.HomeAsync())!.Continuing.Single().Position);
        Assert.False(restarted.SyncEnabled);
        Assert.Empty(Reports);
    }

    /// <summary>Previous or Up Next. A search and a private session make the core forget what it has listed.</summary>
    [Fact]
    public async Task A_film_of_the_queue_opens_again_at_its_place_whatever_was_listed_since()
    {
        var player = await StartAsync();
        var titles = new JellyfinQueue(() => player, () => true);
        var film = await OpenAsync(player);
        titles.Remember(film);
        player.Observe(1800, Length, playing: true);
        player.Observe(1834.5, Length, playing: true);
        player.StopWatching(); // a song is next
        var queue = new Playlist([film.Stream, "song.flac"], "song.flac", sort: false);

        async Task<JellyfinPlayback> AgainAsync()
        {
            var (playback, problem) = await titles.ReopenAsync(queue.Items[0], () => queue);
            Assert.Null(problem);
            Assert.Equal(playback!.Stream, queue.Items[0]);
            return playback;
        }

        var again = await AgainAsync();
        Assert.NotEqual(film.Stream, again.Stream);
        Assert.Equal(("Night", 1834.5), (again.Title, again.Start));

        await player.RefreshAsync(); // lists nothing but the libraries
        Assert.Equal(1834.5, (await AgainAsync()).Start);
        _private = true;
        await player.PrivateChangedAsync();
        Assert.Equal(0, (await AgainAsync()).Start);
        _private = false;
        await player.PrivateChangedAsync();
        Assert.Equal(1834.5, (await AgainAsync()).Start);
        Assert.Empty(Reports);
        Assert.All(_server.Calls.Where(call => call.Target.Contains("Items")), call => Assert.Equal("GET", call.Method));
    }

    [Fact]
    public async Task With_consent_the_server_is_told_and_the_consent_is_remembered()
    {
        var player = await StartAsync();
        await player.SetSyncAsync(true, player.ConsentScope);
        player.Shutdown(Limit);

        player = await StartAsync();
        Assert.True(player.SyncEnabled);
        await OpenAsync(player);
        player.Observe(1800, Length, playing: true);
        player.Shutdown(Limit);

        var report = JsonDocument.Parse(Reports.Single().Body).RootElement;
        Assert.Equal(Film, report.GetProperty("ItemId").GetString());
        Assert.Equal(18_000_000_000, report.GetProperty("PositionTicks").GetInt64());
    }

    [Fact]
    public async Task Consent_taken_back_during_a_film_keeps_the_place_here_only()
    {
        var player = await StartAsync();
        await player.SetSyncAsync(true, player.ConsentScope);
        await OpenAsync(player);
        player.Observe(1800, Length, playing: true);
        await player.SetSyncAsync(false, player.ConsentScope);
        player.Shutdown(Limit);

        Assert.Empty(Reports);
        player = await StartAsync();
        Assert.False(player.SyncEnabled);
        Assert.Equal(1800, (await OpenAsync(player)).Start);
    }

    [Fact]
    public async Task Consent_taken_back_while_a_report_is_on_its_way_stops_that_report()
    {
        var player = await StartAsync();
        await player.SetSyncAsync(true, player.ConsentScope);
        await OpenAsync(player);
        player.Observe(1800, Length, playing: true);
        await player.RecentAsync(); // whatever that asks is answered

        int answered = _server.Calls.Count;
        _alive.Reset();
        player.StopWatching();
        for (var clock = Stopwatch.StartNew(); _server.Calls.Count == answered; await Task.Delay(5))
            Assert.True(clock.Elapsed < Limit, "The server was not asked about the film first.");
        var off = player.SetSyncAsync(false, player.ConsentScope);
        _alive.Set();
        await off;
        player.Shutdown(Limit);

        Assert.Empty(Reports);
        Assert.Equal(1800, (await OpenAsync(await StartAsync())).Start);
    }

    [Fact]
    public async Task A_private_session_during_a_film_leaves_the_old_place_and_tells_nobody()
    {
        var player = await StartAsync();
        await player.SetSyncAsync(true, player.ConsentScope);
        await OpenAsync(player);
        player.Observe(1800, Length, playing: true);
        await player.RecentAsync(); // the first place is on disk
        _private = true;
        await player.PrivateChangedAsync();
        player.Observe(5000, Length, playing: true);
        player.StopWatching();
        Assert.Equal(0, (await OpenAsync(player)).Start);
        player.Observe(6000, Length, playing: true);
        player.Shutdown(Limit);

        Assert.Empty(Reports);
        _private = false;
        Assert.Equal(1800, (await OpenAsync(await StartAsync())).Start);
    }

    [Fact]
    public async Task A_server_that_died_neither_holds_up_closing_nor_costs_the_place()
    {
        var player = await StartAsync();
        await player.SetSyncAsync(true, player.ConsentScope);
        await OpenAsync(player);
        player.Observe(1800, Length, playing: true);
        player.Observe(1900, Length, playing: true);
        _alive.Reset();
        var clock = Stopwatch.StartNew();
        player.Shutdown(CloseLimit);
        Assert.True(clock.Elapsed < CloseLimit * 2, $"Closing took {clock.Elapsed}.");

        _alive.Set();
        Assert.Equal(1900, (await OpenAsync(await StartAsync())).Start);
    }

    /// <summary>The server goes away while a shelf is loading, and the viewer closes the player. The next start is there
    /// before that request has given up.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // the film has only begun, and nothing was kept of it yet
    public async Task A_request_that_hangs_does_not_cost_the_place(bool keptBefore)
    {
        var player = await StartAsync();
        await OpenAsync(player);
        if (keptBefore)
        {
            player.Observe(1800, Length, playing: true);
            await player.RecentAsync(); // that place is on disk
        }
        int answered = _server.Calls.Count;
        _held.Add(_alive = new ManualResetEventSlim(initialState: false));
        var shelf = player.RecentAsync();
        for (var clock = Stopwatch.StartNew(); _server.Calls.Count == answered; await Task.Delay(5))
            Assert.True(clock.Elapsed < Limit, "The server was not asked for the shelf.");
        player.Observe(1900, Length, playing: true);
        var closing = Stopwatch.StartNew();
        player.Shutdown(CloseLimit);
        Assert.False(shelf.IsCompleted, "The request did not hang.");
        Assert.True(closing.Elapsed < CloseLimit, "Closing waited for the server.");

        _alive = new ManualResetEventSlim(initialState: true); // for new requests only
        Assert.Equal(1900, (await OpenAsync(await StartAsync())).Start);
    }

    /// <summary>The viewer stops the sharing while a shelf is loading from a server that is gone, and closes the player.</summary>
    [Fact]
    public async Task A_consent_that_was_taken_back_before_closing_is_not_there_at_the_next_start()
    {
        var player = await StartAsync();
        await player.SetSyncAsync(true, player.ConsentScope);
        Assert.True(player.SyncEnabled);
        int answered = _server.Calls.Count;
        _held.Add(_alive = new ManualResetEventSlim(initialState: false));
        var shelf = player.RecentAsync();
        for (var clock = Stopwatch.StartNew(); _server.Calls.Count == answered; await Task.Delay(5))
            Assert.True(clock.Elapsed < Limit, "The server was not asked for the shelf.");
        var off = player.SetSyncAsync(false, player.ConsentScope);
        player.Shutdown(CloseLimit);
        Assert.False(shelf.IsCompleted, "The request did not hang.");

        _alive = new ManualResetEventSlim(initialState: true); // for new requests only
        Assert.False((await StartAsync()).SyncEnabled);
        await Record.ExceptionAsync(() => off);
    }

    [Fact]
    public async Task Only_a_film_seen_to_its_end_starts_over()
    {
        var player = await StartAsync();
        await OpenAsync(player);
        player.Observe(3600, Length, playing: true);
        player.ReachedEnd(); // the connection broke
        player.StopWatching();
        Assert.Equal(3600, (await OpenAsync(player)).Start);
        player.Observe(Length - 0.5, Length, playing: true);
        player.ReachedEnd();
        Assert.Equal(0, (await OpenAsync(player)).Start);
        Assert.Empty((await player.HomeAsync())!.Continuing);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task Signing_out_during_sign_in_ends_only_the_late_session(bool signInAgain)
    {
        var arrived = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using var release = new ManualResetEventSlim();
        using var server = new LoopbackServer(call =>
        {
            if (call.Target == "/Users/AuthenticateByName" && arrived.TrySetResult())
            {
                release.Wait(TimeSpan.FromSeconds(60));
                return HttpAnswer.Json("""{"User":{"Name":"Bea"},"AccessToken":"late-token"}""");
            }
            return Answer(call);
        });
        using var player = new JellyfinService(() => new CoreJellyfinTransport(), new NoStore(), () => false, _ => { });
        var first = player.SignInAsync(server.Address, "Bea", "p", remember: false);
        try
        {
            await arrived.Task.WaitAsync(Limit);
            await player.SignOutAsync().WaitAsync(Limit);
            if (signInAgain)
                await player.SignInAsync(server.Address, "Ada", "p", remember: false).WaitAsync(Limit);
            Assert.False(first.IsCompleted);
            Assert.DoesNotContain(server.Calls, call => call.Target == "/Sessions/Logout");
        }
        finally
        {
            release.Set();
        }

        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => first.WaitAsync(Limit));
        await player.Retiring.WaitAsync(Limit);
        var logout = Assert.Single(server.Calls, call => call.Target == "/Sessions/Logout");
        Assert.Equal("POST", logout.Method);
        Assert.Contains("Token=\"late-token\"", logout.Authorization);
        Assert.Equal(signInAgain ? "Ada" : null, player.User);
        if (signInAgain)
        {
            await player.RefreshAsync().WaitAsync(Limit);
            Assert.Contains("Token=\"private-token\"", server.Calls.Last().Authorization);
        }
    }

    [Fact]
    public async Task Signing_out_keeps_the_place_and_clearing_deletes_it()
    {
        var player = await StartAsync();
        await OpenAsync(player);
        player.Observe(1800, Length, playing: true);
        await player.SignOutAsync();
        player.Shutdown(Limit);
        player = await StartAsync();
        Assert.Equal(1800, (await OpenAsync(player)).Start);
        await player.ClearViewingAsync();
        Assert.Equal(0, (await OpenAsync(player)).Start);
        player.Observe(900, Length, playing: true);
        player.Shutdown(Limit);

        await player.ClearViewingAsync(); // signed out now
        Assert.Equal(0, (await OpenAsync(await StartAsync())).Start);
    }

    [Fact]
    public async Task What_was_cleared_or_private_is_not_kept_until_the_film_begins_anew()
    {
        var player = await StartAsync();
        var film = await OpenAsync(player);
        player.Observe(1800, Length, playing: true);
        player.StopWatching(); // a song parks it
        await player.ClearViewingAsync(film.Stream);
        var back = (await player.PlayAsync((await player.RecentAsync()).Single())).Playback!;
        player.Watch(back, begins: false);
        player.Observe(1801, Length, playing: true);
        await player.RecentAsync();
        player.StopWatching();
        Assert.Equal(0, (await OpenAsync(player)).Start);

        player.Observe(100, Length, playing: true); // opened anew
        player.StopWatching();
        film = await OpenAsync(player);
        Assert.Equal(100, film.Start);

        player.Observe(100, Length, playing: false);
        _private = true;
        await player.PrivateChangedAsync();
        player.Observe(4000, Length, playing: false); // sought while it is paused
        player.StopWatching();
        _private = false;
        await player.PrivateChangedAsync();
        back = (await player.PlayAsync((await player.RecentAsync()).Single())).Playback!;
        player.Watch(back, begins: false);
        player.Observe(4001, Length, playing: true);
        await player.RecentAsync();
        player.StopWatching();
        Assert.Equal(100, (await OpenAsync(player)).Start);
    }

    private sealed class NoStore : IJellyfinSessionStore
    {
        public JellyfinSavedSession? Load() => null;

        public bool Save(JellyfinSavedSession session) => false;

        public bool Forget() => true;
    }
}
