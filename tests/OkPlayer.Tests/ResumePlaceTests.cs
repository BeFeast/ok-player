using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

public class ResumePlaceTests
{
    private const string Film = @"C:\media\b.mkv";
    private readonly ResumePlace _place = new();

    /// <summary>B is opened over A, whose length was still on its way (#1592).</summary>
    [Theory]
    [InlineData(null, 1200.0)]
    [InlineData(30.0, null)]
    public void The_length_of_the_file_before_does_not_use_up_the_place(double? exact, double? remembered)
    {
        (_place.Exact, _place.Remembered) = (exact, remembered);
        Assert.Null(_place.Take(loaded: false, Film, duration: 5000)); // of A
        Assert.Null(_place.Take(loaded: false, Film, duration: 7200)); // of B, before it is loaded
        Assert.Equal(exact ?? remembered, _place.Take(loaded: true, Film, duration: 7200));
        Assert.Null(_place.Take(loaded: true, Film, duration: 7201)); // once
    }

    [Theory]
    [InlineData(300, 20, false, true)]   // History was read late, near the start
    [InlineData(300, 31, false, false)]  // and well into the film
    [InlineData(300, 250, true, true)]   // the moved film was found: only the further place counts
    [InlineData(300, 301, true, false)]
    public void A_place_that_comes_late_is_gone_to(double place, double position, bool found, bool goes) =>
        Assert.Equal(goes, ResumePlace.GoesToLate(place, position, found));

    [Theory]
    [InlineData(300, 250, true, false, true)]  // the moved film was found, but films do not go on where they were left
    [InlineData(300, 250, true, true, false)]  // the player goes there
    [InlineData(300, 301, true, false, false)] // the viewer is further already
    [InlineData(1800, 31, false, true, true)]    // History was read late, and the viewer is well into the film
    [InlineData(1800, 30, false, true, false)]   // the player goes there
    [InlineData(1800, 1801, false, true, false)] // the viewer is further already
    [InlineData(1800, 31, false, false, false)]  // every film starts over
    public void A_place_that_comes_late_and_is_not_gone_to_stays_in_History(
        double place, double position, bool found, bool resume, bool stays) =>
        Assert.Equal(stays, ResumePlace.StaysInHistory(place, position, found, resume));

    [Fact]
    public void A_length_that_comes_after_the_file_is_waited_for()
    {
        _place.Remembered = 1200;
        Assert.Null(_place.Take(loaded: true, Film, duration: 0));
        Assert.Equal(1200, _place.Take(loaded: true, Film, duration: 7200));
    }

    [Fact]
    public void A_named_place_comes_first_and_waits_until_the_stream_is_long_enough()
    {
        (_place.Exact, _place.Remembered) = (90, 1200);
        Assert.Null(_place.Take(loaded: true, Film, duration: 10));
        Assert.Equal(90, _place.Take(loaded: true, Film, duration: 7200));
        Assert.Null(_place.Take(loaded: true, Film, duration: 7200));
    }

    [Fact]
    public void A_place_beyond_a_live_stream_is_given_up_once_that_plays()
    {
        _place.Exact = 300;
        Assert.Null(_place.Take(loaded: true, Film, duration: 8, position: 0.2));
        Assert.Equal(300, _place.Exact);
        Assert.Null(_place.Take(loaded: true, Film, duration: 14, position: 6));
        Assert.Null(_place.Take(loaded: true, Film, duration: 301, position: 293)); // no jump five minutes later
    }

    [Fact]
    public void The_start_and_the_end_are_places_too_when_they_are_named()
    {
        _place.Exact = 0;
        Assert.Equal(0, _place.Take(loaded: true, Film, duration: 100));
        _place.Exact = 100;
        Assert.Equal(99.5, _place.Take(loaded: true, Film, duration: 100));
    }

    [Theory]
    [InlineData(100)]  // still the beginning
    [InlineData(7190)] // the end
    public void A_remembered_place_at_the_beginning_or_the_end_is_dropped(double place)
    {
        _place.Remembered = place;
        Assert.Null(_place.Take(loaded: true, Film, duration: 7200));
        Assert.Null(_place.Remembered);
    }

