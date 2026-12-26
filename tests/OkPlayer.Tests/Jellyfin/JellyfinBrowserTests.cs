using OkPlayer.Core.Jellyfin;
using static OkPlayer.Tests.Jellyfin.FakeJellyfin;

namespace OkPlayer.Tests.Jellyfin;

public sealed class JellyfinBrowserTests : IDisposable
{
    private readonly JellyfinFixture _app = new();
    private readonly JellyfinBrowser _browser;
    private bool _canPlay = true;
    private FakeJellyfin Core => _app.Core;

    public JellyfinBrowserTests() => _browser = new JellyfinBrowser(_app.Service, () => _canPlay);

    public void Dispose()
    {
        _browser.Dispose();
        _app.Dispose();
    }

    private async Task SignInAsync()
    {
        await _app.SignInAsync();
        await _browser.Background;
    }

    private IEnumerable<string> Titles => _browser.Current.Sections.SelectMany(section => section.Entries).Select(entry => entry.Title);

    private JellyfinEntry Row(string title) =>
        _browser.Current.Sections.SelectMany(section => section.Entries).First(entry => entry.Title == title);

    /// <summary>Shows → a series → a season with two pages of episodes.</summary>
    private void AddShows() => Core["children"] = request => request.GetProperty("parent").GetString() switch
    {
        Shows => Children(null, Folder(Series, "Space", "Series")),
        Series => Children(null, Folder(Season, "Season 1", "Season")),
        _ => request.GetProperty("offset").GetInt64() == 0
            ? Children(2, Entry("e1", "One"), Entry("e2", "Two"))
            : Children(null, Entry("e2", "Two"), Entry("e3", "Three")),
    };

    [Fact]
    public async Task Home_lists_libraries_first_then_the_shelves()
    {
        await SignInAsync();

        Assert.Equal(["Libraries", "Continue watching", "Recently added"], _browser.Current.Sections.Select(s => s.Title));
        Assert.Equal(["Movies", "Shows", "Half seen", "Fresh"], Titles);
        Assert.False(_browser.CanGoBack);
        Assert.False(_browser.Current.Loading);
    }

