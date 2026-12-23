using OkPlayer.Core;

namespace OkPlayer.Tests;

public class OpenTrackerTests
{
    private readonly OpenTracker _opens = new();

    private CancellationTokenSource OpenYouTube()
    {
        _opens.CancelLookup();
        _opens.Accept(engineIsWaiting: true);
        _opens.NextGeneration();
        return _opens.BeginLookup();
    }

    [Fact]
    public void A_folder_without_media_does_not_end_a_running_lookup()
    {
        using var lookup = OpenYouTube();

        int scan = _opens.NextGeneration(); // the folder is dropped and scanned; nothing is found
        Assert.Equal(scan, _opens.Generation);

        // yt-dlp answers now: its result, or its error, must still reach the player.
        Assert.True(_opens.IsCurrent(lookup));
        Assert.False(lookup.IsCancellationRequested);
    }

    [Fact]
    public void A_newer_open_ends_a_running_lookup()
    {
        using var first = OpenYouTube();
        using var second = OpenYouTube();
        Assert.True(first.IsCancellationRequested);
        Assert.False(_opens.IsCurrent(first));

        _opens.EndLookup(first); // the late end of the first leaves the second alone
        Assert.True(_opens.IsCurrent(second));
        _opens.EndLookup(second);
        Assert.False(_opens.LookupInFlight);
        Assert.False(second.IsCancellationRequested);
    }

    [Fact]
    public void File_events_during_a_lookup_belong_to_the_previous_file()
    {
        _opens.Accept(engineIsWaiting: false);
        Assert.False(_opens.EngineIsWaiting);

        using var lookup = OpenYouTube();
        Assert.True(_opens.EngineIsWaiting);
        _opens.EndLookup(lookup); // it failed: the engine still has nothing to load
        Assert.True(_opens.EngineIsWaiting);

        using var retry = OpenYouTube();
        _opens.SourceFound();
        Assert.False(_opens.EngineIsWaiting);

        using var replaced = OpenYouTube();
        _opens.Accept(engineIsWaiting: false); // a local file replaces the lookup
        Assert.False(_opens.EngineIsWaiting);
    }
}
