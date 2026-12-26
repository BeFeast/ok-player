using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using static OkPlayer.Tests.YouTube.FakeYouTubePage;

namespace OkPlayer.Tests.YouTube;

public sealed class YouTubeBrowserTests : IDisposable
{
    private static readonly TimeSpan Limit = TimeSpan.FromSeconds(30);
    private readonly FakeYouTubePage _core = new();
    private readonly YouTubeBrowser _browser;
    private readonly List<string> _said = [];

    public YouTubeBrowserTests()
    {
        _browser = new YouTubeBrowser(_ => _core, isPrivate: false, () => 12);
        _browser.Notified += _said.Add;
    }

    public void Dispose() => _browser.Dispose();

    private async Task SearchAsync(string words)
    {
        await _browser.FilterAsync(words);
        await _browser.SearchAsync();
    }

    private string[] Shown => [.. _browser.Page!.Items.Select(card => card.Id)];

    /// <summary>Holds the first fetch until told to go on.</summary>
    private (TaskCompletionSource Started, ManualResetEventSlim Go) HoldFetch(Func<YouTubeReply>? reply = null)
    {
        var (started, go) = (new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously), new ManualResetEventSlim());
        var next = _core.OnFetch;
        _core.OnFetch = (_, _) =>
        {
            _core.OnFetch = next;
            started.SetResult();
            Assert.True(go.Wait(Limit));
            return reply?.Invoke() ?? new YouTubeReply();
        };
        return (started, go);
    }

    [Fact]
    public async Task The_window_starts_with_an_invitation_to_search_and_no_network()
    {
        await _browser.RefreshAsync();

        Assert.Equal(("Discover videos", "Enter a topic above to search YouTube."), _browser.Placeholder);
        Assert.Equal(["for_me", "watch_later", "group:news"], _browser.Links.Select(link => link.Id));
        Assert.False(_browser.CanReload);
        Assert.Empty(_core.Fetches);
    }

    [Fact]
    public async Task A_search_lists_what_YouTube_found()
    {
        _core.OnFetch = (feed, _) =>
        {
            _core.Feeds[feed] = Of("a", "b");
            return new YouTubeReply();
        };
        await SearchAsync("  jazz ");

        Assert.Equal(["fetch search:jazz #0"], _core.Fetches);
        Assert.Equal(("jazz", "", false), (_browser.Query, _browser.Text, _browser.Busy));
        Assert.Equal(["a", "b"], Shown);
        Assert.Null(_browser.Placeholder);
    }

    [Theory]
    [InlineData("")]
    [InlineData("   ")]
    public async Task A_search_without_words_does_nothing(string words)
    {
        await SearchAsync(words);
        Assert.False(_browser.CanSearch);
        Assert.Equal(YouTubeBrowser.Home, _browser.Feed);
        Assert.Empty(_core.Fetches);
    }

    [Fact]
    public async Task Nothing_found_no_connection_and_a_refusal_look_different()
    {
        await SearchAsync("nothing");
        Assert.Equal(("No matching videos", "Try another filter or refresh the list."), _browser.Placeholder);

        foreach (string reason in new[] { "YouTube could not be reached.", "YouTube asked us to slow down. Try again in a minute." })
        {
            _core.OnFetch = (_, _) => new YouTubeReply(Error: reason);
            await SearchAsync("jazz");
            Assert.Equal((reason, ""), _browser.Placeholder);
            Assert.False(_browser.Busy);
        }

        _core.OnFetch = (feed, _) =>
        {
            _core.Feeds[feed] = Of("a");
            return new YouTubeReply();
        };
        await _browser.RetryAsync();
        Assert.Null(_browser.Error);
        Assert.Equal(["a"], Shown);
    }

    [Fact]
    public async Task Videos_seen_before_stay_when_the_connection_is_gone()
    {
        _core.Feeds["search:jazz"] = Of("a");
        _core.OnFetch = (_, _) => new YouTubeReply(Error: "YouTube could not be reached.");
        await SearchAsync("jazz");
        Assert.Equal(["a"], Shown);
        Assert.Null(_browser.Placeholder);
        Assert.Equal("YouTube could not be reached.", _browser.Error);
    }

    [Fact]
    public async Task The_lists_answer_while_YouTube_is_slow()
    {
        var (started, go) = HoldFetch();
        var search = SearchAsync("jazz");
        await started.Task.WaitAsync(Limit);
        Assert.True(_browser.Busy);

        _core.Feeds["watch_later"] = Of("kept");
        await _browser.OpenAsync("watch_later").WaitAsync(Limit);
        Assert.Equal(["kept"], Shown);
        Assert.False(_browser.Busy);
        go.Set();
        await search;
    }

    [Fact]
    public async Task A_late_answer_says_nothing_about_the_feed_that_replaced_it()
    {
        var (started, go) = HoldFetch(() => new YouTubeReply(Error: "too late"));
        var search = SearchAsync("slow");
        await started.Task.WaitAsync(Limit);
        _core.Feeds["search:fast"] = Of("fast");
        await SearchAsync("fast");
        go.Set();
        await search;

        Assert.Equal("fast", _browser.Query);
        Assert.Null(_browser.Error);
        Assert.Equal(["fast"], Shown);
    }

    [Fact]
    public async Task Going_private_starts_over_and_drops_what_was_asked_before()
    {
        var (started, go) = HoldFetch(() => new YouTubeReply(Error: "too late"));
        var search = SearchAsync("secret");
        await started.Task.WaitAsync(Limit);

        await _browser.SetPrivateAsync(true);
        go.Set();
        await search;

        Assert.Equal((YouTubeBrowser.Home, "", false, true),
            (_browser.Feed, _browser.Text, _browser.Busy, _browser.IsPrivate));
        Assert.Null(_browser.Error);
        Assert.StartsWith("Private session.", _browser.Banner);
        Assert.Contains("session True #1", _core.Asked);
        await SearchAsync("jazz");
        Assert.Equal("fetch search:jazz #1", _core.Fetches[^1]);
    }

    [Fact]
    public async Task More_comes_from_what_is_here_first_and_then_from_YouTube()
    {
        string[] ids = [.. Enumerable.Range(0, YouTubeBrowser.Batch + 5).Select(i => $"v{i}")];
        _core.Feeds["search:jazz"] = Of(ids) with { HasMore = true };
        await SearchAsync("jazz");
        Assert.True(_browser is { CanShowMore: true, CanLoadMore: false });

        await _browser.ShowMoreAsync();
        Assert.Equal(ids.Length, Shown.Length);
        Assert.Single(_core.Fetches);
        Assert.True(_browser is { CanShowMore: false, CanLoadMore: true });

        _core.OnFetch = (_, _) => new YouTubeReply(Error: "YouTube could not be reached.");
        await _browser.ShowMoreAsync();
        await _browser.RetryAsync();
        Assert.Equal(["fetch search:jazz more #0", "fetch search:jazz more #0"], _core.Fetches[1..]);
    }

    [Fact]
    public async Task A_mark_reaches_the_core_and_is_drawn_and_told()
    {
        await _browser.OpenAsync("watch_later");
        _core.OnChange = () =>
        {
            _core.Feeds["watch_later"] = Of("a");
            return new YouTubeReply(Toast: "Added to Watch Later");
        };
        await _browser.MarkAsync(Video("a"), YouTubeMark.Later);
        Assert.Contains("mark a Later", _core.Asked);
        Assert.Equal(["Added to Watch Later"], _said);
        Assert.Equal(["a"], Shown);

        _core.OnChange = () => new YouTubeReply(Error: "Could not save YouTube changes");
        await _browser.UndoAsync();
        await _browser.ToggleGroupAsync("UC1", _browser.Links.Single(link => link.Section == "groups"));
        Assert.Contains("group UC1 news", _core.Asked);
        Assert.Equal("Could not save YouTube changes", _said[^1]);
    }

    [Fact]
    public async Task A_filter_is_shown_at_once_and_saved()
    {
        await _browser.RefreshAsync();
        var first = _browser.SetPrefsAsync(prefs => prefs with { HideShorts = false });
        var second = _browser.SetPrefsAsync(prefs => prefs with { SortMode = YouTubeSortMode.Newest });
        await Task.WhenAll(first, second);
        Assert.True(_core.Saved is { HideShorts: false, SortMode: YouTubeSortMode.Newest });
        Assert.Equal(_core.Saved, _browser.Page!.Prefs);

        await _browser.SetPrefsAsync(prefs => prefs);
        Assert.Equal(2, _core.Asked.Count(line => line == "prefs"));
    }

    [Fact]
    public async Task What_the_player_watched_is_drawn_when_it_matters_and_never_in_private()
    {
        await _browser.RefreshAsync();
        int views = _core.Asked.Count;
        await _browser.WatchedAsync("a", 50, 100, false);
        Assert.Equal(views + 1, _core.Asked.Count);
        _core.OnChange = () => new YouTubeReply(Changed: true);
        await _browser.WatchedAsync("a", 100, 100, true);
        Assert.Equal(["progress a 50/100", "progress a 100/100 finished"], _core.Asked.Where(line => line.StartsWith("progress")));
        Assert.StartsWith("view", _core.Asked.Last());
        Assert.Empty(_said);

        await _browser.SetPrivateAsync(true);
        await _browser.WatchedAsync("b", 50, 100, false);
        Assert.DoesNotContain(_core.Asked, line => line.StartsWith("progress b"));
    }

    [Fact]
    public async Task Only_a_search_can_become_a_topic()
    {
        await _browser.ToggleTopicAsync();
        Assert.DoesNotContain(_core.Asked, line => line.StartsWith("topic"));
        await SearchAsync("jazz");
        await _browser.ToggleTopicAsync();
        Assert.Contains("topic jazz", _core.Asked);
    }

    [Theory]
    [InlineData(OkpCoreFailure.LibraryMissing, "is missing")]
    [InlineData(OkpCoreFailure.LoadFailed, "does not work here")]
    public async Task Without_the_core_the_window_says_what_to_do(OkpCoreFailure failure, string reason)
    {
        using var browser = new YouTubeBrowser(_ => throw new OkpCoreException(failure, "x"), isPrivate: false);
        await browser.RefreshAsync();
        Assert.Contains(reason, browser.CoreProblem);
        Assert.Null(browser.Placeholder);
        Assert.False(browser.CanSearch);
    }

    [Fact]
    public async Task A_page_that_does_not_answer_is_not_loading_for_ever()
    {
        bool broken = true;
        using var browser = new YouTubeBrowser(
            _ => broken ? throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "x") : _core, isPrivate: false);
        Assert.Equal("Loading videos\u2026", browser.Placeholder?.Title);
        await browser.RefreshAsync();
        Assert.False(browser.Waiting);
        Assert.Equal("Could not load YouTube", browser.Placeholder?.Title);

        broken = false;
        await browser.RetryAsync();
        Assert.Equal("Discover videos", browser.Placeholder?.Title);
    }

    [Fact]
    public async Task Closing_the_window_drops_a_running_search_and_frees_the_page()
    {
        var (started, go) = HoldFetch();
        var search = SearchAsync("jazz");
        await started.Task.WaitAsync(Limit);
        bool changed = false;
        _browser.Dispose();
        _browser.Changed += () => changed = true;
        go.Set();
        await search;
        await _browser.Idle.WaitAsync(Limit);
        Assert.True(_core.Disposed);
        Assert.False(changed);
    }

    [Theory]
    [InlineData(1004, 410, 2, false)] // a wide window with large text
    [InlineData(482, 313, 1, false)]  // a narrow one
    [InlineData(482, 410, 2, true)]   // both
    [InlineData(482, 410, 9, true)]
    public void The_title_of_the_page_gets_a_row_when_it_could_not_be_read(double width, double controls, double text, bool own) =>
        Assert.Equal(own, YouTubeText.TitleNeedsARow(width, controls, text));

    [Fact]
    public void A_video_is_put_into_words()
    {
        var card = Video("a");
        Assert.Equal(("2:05", "", "2 days ago · 1K views"),
            (YouTubeText.Length(card), YouTubeText.Badge(card), YouTubeText.Detail(card)));
        Assert.Equal("1:02:03", YouTubeText.Length(card with { Duration = 3723 }));
        Assert.Equal(("", ""), (YouTubeText.Length(card with { Duration = 0 }), YouTubeText.Length(card with { Duration = -1 })));
        Assert.Equal(("", "LIVE"), (YouTubeText.Length(card with { Duration = null }), YouTubeText.Badge(card with { Live = true })));
        Assert.Equal("Video a, Channel, SHORT, 2:05, 1K views, 40% watched, In Watch Later",
            YouTubeText.Spoken(card with { Short = true, Published = null, Percent = 40, Later = true }));
    }
}