    [Fact]
    public async Task A_server_that_does_not_answer_for_the_policy_leaves_an_empty_page_that_can_try_again()
    {
        await SignInAsync();
        var works = Core["visibility"];
        Core["visibility"] = _ => Error("Unreachable.");

        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        await _browser.Background;
        Assert.Empty(Titles);
        Assert.Equal(("Unreachable.", false), (_browser.Current.Error, _browser.Current.Loading));

        await _browser.RetryAsync();
        Assert.Equal("Unreachable.", _browser.Current.Error);

        Core["visibility"] = works;
        await _browser.RetryAsync();
        await _browser.Background;
        Assert.Equal(["Movies", "Shows", "Half seen", "Fresh"], Titles);
        Assert.Null(_browser.Current.Error);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)] // the page of the search says that the server is away, and the viewer tries again
    public async Task A_search_that_finds_the_server_back_ends_with_its_results(bool again)
    {
        await SignInAsync();
        var works = Core["visibility"];
        Core["visibility"] = _ => Error("Unreachable.");
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        await _browser.Background;
        if (again)
        {
            await _browser.SearchAsync("tide");
            Assert.Equal(("tide", "Unreachable."), (_browser.Current.Title, _browser.Current.Error));
        }

        Core["visibility"] = works;
        await (again ? _browser.RetryAsync() : _browser.SearchAsync("tide"));
        await _browser.Background;

        Assert.Equal((JellyfinPageKind.Search, "tide", null), (_browser.Current.Kind, _browser.Current.Title, _browser.Current.Error));
        Assert.Equal(["Found tide"], Titles);
        Assert.True(_browser.GoBack());
        Assert.Equal(["Movies", "Shows", "Half seen", "Fresh"], Titles);
    }

    [Fact]
    public async Task An_empty_shelf_is_left_out()
    {
        Core["resume"] = _ => Items();
        await SignInAsync();
        Assert.Equal(["Libraries", "Recently added"], _browser.Current.Sections.Select(s => s.Title));
    }

    [Fact]
    public async Task Folders_open_inside_the_library_they_were_reached_through()
    {
        AddShows();
        await SignInAsync();

        await _browser.OpenAsync(Row("Shows"));
        await _browser.OpenAsync(Row("Space"));
        await _browser.OpenAsync(Row("Season 1"));

        Assert.Equal("Season 1", _browser.Current.Title);
        Assert.Equal(["One", "Two"], Titles);
        Assert.Equal([(Shows, Shows), (Shows, Series), (Shows, Season)], Core.Requests("children")
            .Select(r => (r.GetProperty("root").GetString()!, r.GetProperty("parent").GetString()!)));
    }

    [Fact]
    public async Task Back_returns_to_the_page_as_it_was_without_asking_again()
    {
        AddShows();
        await SignInAsync();
        await _browser.OpenAsync(Row("Shows"));
        await _browser.OpenAsync(Row("Space"));
        await _browser.OpenAsync(Row("Season 1"));
        await _browser.LoadMoreAsync();
        var season = _browser.Current;
        season.Anchor = "e3";
        await _browser.SearchAsync("night");
        int asked = Core.Actions.Count;

        Assert.True(_browser.GoBack());
        Assert.Same(season, _browser.Current);
        Assert.Equal("e3", _browser.Current.Anchor);
        Assert.Equal(["One", "Two", "Three"], Titles);
        Assert.True(_browser.GoBack());
        Assert.Equal(["Season 1"], Titles);
        Assert.True(_browser.GoBack());
        Assert.True(_browser.GoBack());
        Assert.Equal(JellyfinPageKind.Home, _browser.Current.Kind);
        Assert.False(_browser.GoBack());
        Assert.Equal(asked, Core.Actions.Count);
    }

    [Fact]
    public async Task More_rows_continue_where_the_server_said_and_never_repeat()
    {
        AddShows();
        await SignInAsync();
        await _browser.OpenAsync(Row("Shows"));
        await _browser.OpenAsync(Row("Space"));
        await _browser.OpenAsync(Row("Season 1"));
        Assert.True(_browser.Current.HasMore);

        await Task.WhenAll(_browser.LoadMoreAsync(), _browser.LoadMoreAsync());

        Assert.Equal(["One", "Two", "Three"], Titles);
        Assert.False(_browser.Current.HasMore);
        await _browser.LoadMoreAsync();
        Assert.Equal([0L, 2L], Core.Requests("children").TakeLast(2).Select(r => r.GetProperty("offset").GetInt64()));
    }

    [Fact]
    public async Task A_page_with_only_hidden_rows_is_followed_by_the_next()
    {
        Core["children"] = r => r.GetProperty("offset").GetInt64() is var offset && offset < 72
            ? Children(offset + 36) : Children(null, Entry("m", "Film"));
        await SignInAsync();
        await _browser.OpenAsync(Row("Movies"));
        Assert.Equal(["Film"], Titles);
    }

    [Fact]
    public async Task A_failed_page_can_be_repeated()
    {
        Core["children"] = _ => Error("Could not reach Jellyfin.");
        await SignInAsync();
        await _browser.OpenAsync(Row("Movies"));
        Assert.Equal("Could not reach Jellyfin.", _browser.Current.Error);
        Assert.False(_browser.Current.Loading);
        Assert.False(_browser.Current.IsEmpty);

        Core["children"] = _ => Children(null, Entry("m", "Film"));
        await _browser.RetryAsync();

        Assert.Null(_browser.Current.Error);
        Assert.Equal(["Film"], Titles);
    }

    [Fact]
    public async Task An_empty_folder_says_so()
    {
        await SignInAsync();
        Assert.False(_browser.Current.IsEmpty);
        await _browser.OpenAsync(Row("Movies"));
        Assert.True(_browser.Current.IsEmpty);
    }

    [Fact]
    public async Task A_new_search_replaces_the_old_one_and_an_empty_one_leaves()
    {
        await SignInAsync();
        await _browser.OpenAsync(Row("Movies"));

        await _browser.SearchAsync(" night ");
        Assert.Equal(["Found night"], Titles);
        await _browser.SearchAsync("night"); // the same words again
        Assert.Single(Core.Requests("search"));
        await _browser.SearchAsync("day");
        Assert.Equal(["Found day"], Titles);

        await _browser.SearchAsync("");
        Assert.Equal("Movies", _browser.Current.Title);
        await _browser.SearchAsync(" ");
        Assert.Equal("Movies", _browser.Current.Title);
    }

    [Fact]
    public async Task A_slow_search_does_not_overwrite_a_newer_one()
    {
        await SignInAsync();
        using var arrived = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        Core["search"] = request =>
        {
            string query = request.GetProperty("query").GetString()!;
            if (query == "old")
            {
                arrived.Set();
                release.Wait(TimeSpan.FromSeconds(30));
            }
            return Items(Video(query, "Found " + query));
        };
        var old = _browser.SearchAsync("old");
        Assert.True(arrived.Wait(TimeSpan.FromSeconds(10)));
        var fresh = _browser.SearchAsync("new");
        release.Set();
        await Task.WhenAll(old, fresh);

        Assert.Equal(["Found new"], Titles);
        _browser.GoBack();
        Assert.Equal(JellyfinPageKind.Home, _browser.Current.Kind);
    }

    /// <summary>It stays on the list, and the server is asked again. What the server lists itself has none of its titles any
    /// more.</summary>
    [Fact]
    public async Task A_refused_library_leads_home_with_a_reason_and_the_others_stay()
    {
        await SignInAsync();
        AddShows();
        var answer = Core["children"];
        Core["children"] = request => request.GetProperty("parent").GetString() == Movies ? Refusal : answer(request);
        (Core["resume"], Core["recent"]) = (_ => Items(), _ => Items(Video("a3", "Of the shows")));
        Core["history"] = _ => Home([], [Video("a3", "Of the shows")]);

        await _browser.OpenAsync(Row("Movies"));
        await _browser.Background;

        Assert.Equal(JellyfinPageKind.Home, _browser.Current.Kind);
        Assert.False(_browser.CanGoBack);
        Assert.Equal(["Movies", "Shows", "Of the shows"], Titles);
        Assert.Equal("This Jellyfin account cannot access that resource.", _browser.Notice);
        Assert.Single(Core.Requests("visibility"));
        _browser.DismissNotice();
        Assert.Null(_browser.Notice);
        await _browser.OpenAsync(Row("Shows"));
        Assert.Equal(["Space"], Titles);
    }

    [Fact]
    public async Task A_refused_folder_goes_from_the_page_that_lists_it()
    {
        await SignInAsync();
        AddShows();
        await _browser.OpenAsync(Row("Shows"));
        await _browser.OpenAsync(Row("Space"));
        await _browser.OpenAsync(Row("Season 1"));
        Assert.Equal(["One", "Two"], Titles);
        Core["children"] = _ => Refusal;
        await _browser.LoadMoreAsync();
        await _browser.Background;

        Assert.Equal("Space", _browser.Current.Title);
        Assert.Empty(Titles);
        Assert.NotNull(_browser.Notice);
        _browser.GoBack();
        Assert.Equal(["Space"], Titles);
    }

    [Fact]
    public async Task A_title_chosen_on_a_page_that_is_refused_does_not_start()
    {
        await SignInAsync();
        AddShows();
        await _browser.OpenAsync(Row("Shows"));
        await _browser.OpenAsync(Row("Space"));
        await _browser.OpenAsync(Row("Season 1"));
        using var chosen = new ManualResetEventSlim(); // else the page can be gone before anything is chosen on it
        Core["children"] = _ =>
        {
            chosen.Wait(TimeSpan.FromSeconds(30));
            return Refusal;
        };
        Core["play"] = _ =>
        {
            SpinWait.SpinUntil(() => _browser.Notice is not null, TimeSpan.FromSeconds(30));
            return $$"""{"stream":"{{FakeJellyfin.Stream}}","canResume":true}""";
        };
        var more = _browser.LoadMoreAsync(); // the server gets this one first
        var play = _browser.PlayAsync(Row("One").Video!);
        chosen.Set();
        await more;
        Assert.Null(await play);
    }

    /// <summary>The viewer does not wait for the page.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // they went back instead
    public async Task A_refusal_that_comes_late_leaves_the_page_the_viewer_is_on(bool searches)
    {
        await SignInAsync();
        using var release = new ManualResetEventSlim();
        Core["children"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return Refusal;
        };
        var opening = _browser.OpenAsync(Row("Movies"));
        var searching = Task.CompletedTask;
        if (searches)
            searching = _browser.SearchAsync("night");
        else
            _browser.GoBack();
        release.Set();
        await Task.WhenAll(opening, searching);
        Core["search"] = _ => Items(Video("s2", "Of the shows"));
        await _browser.Background;

        Assert.NotNull(_browser.Notice);
        Assert.Equal(searches ? JellyfinPageKind.Search : JellyfinPageKind.Home, _browser.Current.Kind);
        if (searches)
        {
            Assert.Equal(2, Core.Requests("search").Count); // the first results may have had some of its titles
            _browser.GoBack();
        }
        Assert.False(_browser.CanGoBack);
    }

    [Fact]
    public async Task Signing_out_or_going_private_empties_the_way_back()
    {
        await SignInAsync();
        await _browser.OpenAsync(Row("Movies"));
        _app.Private = true;
        await _app.Service.PrivateChangedAsync();
        await _browser.Background;
        Assert.False(_browser.CanGoBack);
        Assert.Contains("Movies", Titles);

        await _browser.OpenAsync(Row("Movies"));
        await _app.Service.SignOutAsync();
        Assert.False(_browser.CanGoBack);
        Assert.Empty(Titles);
    }

    [Fact]
    public async Task A_window_opened_again_finds_the_account_signed_in()
    {
        await SignInAsync();
        using var second = new JellyfinBrowser(_app.Service, () => true);
        await second.Background;
        Assert.Equal(3, second.Current.Sections.Count);
    }

    [Fact]
    public async Task Play_returns_the_stream_for_the_player()
    {
        await SignInAsync();
        var result = await _browser.PlayAsync(Row("Half seen").Video!);
        Assert.Equal(new JellyfinPlayback(FakeJellyfin.Stream, "Half seen", 600), result!.Playback! with { Video = null });
        Assert.Equal("a1", Core.Requests("play")[0].GetProperty("id").GetString());
    }

    [Fact]
    public async Task Without_an_engine_nobody_is_told_to_install_the_player_again()
    {
        await SignInAsync();
        bool engineFailed = true;
        string Why() => JellyfinBrowser.WhyNot(engineFailed);
        using var browser = new JellyfinBrowser(_app.Service, () => false, Why);
        var titles = new JellyfinQueue(() => _app.Service, () => false, Why);

        Assert.Null(await browser.PlayAsync(Row("Fresh").Video!));
        Assert.Equal(JellyfinBrowser.NothingPlays, browser.Notice);
        Assert.Equal(JellyfinBrowser.NothingPlays, (await titles.OpenAsync(Row("Fresh").Video!, _ => Task.FromResult<JellyfinVersion?>(null))).Problem);
        Assert.DoesNotContain("einstall", browser.Notice);

        engineFailed = false; // the engine runs, but it lacks the part for Jellyfin
        Assert.Null(await browser.PlayAsync(Row("Fresh").Video!));
        Assert.Equal(JellyfinBrowser.PlaybackUnavailable, browser.Notice);
    }

    [Fact]
    public async Task A_player_that_cannot_open_the_stream_asks_for_none()
    {
        _canPlay = false;
        await SignInAsync();

        Assert.Null(await _browser.PlayAsync(Row("Fresh").Video!));

        Assert.Equal(JellyfinBrowser.PlaybackUnavailable, _browser.Notice);
        Assert.Empty(Core.Requests("play"));
    }

    [Fact]
    public async Task A_refused_play_is_explained_and_the_page_stays()
    {
        await SignInAsync();
        Core["play"] = _ => Error("Jellyfin did not offer a compatible original for Direct Play.");
        Assert.Null(await _browser.PlayAsync(Row("Fresh").Video!));
        Assert.StartsWith("Jellyfin did not offer", _browser.Notice);
        Assert.Null(_browser.Current.Error);
        Assert.NotEmpty(Titles);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public Task Leaving_the_page_or_choosing_again_drops_the_earlier_choice(bool leave) => Ui.RunAsync(async () =>
    {
        await SignInAsync();
        var video = Row("Fresh").Video!;
        await _browser.OpenAsync(Row("Movies"));
        using var arrived = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        Core["play"] = _ =>
        {
            arrived.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return $$"""{"stream":"{{FakeJellyfin.Stream}}","canResume":true}""";
        };
        var first = _browser.PlayAsync(video);
        Assert.True(arrived.Wait(TimeSpan.FromSeconds(10)));
        Task<JellyfinPlayResult?>? second = null;
        if (leave)
            _browser.GoBack();
        else
            second = _browser.PlayAsync(video);
        release.Set();

        Assert.Null(await first);
        if (second is not null)
            Assert.NotNull((await second)!.Playback);
    });
}
