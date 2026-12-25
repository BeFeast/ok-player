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

        int scan = _opens.Choose(); // the folder is dropped and scanned; nothing is found
        Assert.Equal(scan, _opens.Choice);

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

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void Of_two_slow_choices_the_later_one_opens_whichever_is_read_first(bool firstIsReadFirst)
    {
        var opened = new List<string>();
        void Read(string name, int chosen)
        {
            if (chosen != _opens.Choice)
                return;
            opened.Add(name);
            _opens.Choose(); // as the player does when it opens media
            _opens.Begin();
            _opens.NextGeneration();
        }
        int list = _opens.Choose(), saved = _opens.Choose(); // an .m3u on a slow share, then a saved playlist

        foreach (bool first in new[] { firstIsReadFirst, !firstIsReadFirst })
            Read(first ? "m3u" : "saved", first ? list : saved);

        Assert.Equal(["saved"], opened);
    }

    [Fact]
    public void A_playlist_that_comes_to_nothing_leaves_the_film_its_folder()
    {
        _opens.Begin();
        int film = _opens.NextGeneration(); // its folder is being listed
        _opens.Choose();                    // a playlist is read meanwhile, and cannot be
        _opens.BeginList(loading: false);   // so is an .m3u
        _opens.EndList();
        Assert.Equal(film, _opens.Generation);

        _opens.NextGeneration(); // another film
        Assert.NotEqual(film, _opens.Generation);
    }

    /// <summary>A queue comes to an .m3u, whose entries are there only when it has been read.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // the viewer opens it
    public void The_first_file_of_a_nested_list_opens_as_the_list_did(bool movesOn)
    {
        const string film = "/films/removed.mkv";
        var history = new OkPlayer.App.Services.HistoryService(null);
        history.Opened(film, byViewer: true);
        history.Record(film, 100, 6000);
        history.Remove(film);
        void OpenFile() => history.Opened(film, byViewer: !_opens.MovesOn);

        bool list = false;
        _opens.Open(movesOn, () => list = _opens.BeginList(loading: false));
        Assert.False(_opens.MovesOn); // whatever the viewer opens while it is read is their own choice

        _opens.Open(list, OpenFile);
        history.Record(film, 100, 6000);
        Assert.Equal(movesOn, history.Get(film) is null); // it stays removed, or is back

        OpenFile();
        history.Record(film, 100, 6000);
        Assert.NotNull(history.Get(film));
    }

    [Fact]
    public void A_playlist_file_gives_back_only_the_spinner_it_has()
    {
        Assert.Null(_opens.EndList());

        _opens.BeginList(loading: false);
        Assert.False(_opens.EndList()); // nothing else loads: the spinner goes
        Assert.Null(_opens.EndList());

        _opens.Accept(engineIsWaiting: false);
        _opens.BeginList(loading: true);
        Assert.True(_opens.EndList()); // the film that was loading before keeps it

        _opens.Accept(engineIsWaiting: true); // a video whose lookup the playlist file has ended
        _opens.BeginList(loading: true);
        Assert.False(_opens.EndList());

        _opens.BeginList(loading: false);
        _opens.Begin(); // a film is opened: the spinner is its own now
        Assert.Null(_opens.EndList());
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
