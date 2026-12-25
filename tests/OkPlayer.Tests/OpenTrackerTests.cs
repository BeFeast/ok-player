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

        ListOpen? list = null;
        _opens.Open(movesOn, () => list = _opens.BeginList(loading: false));
        Assert.False(_opens.MovesOn); // whatever the viewer opens while it is read is their own choice

        _opens.OpenFrom(list!, OpenFile);
        history.Record(film, 100, 6000);
        Assert.Equal(movesOn, history.Get(film) is null); // it stays removed, or is back

        OpenFile();
        history.Record(film, 100, 6000);
        Assert.NotNull(history.Get(film));
    }

    /// <summary>What the player does when it opens a file: at once, or the first one of a list that was read.</summary>
    private void OpenFile(HomeNavigation page)
    {
        if (!_opens.KeepsPage)
            _opens.Choose();
        _opens.Begin();
        page.Opening(_opens.KeepsPage);
    }

    /// <summary>And a list, which has to be read first.</summary>
    private ListOpen OpenList()
    {
        if (!_opens.KeepsPage)
            _opens.Choose();
        return _opens.BeginList(loading: false);
    }

    private ListOpen QueueComesToList()
    {
        ListOpen? list = null;
        _opens.OpenOnPage(keepsPage: true, () => list = OpenList());
        Assert.False(_opens.KeepsPage); // what the viewer opens while it is read is not of the queue
        return list!;
    }

    /// <summary>The viewer is on Home or in History, and a folder they have chosen is still being read.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void A_nested_list_opens_as_any_next_entry_does(bool nested)
    {
        var page = new HomeNavigation();
        page.ShowHistory(active: true);
        int folder = _opens.Choose();

        if (nested)
        {
            ListOpen list = QueueComesToList();
            Assert.True(_opens.IsWanted(list));
            _opens.OpenFrom(list, () => OpenFile(page));
        }
        else
        {
            _opens.OpenOnPage(keepsPage: true, () => OpenFile(page));
        }

        Assert.Equal(PlayerPage.History, page.Page(hasMedia: true, loading: false));
        Assert.Equal(folder, _opens.Choice); // the folder still opens once it is read
        Assert.False(_opens.KeepsPage);
    }

    [Fact]
    public void A_list_the_viewer_opens_takes_them_to_the_video_and_wins_over_what_they_chose_before()
    {
        var page = new HomeNavigation();
        page.ShowHome(active: true);
        int folder = _opens.Choose();
        ListOpen list = OpenList();
        Assert.NotEqual(folder, _opens.Choice);
        Assert.True(_opens.IsWanted(list));

        _opens.OpenOnPage(keepsPage: true, () => OpenFile(page)); // the queue goes on while it is read
        Assert.Equal(PlayerPage.Home, page.Page(hasMedia: true, loading: false));
        Assert.True(_opens.IsWanted(list)); // which is no later choice

        _opens.OpenFrom(list, () => OpenFile(page));
        Assert.Equal(PlayerPage.Video, page.Page(hasMedia: true, loading: false));
        Assert.False(_opens.IsWanted(list));
    }

    [Theory]
    [InlineData("chosen")] // by the viewer, and still being read
    [InlineData("next")]   // Previous was pressed: the queue plays something else by now
    [InlineData("again")]  // the queue has come to a list once more
    public void A_nested_list_that_is_read_too_late_does_not_open(string meanwhile)
    {
        ListOpen list = QueueComesToList();
        if (meanwhile == "chosen")
            _opens.Choose();
        else if (meanwhile == "next")
            _opens.OpenOnPage(keepsPage: true, () => OpenFile(new HomeNavigation()));
        else
            Assert.True(_opens.IsWanted(QueueComesToList()));
        Assert.False(_opens.IsWanted(list));
    }

    /// <summary>A film gets a new location, which takes the server a while, and the viewer has gone to History.</summary>
    [Fact]
    public void What_is_loaded_once_more_leaves_the_viewer_where_they_are()
    {
        var page = new HomeNavigation();
        page.ShowHistory(active: true);
        int choice = _opens.Choice;
        _opens.OpenAgain(() =>
        {
            Assert.False(_opens.MovesOn); // the viewer has chosen it
            OpenFile(page);
        });
        Assert.Equal(PlayerPage.History, page.Page(hasMedia: true, loading: false));
        Assert.Equal(choice, _opens.Choice);

        page.ReturnToVideo();
        _opens.OpenAgain(() => OpenFile(page));
        Assert.Equal(PlayerPage.Loading, page.Page(hasMedia: false, loading: true));
    }

    /// <summary>The viewer has opened one, and meanwhile the queue comes to another, which is empty or cannot be read.</summary>
    [Fact]
    public void Of_two_lists_that_are_read_the_last_one_gives_the_spinner_back()
    {
        ListOpen own = OpenList();
        ListOpen nested = QueueComesToList();
        Assert.Null(_opens.EndList(nested)); // the other one is still being read
        Assert.True(_opens.IsWanted(own));
        Assert.False(_opens.EndList(own));
        Assert.Null(_opens.EndList(own));

        QueueComesToList();
        nested = QueueComesToList(); // this one took its place, and nobody ends the first
        Assert.False(_opens.EndList(nested));

        OpenList();
        QueueComesToList();
        Assert.False(_opens.EndList()); // the viewer chose something: nobody waits for either
        Assert.Null(_opens.EndList());
    }

    /// <summary>A film loads, the queue comes to a list, and Next is pressed while that is read: it comes to it once more. The
    /// spinner is there by then, whoever has put it there.</summary>
    [Theory]
    [InlineData(false, false, false)]
    [InlineData(true, false, true)]
    [InlineData(true, true, false)] // the film has failed meanwhile, or was closed
    public void The_spinner_stays_for_a_film_only_while_it_loads(bool loads, bool ends, bool stays)
    {
        _opens.Begin();
        _opens.Accept(engineIsWaiting: false);
        ListOpen Comes(bool loading)
        {
            ListOpen? list = null;
            _opens.OpenOnPage(keepsPage: true, () => list = _opens.BeginList(loading));
            return list!;
        }
        Comes(loading: loads);
        if (ends)
            _opens.LoadEnded();
        Assert.Equal(stays, _opens.EndList(Comes(loading: true)));
    }

    /// <summary>The file before the list could not be moved to the Recycle Bin, or has a new location.</summary>
    [Fact]
    public void A_nested_list_still_opens_when_what_was_open_is_opened_again()
    {
        var page = new HomeNavigation();
        page.ShowHistory(active: true);
        int choice = _opens.Choice;
        ListOpen list = QueueComesToList();
        _opens.OpenAgain(() =>
        {
            Assert.False(_opens.MovesOn);
            OpenFile(page);
        });
        Assert.Equal(PlayerPage.History, page.Page(hasMedia: true, loading: false));
        Assert.Equal(choice, _opens.Choice);
        Assert.True(_opens.IsWanted(list));
        Assert.True(_opens.NextIsRead);

        _opens.OpenFrom(list, () => OpenFile(page));
        Assert.False(_opens.IsWanted(list));
        Assert.False(_opens.NextIsRead);
    }

    /// <summary>The viewer is in History, and what played is moved to the Recycle Bin there, or breaks off, while the queue reads
    /// what comes next.</summary>
    [Theory]
    [InlineData("opens", true)]
    [InlineData("empty", false)]
    [InlineData("chosen", false)] // the viewer closes it themselves
    public void What_closes_while_the_next_list_is_read_does_not_pull_the_viewer_to_the_video(string then, bool stays)
    {
        var page = new HomeNavigation();
        page.ShowHistory(active: true);
        ListOpen list = QueueComesToList();
        if (then == "chosen")
            _opens.Choose();
        page.Closed(_opens.NextIsRead);
        Assert.Equal(PlayerPage.History, page.Page(hasMedia: false, loading: false));
        Assert.False(page.CanReturn(hasMedia: false, loading: false));
        if (then == "empty")
        {
            _opens.EndList(list);
            page.Closed(_opens.NextIsRead);
        }
        Assert.Equal(stays, page.Away);
        if (stays)
        {
            _opens.OpenFrom(list, () => OpenFile(page));
            page.Loaded();
            Assert.Equal(PlayerPage.History, page.Page(hasMedia: true, loading: false));
        }
    }

    /// <summary>What played has closed. A list the viewer opened comes to nothing, while the queue still reads its own.</summary>
    [Fact]
    public void An_empty_list_of_the_viewer_leaves_them_in_History_while_the_queue_reads_its_next_one()
    {
        var page = new HomeNavigation();
        page.ShowHistory(active: true);
        _opens.Choose();
        ListOpen own = _opens.BeginList(loading: false);
        ListOpen next = QueueComesToList();
        page.Closed(_opens.NextIsRead);

        _opens.EndList(own);
        page.Closed(_opens.NextIsRead);
        Assert.True(page.Away);
        _opens.EndList(next);
        page.Closed(_opens.NextIsRead);
        Assert.False(page.Away);
    }

    /// <summary>An item has ended, and the player goes on to the next one.</summary>
    [Fact]
    public void An_entry_that_the_queue_opens_by_itself_keeps_the_page_and_is_no_choice()
    {
        var seen = new List<(bool, bool)>();
        ListOpen? list = null;
        _opens.Open(movesOn: true, () => _opens.OpenOnPage(keepsPage: true, () =>
        {
            seen.Add((_opens.MovesOn, _opens.KeepsPage));
            list = _opens.BeginList(loading: false);
        }));
        seen.Add((_opens.MovesOn, _opens.KeepsPage));
        _opens.OpenFrom(list!, () => seen.Add((_opens.MovesOn, _opens.KeepsPage)));
        Assert.Equal([(true, true), (false, false), (true, true)], seen);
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