    [Fact]
    public void Media_is_left_where_it_is_or_where_it_has_still_to_go()
    {
        Assert.Equal(1800, _place.Left(loaded: true, 1800, 7200));
        Assert.Equal(0, _place.Left(loaded: true, 1800, 7200, Video with { IsLive = true }));
        Assert.Null(_place.Left(loaded: true, 1800, 7200, Video with { IsSubstitute = true })); // History knows the film's
        Assert.Equal(7200, _place.Left(loaded: true, 7200.3, 7200));
        Assert.Equal(0, _place.Left(loaded: false, 1800, 7200)); // the numbers of the media before
        _place.Remembered = 1200;
        Assert.Null(_place.Left(loaded: false, 0, 0)); // History knows it
        _place.Exact = 90;
        Assert.Equal(90, _place.Left(loaded: true, 0, 7200));
    }

    // ---- a YouTube video when the player closes (#1313) ----

    private static readonly YouTubeVideo Video = new()
    {
        WatchUrl = "https://www.youtube.com/watch?v=SameVideo01", MediaUrl = "https://example.com/v",
    };

    private double? Next(YouTubeVideo? video, bool loaded, double position = 0, bool reachedEnd = false,
        double? inHistory = null, bool openedBeforeHistory = false) =>
        _place.ForNextStart(video, loaded, position, loaded ? 600 : 0, reachedEnd, inHistory, openedBeforeHistory);

    [Theory]
    [InlineData(90.0, 300.0, 90)]  // the link names a second
    [InlineData(0.0, 300.0, 0)]    // or the beginning
    [InlineData(null, 300.0, 300)] // it goes on where History has it
    [InlineData(null, null, 0)]    // "Play from start", though History has a place
    public void A_video_that_is_still_opening_returns_where_it_is_about_to_start(double? exact, double? remembered, double place)
    {
        (_place.Exact, _place.Remembered) = (exact, remembered);
        Assert.Equal(place, Next(video: null, loaded: false, inHistory: 300)); // looked up
        Assert.Equal(place, Next(Video, loaded: false, inHistory: 300));       // loading
    }

    [Fact]
    public void A_video_opened_before_History_was_read_returns_at_its_place_there()
    {
        Assert.Equal(300, Next(video: null, loaded: false, inHistory: 300, openedBeforeHistory: true));
        Assert.Equal(0, Next(video: null, loaded: false, openedBeforeHistory: true));
        Assert.Equal(40, Next(Video, loaded: true, position: 40, inHistory: 300, openedBeforeHistory: true));
    }

    [Fact]
    public void A_video_watched_to_its_end_returns_at_its_beginning_unless_the_viewer_went_back()
    {
        Assert.Equal(0, Next(Video, loaded: true, position: 600.2, reachedEnd: true));
        Assert.Equal(200, Next(Video, loaded: true, position: 200, reachedEnd: true));
        Assert.Equal(200, Next(Video, loaded: true, position: 200));
        _place.Exact = 600; // it was parked at its end and is opened again
        Assert.Equal(0, Next(video: null, loaded: false, reachedEnd: true));
    }

    [Fact]
    public void A_live_broadcast_has_no_place_and_a_trailer_does_not_change_the_one_of_its_film()
    {
        Assert.Equal(0, Next(Video with { IsLive = true }, loaded: true, position: 40));
        Assert.Equal(300, Next(Video with { IsSubstitute = true }, loaded: true, position: 40, inHistory: 300));
        Assert.Null(Next(Video with { IsSubstitute = true }, loaded: true, position: 40));
    }

    /// <summary>The film loads, with its place in History still to go to, when the viewer deletes that.</summary>
    [Theory]
    [InlineData(null, false)]                // the whole History
    [InlineData(Film, false)]
    [InlineData(@"C:\media\other.mkv", true)]
    public void A_place_removed_from_History_while_the_film_loads_is_not_gone_to(string? removed, bool goes)
    {
        var history = new HistoryService(path: null);
        history.Record(Film, 1200, 7200);
        history.Record(@"C:\media\other.mkv", 60, 7200);
        history.Opened(Film, byViewer: true);
        _place.Remembered = history.Get(Film)!.Position;
        history.Cleared += () => _place.HistoryRemoved(history, Film); // as the player does
        history.Removed += _ => _place.HistoryRemoved(history, Film);

        if (removed is null)
            history.Clear();
        else
            history.Remove(removed);

        Assert.Equal(goes ? 1200.0 : (double?)null, _place.Take(loaded: true, Film, duration: 7200));
    }

    [Fact]
    public void A_place_somebody_named_stays_when_History_is_cleared()
    {
        var history = new HistoryService(path: null);
        history.Opened(Film, byViewer: true);
        _place.Exact = 30;
        history.Clear();
        _place.HistoryRemoved(history, Film);
        _place.HistoryRemoved(history, null); // nothing is open
        Assert.Equal(30, _place.Take(loaded: true, Film, duration: 7200));
    }
}
