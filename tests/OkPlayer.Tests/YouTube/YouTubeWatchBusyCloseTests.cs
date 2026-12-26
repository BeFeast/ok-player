using OkPlayer.Core;

namespace OkPlayer.Tests.YouTube;

/// <summary>By itself: it takes every thread that other tests would need.</summary>
[CollectionDefinition(nameof(YouTubeWatchBusyCloseTests), DisableParallelization = true)]
public sealed class YouTubeWatchByItself;

[Collection(nameof(YouTubeWatchBusyCloseTests))]
public sealed class YouTubeWatchBusyCloseTests
{
    [Fact]
    public async Task The_last_mark_is_written_also_when_every_shared_thread_is_taken()
    {
        var page = new FakeYouTubePage();
        var watch = new YouTubeWatch(() => page);
        using var free = new ManualResetEventSlim();
        // The pool gets one or two threads more in a second, so these last for longer than the wait below.
        Task[] taken = [.. Enumerable.Range(0, ThreadPool.ThreadCount + 200).Select(_ => Task.Run(() => free.Wait()))];
        try
        {
            watch.Report(null, "a", 30, 100, finished: false);
            watch.Finish(TimeSpan.FromSeconds(5));

            Assert.Equal(["progress a 30/100"], page.Asked);
            Assert.True(page.Disposed);
        }
        finally
        {
            free.Set();
            await Task.WhenAll(taken);
        }
    }

    /// <summary>What fails in one of them does not end the player, and the next one is written.</summary>
    [Fact]
    public void A_mark_that_fails_does_not_stop_the_next_one()
    {
        var page = new FakeYouTubePage();
        int opened = 0;
        var watch = new YouTubeWatch(() => opened++ == 0 ? throw new InvalidOperationException() : page);

        watch.Report(null, "a", 30, 100, finished: false);
        watch.Report(null, "b", 40, 100, finished: false);
        watch.Finish(TimeSpan.FromSeconds(30));

        Assert.Equal(["progress b 40/100"], page.Asked);
    }
}
