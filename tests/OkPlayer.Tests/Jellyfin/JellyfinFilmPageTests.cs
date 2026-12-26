using OkPlayer.Core.InFocus;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Tests.InFocus;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>The film page of what plays from Jellyfin, and playing a film it offers.</summary>
public sealed class JellyfinFilmPageTests : IDisposable
{
    private const string Details = """
        {"details":{"director":"Dee","trailers":[{"url":"https://www.youtube.com/watch?v=aqz-KE-bpKQ"}],
          "links":[{"name":"IMDb","url":"https://www.imdb.com/title/tt0000001"},{"name":"Bad","url":"file:///c:/x.exe"}]}}
        """;

    private static readonly JellyfinVideo Night = new("a1", "Night-SECRET-5", "Movie", Overview: "Plot");
    private static readonly Task<JellyfinVersion?> NoVersion = Task.FromResult<JellyfinVersion?>(null);

    private readonly JellyfinFixture _app = new();
    private readonly JellyfinQueue _titles;
    private bool _canPlay = true;
    private int _streams;

    private FakeJellyfin Core => _app.Core;

    public JellyfinFilmPageTests()
    {
        _titles = new JellyfinQueue(() => _app.Service, () => _canPlay);
        Core["play"] = _ => $$"""{"stream":"okpjellyfin://ticket-SECRET-3-{{++_streams}}/Jellyfin.mkv"}""";
        Core["details"] = _ => Details;
        Core["similar"] = _ => $$"""{"items":[{{FakeJellyfin.Video("b2", "Day")}},{"title":"No id","year":2001}]}""";
    }

    public void Dispose() => _app.Dispose();

    private async Task<string> PlayedAsync(JellyfinVideo? film = null)
    {
        if (_app.Service.User is null)
            await _app.SignInAsync();
        var playback = (await _app.Service.PlayAsync(film ?? Night)).Playback!;
        _titles.Remember(playback);
        return playback.Stream;
    }

    private Task<FilmPage?> ReadAsync(string location, CancellationToken cancel = default) => _titles.ReadAsync(location, cancel);

    private Task<JellyfinReopened> OpenAsync(JellyfinVideo film) => _titles.OpenAsync(film, _ => NoVersion);

    private void NothingAsked()
    {
        Assert.Empty(Core.Requests("details"));
        Assert.Empty(Core.Requests("similar"));
        Assert.Empty(Core.Requests("search"));
    }

    [Fact]
    public async Task Nothing_is_asked_about_a_film_while_the_server_has_not_answered_for_the_policy()
    {
        string film = await PlayedAsync();
        Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);

