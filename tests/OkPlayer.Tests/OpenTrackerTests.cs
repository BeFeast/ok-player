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

    /// <summary>What the player does with the events of A when B is opened while they wait for the UI thread.</summary>
    [Fact]
    public void Events_of_the_file_before_do_not_load_the_next_one()
    {
        var place = new ResumePlace();
        bool loaded = false;
        double duration = 0;
        void Loaded(int open) => loaded |= open == _opens.Current;
        void Length(int open, double seconds) => duration = open == _opens.Current ? seconds : duration;

        _opens.Begin();
        int a = _opens.Current; // file-loaded and duration of A are raised, but not handled yet
        _opens.Begin();
        int b = _opens.Current;
        place.Remembered = 1200;
        Loaded(a);
        Length(a, 5000);
        Assert.Null(place.Take(loaded, "b.mkv", duration));
        Length(b, 7200);
        Loaded(b);
        Assert.Equal(1200, place.Take(loaded, "b.mkv", duration));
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
