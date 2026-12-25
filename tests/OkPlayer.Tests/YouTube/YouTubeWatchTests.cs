using OkPlayer.Core;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Tests.YouTube;

public sealed class YouTubeWatchTests
{
    private static readonly TimeSpan Limit = TimeSpan.FromSeconds(30);
    private readonly List<FakeYouTubePage> _opened = [];
    private readonly YouTubeWatch _watch;

    public YouTubeWatchTests() => _watch = new YouTubeWatch(() =>
    {
        _opened.Add(new FakeYouTubePage());
        return _opened[^1];
    });

    [Fact]
    public void Steps_that_matter_are_told_once_and_the_page_is_freed()
    {
        foreach (double position in new[] { 0, 1, 2, 5, 6.5, 6.5, 30 })
            _watch.Report(null, "a", position, 100, finished: false);
        _watch.Report(null, "a", 30, 0, finished: false);
        _watch.Report(null, "a", 31, 100, finished: true);
        _watch.Report(null, "b", 31, 100, finished: false);
        _watch.Finish(Limit);

        Assert.Equal(["progress a 1/100", "progress a 6.5/100", "progress a 30/100", "progress a 31/100 finished", "progress b 31/100"],
            Assert.Single(_opened).Asked);
        Assert.True(_opened[0].Disposed);
    }

    /// <summary>Two pages would not see each other's changes.</summary>
    [Fact]
    public async Task An_open_window_is_told_instead()
    {
        _watch.Report(null, "a", 10, 100, finished: false);
        var core = new FakeYouTubePage();
        using var window = new YouTubeBrowser(_ => core, isPrivate: false);
        _watch.Report(window, "a", 20, 100, finished: false);
        await window.Idle.WaitAsync(Limit);
        _watch.Report(null, "a", 30, 100, finished: false);
        _watch.Finish(Limit);

        Assert.Equal(["progress a 20/100"], core.Asked);
        Assert.Equal([["progress a 10/100"], ["progress a 30/100"]], _opened.Select(page => page.Asked.ToArray()));
    }

    [Fact]
    public void A_page_that_read_the_lists_of_a_former_account_is_let_go()
    {
        _watch.Report(null, "a", 10, 100, finished: false);
        _watch.AccountReplaced();
        _watch.Report(null, "a", 30, 100, finished: false);
        _watch.Finish(Limit);
        Assert.Equal([["progress a 10/100"], ["progress a 30/100"]], _opened.Select(page => page.Asked.ToArray()));
        Assert.True(_opened[0].Disposed);
    }

    [Fact]
    public async Task Clearing_the_history_forgets_what_was_watched_once_and_starts_with_a_new_page()
    {
        _watch.Report(null, "a", 10, 100, finished: false);
        Assert.True(await _watch.ClearedAsync(null).WaitAsync(Limit));
        _watch.Report(null, "a", 10, 100, finished: false);
        _watch.Finish(Limit);
        Assert.Equal([["progress a 10/100"], ["clear watched", "progress a 10/100"]],
            _opened.Select(page => page.Asked.ToArray()));
    }

    [Fact]
    public async Task Clearing_the_history_reaches_an_open_window_also_in_a_private_session()
    {
        var core = new FakeYouTubePage();
        using var window = new YouTubeBrowser(_ => core, isPrivate: true);
        Assert.True(await _watch.ClearedAsync(window).WaitAsync(Limit));
        Assert.Equal("clear watched", core.Asked.First());
        Assert.StartsWith("view", core.Asked.Last());
        Assert.Empty(_opened);

        core.OnChange = () => new YouTubeReply(Error: "held");
        Assert.False(await _watch.ClearedAsync(window).WaitAsync(Limit));
    }

    [Fact]
    public async Task Without_the_core_nothing_happens()
    {
        var watch = new YouTubeWatch(() => throw new OkpCoreException(OkpCoreFailure.LibraryMissing, "x"));
        Assert.False(await watch.ClearedAsync(null).WaitAsync(Limit));
        watch.Report(null, "a", 10, 100, finished: false);
        watch.Finish(Limit);
    }
}