        Assert.Null(await ReadAsync(film));
        NothingAsked();
    }

    /// <summary>Holds the answer to an action until the test lets it go.</summary>
    private sealed class Held : IDisposable
    {
        private readonly ManualResetEventSlim _asked = new(), _release = new();

        public Held(FakeJellyfin core, string action, string answer) => core[action] = _ =>
        {
            _asked.Set();
            _release.Wait(TimeSpan.FromSeconds(15));
            return answer;
        };

        public Task Asked => Task.Run(() => Assert.True(_asked.Wait(TimeSpan.FromSeconds(15))));

        public void Release() => _release.Set();

        public void Dispose() => _release.Set();
    }

    [Fact]
    public async Task The_page_is_about_the_film_that_plays()
    {
        string location = await PlayedAsync();
        FilmPage page = (await ReadAsync(location))!;

        Assert.Equal(("Plot", "Dee"), (page.Overview, page.Director));
        Assert.Equal("https://www.youtube.com/watch?v=aqz-KE-bpKQ", Assert.Single(page.Trailers).Address.AbsoluteUri);
        Assert.Equal("IMDb", Assert.Single(page.Links).Name);
        Assert.Equal(["Day", "No id"], page.Similar.Select(film => film.Title));
        Assert.Equal(["b2", null], page.Similar.Select(film => film.Video?.Id));
        Assert.Equal("a1", Core.Requests("details").Single().GetProperty("id").GetString());
        Assert.Equal("a1", Core.Requests("similar").Single().GetProperty("id").GetString());
        Assert.Empty(Core.Requests("search"));
    }

    [Fact]
    public async Task Only_a_film_of_this_account_is_asked_about()
    {
        string old = await PlayedAsync();
        string episode = await PlayedAsync(new JellyfinVideo("e1", "Pilot", "Episode"));
        foreach (string location in new[] { "/films/a.mkv", "https://example.org/a.mkv", FakeJellyfin.Stream, episode })
            Assert.Null(await ReadAsync(location));

        await _app.Service.SignOutAsync();
        Assert.Null(await ReadAsync(old));
        await _app.SignInAsync();
        Assert.Null(await ReadAsync(old));
        NothingAsked();
    }

    [Fact]
    public async Task A_private_session_asks_nothing()
    {
        string location = await PlayedAsync();
        _app.Private = true;
        Assert.Null(await ReadAsync(location));
        NothingAsked();
    }

    [Fact]
    public async Task A_film_the_core_has_not_listed_lately_is_looked_up_first()
    {
        string location = await PlayedAsync();
        bool listed = false;
        Core["details"] = _ => listed ? Details : FakeJellyfin.Error(JellyfinRequests.Refused);
        Core["search"] = _ =>
        {
            listed = true;
            return FakeJellyfin.Items(FakeJellyfin.Video("b7", "Night"), FakeJellyfin.Video("a1", "Night"));
        };
        Assert.Equal("Dee", (await ReadAsync(location))!.Director);
        Assert.Equal("a1", Core.Requests("details")[^1].GetProperty("id").GetString());

        listed = false;
        Core["search"] = _ => FakeJellyfin.Items(FakeJellyfin.Video("b7", "Night")); // another film of that name
        Assert.Null(await ReadAsync(location));
        Assert.Equal(3, Core.Requests("details").Count);
    }

    [Fact]
    public async Task A_server_that_does_not_answer_is_asked_once()
    {
        string location = await PlayedAsync();
        Core["details"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        Assert.Null(await ReadAsync(location));
        Assert.Single(Core.Requests("details"));
        Assert.Empty(Core.Requests("search"));
        Assert.Equal("Ada", _app.Service.User);
    }

    [Theory]
    [InlineData("sign out")]
    [InlineData("another account")]
    [InlineData("private")]
    [InlineData("closed")]
    public async Task An_answer_that_comes_too_late_is_dropped(string change)
    {
        string location = await PlayedAsync();
        using var cancel = new CancellationTokenSource();
        using var held = new Held(Core, "details", Details);
        var page = ReadAsync(location, cancel.Token);
        await held.Asked;

        Task changed = Task.CompletedTask;
        switch (change)
        {
            case "sign out": changed = _app.Service.SignOutAsync(); break;
            case "another account": changed = _app.SignInAsync(); break;
            case "private": _app.Private = true; break;
            default: cancel.Cancel(); break;
        }
        held.Release();

        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => page);
        await changed;
        Assert.Empty(Core.Requests("similar"));
    }

    [Fact]
    public async Task A_page_nobody_waits_for_any_more_is_not_asked_for()
    {
        string location = await PlayedAsync();
        using var cancel = new CancellationTokenSource();
        using var held = new Held(Core, "recent", FakeJellyfin.Items());
        var before = _app.Service.RecentAsync();
        await held.Asked;
        var page = ReadAsync(location, cancel.Token); // waits for its turn
        cancel.Cancel();
        held.Release();

        await before;
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => page);
        NothingAsked();
    }

    [Fact]
    public void The_panel_never_shows_the_page_of_the_film_before() => UiThread.Run(async () =>
    {
        string night = await PlayedAsync();
        string pilot = await PlayedAsync(new JellyfinVideo("e1", "Pilot", "Episode"));
        var core = new FakeInFocusCore { Stream = (_, _) => """{"title":"x","cast":[],"chapters":[],"otherMovies":[]}""" };
        using var panel = new InFocusSession(core, () => _app.Private, _app.Log.Add, _titles);
        using (var held = new Held(Core, "details", Details))
        {
            panel.Open(new InFocusMedia(night, 100), 0, true, []);
            await held.Asked;
            panel.Open(new InFocusMedia(pilot, 100), 0, true, []);
        }
        while (!panel.Work.IsCompleted)
            await panel.Work;
        Assert.Equal(InFocusState.Ready, panel.State);
        Assert.Null(panel.Page);

        Core["details"] = _ => Details;
        panel.Open(new InFocusMedia(night, 100), 0, true, []);
        while (!panel.Work.IsCompleted)
            await panel.Work;
        Assert.Equal("Dee", panel.Page!.Director);
    });

    [Fact]
    public async Task A_similar_film_plays_like_one_from_the_library()
    {
        FilmPage page = (await ReadAsync(await PlayedAsync()))!;
        var film = page.Similar[0].Video!;
        var (playback, problem) = await OpenAsync(film);
        Assert.Null(problem);
        Assert.Equal(("Day", film), (playback!.Title, playback.Video));
        Assert.Equal("b2", Core.Requests("play")[^1].GetProperty("id").GetString());
    }

    [Fact]
    public async Task One_of_several_editions_is_the_viewers_choice()
    {
        await _app.SignInAsync();
        Core["play"] = request => request.TryGetProperty("version", out _)
            ? $$"""{"stream":"{{FakeJellyfin.Stream}}"}"""
            : """{"versions":[{"id":"v1","label":"MKV"},{"id":"v2","label":"MP4"}]}""";

        Assert.Equal(new JellyfinReopened(null, null), await OpenAsync(Night)); // chose none
        Assert.Single(Core.Requests("play"));
        var (playback, _) = await _titles.OpenAsync(Night, versions => Task.FromResult<JellyfinVersion?>(versions[1]));
        Assert.Equal("v2", playback!.Version);

        // A file was opened while the question was shown.
        int asked = Core.Requests("play").Count;
        Assert.Equal(new JellyfinReopened(null, null), await _titles.OpenAsync(Night, versions =>
        {
            _titles.Cancel();
            return Task.FromResult<JellyfinVersion?>(versions[1]);
        }));
        Assert.Equal(asked + 1, Core.Requests("play").Count);
    }

    [Fact]
    public async Task Why_a_similar_film_does_not_open_is_said()
    {
        await _app.SignInAsync();
        Core["play"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        Assert.Equal("Could not reach Jellyfin.", (await OpenAsync(Night)).Problem);
        _canPlay = false;
        Assert.Equal(JellyfinBrowser.PlaybackUnavailable, (await OpenAsync(Night)).Problem);
        _canPlay = true;
        await _app.Service.SignOutAsync();
        Assert.Equal(JellyfinService.SignInFirst, (await OpenAsync(Night)).Problem);
    }

    [Fact]
    public async Task The_log_names_no_film_and_no_address()
    {
        string location = await PlayedAsync();
        await ReadAsync(location);
        Core["details"] = _ => throw new InvalidOperationException(location + Night.Title);
        await Assert.ThrowsAsync<JellyfinException>(() => ReadAsync(location));

        string log = string.Join('\n', _app.Log);
        Assert.Contains("InvalidOperationException", log);
        Assert.DoesNotContain("SECRET", log);
        Assert.DoesNotContain("Day", log);
    }
}
