using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Tests.Jellyfin;

namespace OkPlayer.Tests;

/// <summary>What was open in a private session stays out of History when the session is over, as on macOS and Linux
/// (<c>closing_a_private_open_after_turning_privacy_off_leaves_no_trace</c> in <c>okp-session</c>).</summary>
public sealed class PrivateOpensTests : IDisposable
{
    private const string Film = "/films/a.mkv", Next = "/films/b.mkv", Third = "/films/c.mkv", Song = "/music/a.flac";
    private const string Video = "https://www.youtube.com/watch?v=abcdefghijk";

    private readonly string _dir = Directory.CreateTempSubdirectory("okplayer-private-").FullName;
    private readonly HistoryService _history;
    private readonly QueueResume _queue = new FakeQueueCore().Resume;

    public PrivateOpensTests() => _history = Saved();

    public void Dispose() => Directory.Delete(_dir, recursive: true);

    /// <summary>What the next start finds.</summary>
    private HistoryService Saved() => new(Path.Combine(_dir, "history.json"));

    private string[] Kept => [.. Saved().All().Select(entry => entry.Path).Order()];

    // The calls of the player, in its order.

    private void Private(bool on)
    {
        _history.Private = on;
        _queue.PrivateChanged(on);
    }

    /// <param name="inQueue">From Up Next, or because the entry before has ended.</param>
    /// <param name="anew">It gets a queue of its own.</param>
    private void Open(string path, bool inQueue = false, bool byViewer = true, bool anew = true)
    {
        Watch();
        _history.Opened(path, byViewer, fromPrivate: _queue.OpensFromPrivate(inQueue));
        _history.Loaded();
        if (!inQueue && (anew || _queue.BeginsAnew(inQueue)))
            _queue.QueueOpened(_history.Private);
        _open = path;
        Watch();
    }

    private string? _open;

    private void Watch()
    {
        if (_open is { } path)
            _history.Record(path, 100, 6000);
    }

    private void Close()
    {
        Watch();
        _open = null;
        _history.Closed();
    }

    [Theory]
    [InlineData(Film, Film)]
    [InlineData("https://youtu.be/abcdefghijk?t=9", Video)]
    public void What_was_opened_in_a_private_session_leaves_no_trace_when_it_ends_first(string opened, string listed)
    {
        Private(true);
        Open(opened);
        Private(false);
        Watch(); // the timer, going Home
        Assert.False(_history.Records(listed)); // and the YouTube lists hear of nothing
        Assert.False(_history.AddBookmark(opened, 5));
        Assert.False(_history.AddUserChapter(opened, 5, "x"));
        Assert.True(_history.IsFromPrivate(listed));
        Close();
        Assert.Empty(_history.All());
        Assert.Empty(_history.Recents(10));
        Assert.Empty(Kept);

        Open(opened);
        Assert.True(_history.Records(listed));
        Assert.True(_history.AddBookmark(opened, 5));
        Assert.Equal([listed], Kept);
    }

    /// <summary>As the shared session: it stops being written down when the session begins, with the place it had.</summary>
    [Fact]
    public void What_was_open_before_the_session_is_not_written_down_after_it_either()
    {
        Open(Film);
        Private(true);
        _history.Record(Film, 3000, 6000);
        Private(false);
        _history.Record(Film, 4000, 6000);
        Assert.Equal(100, Saved().Get(Film)!.Position);
        _history.Closed();
        _history.Record(Film, 4000, 6000);
        Assert.Equal(100, Saved().Get(Film)!.Position);

        Open(Film);
        _history.Record(Film, 4000, 6000);
        Assert.Equal(4000, Saved().Get(Film)!.Position);
    }

    [Fact]
    public void Nothing_open_when_the_session_began_is_nothing_to_remember()
    {
        Open(Film);
        Close();
        Private(true);
        Private(false);
        Open(Next, byViewer: false);
        _history.Record(Film, 200, 6000);
        Assert.Equal([Film, Next], Kept);
    }

    [Theory]
    [InlineData(true)]  // Next, or a click in Up Next
    [InlineData(false)] // the entry before has ended
    public void The_next_files_of_a_queue_of_the_session_stay_out_until_a_new_one_begins(bool byViewer)
    {
        Private(true);
        Open(Film);
        Private(false);
        Open(Next, inQueue: true, byViewer);
        Open(Third, inQueue: true, byViewer);
        Assert.Empty(Kept);

        Open(Next, anew: false); // from the folder, which is that of the queue
        Assert.False(_queue.Guest);
        Open(Third, inQueue: true, byViewer: true);
        Assert.Equal([Next, Third], Kept);
    }

    /// <summary>As the shared session, from the place it had before the private one.</summary>
    [Fact]
    public void A_later_queue_that_comes_to_the_file_by_itself_brings_it_back()
    {
        Open(Film);
        Close();
        Private(true);
        Open(Film);
        _history.Record(Film, 3000, 6000);
        Private(false);
        Open(Next); // another queue, which has the film too
        _history.Opened(Film, byViewer: false);
        Assert.Equal(100, _history.Get(Film)!.Position);
        _history.Record(Film, 4000, 6000);
        Assert.Equal(100, Saved().Get(Film)!.Position); // it has not loaded
        _history.Loaded();
        _history.Record(Film, 4000, 6000);
        Assert.Equal(4000, Saved().Get(Film)!.Position);
    }

    /// <summary>What the viewer removed stays removed, whatever private session comes and goes.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // removed first, and opened in a private session after that
    public void A_queue_that_comes_to_a_removed_file_does_not_bring_it_back(bool before)
    {
        Open(Film);
        if (before)
            _history.Remove(Film);
        Private(true);
        Open(Film);
        _history.ChosenAgain(Film);
        if (!before)
            _history.Remove(Film);
        Private(false);
        Open(Next);
        Open(Film, inQueue: true, byViewer: false);
        Assert.False(_history.IsFromPrivate(Film));
        Assert.True(_history.IsRemoved(Film));
        Assert.Equal([Next], Kept);

        _history.Opened(Film, byViewer: true, again: true); // back from under a song
        _history.Loaded();
        Assert.True(_history.IsRemoved(Film));
        Open(Film);
        Assert.Equal([Film, Next], Kept);
    }

    [Fact]
    public void Only_a_file_that_the_queue_comes_to_from_another_one_loses_the_mark()
    {
        Private(true);
        Open(Film);
        Private(false);
        _history.Opened(Film, byViewer: false); // it repeats
        _history.Loaded();
        Assert.True(_history.IsFromPrivate(Film));

        Open(Next);
        foreach (bool byViewer in new[] { false, true })
        {
            _history.Opened(Film, byViewer, again: true); // back from under a song
            _history.Loaded();
            Assert.True(_history.IsFromPrivate(Film));
        }

        Open(Next);
        _history.Opened(Film, byViewer: false); // its private session begins before it has loaded
        Private(true);
        Private(false);
        _history.Loaded();
        Assert.True(_history.IsFromPrivate(Film));

        _queue.QueueOpened(false);
        Open(Next);
        _history.Opened(Film, byViewer: false); // it did not load
        _history.Closed();
        _history.Loaded();
        Assert.True(_history.IsFromPrivate(Film));

        Open(Next);
        _history.Opened(Film, byViewer: false);
        _history.Opened(Film, byViewer: false); // asked for once more on its way
        _history.Loaded();
        Assert.False(_history.IsFromPrivate(Film));
    }

    /// <summary>The queue was there before the session, and was in front in it.</summary>
    [Fact]
    public void The_queue_that_was_in_front_in_the_session_is_one_of_it()
    {
        Open(Film);
        Private(true);
        Private(false);
        Open(Next, inQueue: true);
        Assert.Equal([Film], Kept);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)] // the session goes on
    public void What_was_chosen_in_the_session_and_read_after_it_stays_out(bool over)
    {
        Private(true);
        int switches = _queue.PrivateSwitches;
        if (over)
            Private(false);
        _queue.OpensAcross(switches);
        Open(Film);
        _queue.OpenedSince(switches);
        if (!over)
            Private(false);
        Watch();
        Open(Next, inQueue: true, byViewer: false);
        Assert.Empty(Kept);
        Open(Third);
        Assert.Equal([Third], Kept);
    }

    [Fact]
    public void A_choice_of_the_session_that_does_not_open_does_not_count_for_the_next_one()
    {
        Private(true);
        int switches = _queue.PrivateSwitches;
        Private(false);
        _queue.OpensAcross(switches);
        _queue.DidNotOpen();
        Open(Film);
        Assert.Equal([Film], Kept);
    }

    /// <summary>A list whose first entry is a list, or a list that is an entry of the queue.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void A_list_in_a_list_of_the_session_is_one_of_it(bool inQueue)
    {
        Private(true);
        int outer = _queue.ReadsList(inQueue: false);
        if (inQueue)
            Open(Film);
        Private(false);
        if (!inQueue)
            _queue.OpensAcross(outer);
        int inner = _queue.ReadsList(inQueue);
        _queue.OpensAcross(inner);
        Open(Next);
        _queue.OpenedSince(inner);
        Watch();
        Open(Third, inQueue: true, byViewer: false);
        Assert.Empty(Kept);
    }

    [Fact]
    public void What_is_opened_while_a_list_of_the_session_is_read_is_not_one_of_it()
    {
        Private(true);
        int outer = _queue.ReadsList(inQueue: false);
        Private(false);
        _queue.OpensAcross(outer);
        _queue.ReadsList(inQueue: false); // the list in it
        Open(Film);
        Assert.Equal([Film], Kept);
    }

    [Fact]
    public void A_list_that_is_chosen_after_the_session_is_like_any_other()
    {
        Private(true);
        Open(Film);
        Private(false);
        int switches = _queue.ReadsList(inQueue: false);
        _queue.OpensAcross(switches);
        Open(Next);
        _queue.OpenedSince(switches);
        Assert.Equal([Next], Kept);
        Assert.False(_queue.Guest);
    }

    [Fact]
    public void Coming_back_to_what_waited_is_not_opening_it_but_choosing_it_on_Home_is()
    {
        Private(true);
        Open(Film);
        Private(false);
        _history.Opened(Song, byViewer: true); // the film is parked
        _history.Opened(Film, byViewer: true, again: true);
        Watch();
        Assert.Empty(Kept);
        _history.ChosenAgain(Film);
        Watch();
        Assert.Equal([Film], Kept);
    }

    [Fact]
    public void In_the_session_no_choice_brings_it_back()
    {
        Open(Film);
        Private(true);
        _history.ChosenAgain(Film);
        Open(Film);
        Private(false);
        _history.Record(Film, 4000, 6000);
        Assert.Equal(100, Saved().Get(Film)!.Position);
    }

    private bool FromPrivate(string path, Playlist queue, string? front, bool inQueue = false, bool returning = false) =>
        _queue.OpensFromPrivate(path, inQueue, queue, front, returning, _history.IsFromPrivate(path));

    /// <summary>The policy after the session gives a Jellyfin title a new location. The next one of a private queue is
    /// private, and the one in front is what it was.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // it only waited in the session, or was chosen since
    public void A_title_of_a_private_queue_is_private_under_its_new_location_too(bool played)
    {
        const string Old = "okpjellyfin://old/Jellyfin.mkv", New = "okpjellyfin://new/Jellyfin.mkv";
        const string Later = "okpjellyfin://later/Jellyfin.mkv", Other = "okpjellyfin://other/Jellyfin.mkv";
        Private(true);
        if (played)
            Open(Old);
        Private(false);
        Assert.True(_queue.Guest);
        var queue = new Playlist([New, Later, Film], New, sort: false);
        _history.Renamed(Old, New);
        Assert.Equal(played, FromPrivate(New, queue, front: Old));
        Assert.False(_history.IsFromPrivate(Old));
        Assert.True(FromPrivate(Later, queue, front: New));
        Assert.True(FromPrivate(Film, queue, front: New, inQueue: true));
        Assert.False(FromPrivate(Film, queue, front: New));  // from outside
        Assert.False(FromPrivate(Other, queue, front: New)); // chosen now

        Assert.Equal(played, FromPrivate(New, queue, front: Song, returning: true)); // from under a song
        _history.Opened(New, byViewer: true, again: true);
        Assert.Equal(played, _history.IsFromPrivate(New));
    }

    /// <summary>A file under a song, chosen in the session. Its drive answered only after it.</summary>
    [Fact]
    public void What_comes_back_after_the_session_it_was_chosen_in_is_of_that_session()
    {
        var queue = new Playlist([Film, Next], Film, sort: false);
        Private(true);
        int switches = _queue.PrivateSwitches;
        _queue.OpensAcross(switches);
        Assert.False(FromPrivate(Film, queue, front: Song, returning: true));
        Private(false);
        _queue.OpensAcross(switches);
        Assert.True(FromPrivate(Film, queue, front: Song, returning: true));
        _queue.QueueReturned(withheld: false);
        _queue.OpenedSince(switches);
        Assert.True(_queue.Guest);
        Assert.False(FromPrivate(Film, queue, front: Song, returning: true)); // the next return is none of it
    }

    /// <summary>As after a YouTube sign-in, and when YouTube does not play the first video: the queue has gone on to the next
    /// one before that opens.</summary>
    [Fact]
    public void A_video_of_a_private_queue_that_was_chosen_since_stays_public_and_the_next_one_private()
    {
        const string After = "https://www.youtube.com/watch?v=bbbbbbbbbbb";
        Private(true);
        Open(Video);
        Private(false);
        var queue = new Playlist([Video, After], Video, sort: false);
        Assert.True(FromPrivate(Video, queue, front: Video, inQueue: true));
        _history.ChosenAgain(Video);
        Assert.False(FromPrivate(Video, queue, front: Video, inQueue: true));
        queue.SetCurrent(After);
        Assert.True(FromPrivate(After, queue, front: Video, inQueue: true));
    }

    /// <summary>A queue has come to a video that was open in the session. YouTube asks for an account, the viewer signs in, and
    /// the video opens once more before it has ever loaded.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // the viewer opened the queue after the session
    public void A_video_that_opens_again_after_the_sign_in_is_as_private_as_its_queue(bool ofTheSession)
    {
        Private(true);
        Open(Video);
        if (ofTheSession)
            Open(Film);
        Private(false);
        if (!ofTheSession)
            Open(Film);
        var queue = new Playlist([Film, Video], Film, sort: false);
        _history.Opened(Video, byViewer: false, fromPrivate: FromPrivate(Video, queue, front: Film, inQueue: true));
        Assert.True(_history.IsFromPrivate(Video)); // so far
        queue.SetCurrent(Video);

        _history.Opened(Video, byViewer: true, fromPrivate: FromPrivate(Video, queue, front: Video, inQueue: true));
        Assert.Equal(ofTheSession, _queue.PrivateLookup(_history, Video)());
        _history.Loaded();
        Assert.Equal(!ofTheSession, _history.Records(Video));
    }

    /// <summary>A song of an album that was played in the session is opened from Explorer, as any other file: it belongs to
    /// Video then, and the album waits.</summary>
    [Theory]
    [InlineData(true, false)]
    [InlineData(true, true)] // it is the next one of the album
    [InlineData(false, false)]
    public void A_song_of_a_private_album_that_is_opened_from_elsewhere_leaves_the_music(bool ofTheSession, bool inQueue)
    {
        const string Other = "/music/b.flac";
        var album = new Playlist([Song, Other], Song, sort: false);
        var lanes = new MediaLanes();
        Private(ofTheSession);
        lanes.Open(MediaLane.Music, inQueue: false, front: null);
        _queue.QueueOpened(ofTheSession);
        if (ofTheSession)
            Assert.True(_queue.GoesOn(album, Other, inQueue)); // still in the session
        Private(false);
        if (!ofTheSession)
            _queue.QueueOpened(privateSession: false);

        bool leaves = ofTheSession && !inQueue;
        Assert.Equal(!leaves, _queue.GoesOn(album, Other, inQueue));
        Assert.False(_queue.GoesOn(album, Film, inQueue));
        lanes.Open(chosen: null, _queue.GoesOn(album, Other, inQueue), new ParkedLane(MediaLane.Music, Song, album));
        Assert.Equal(leaves ? MediaLane.Video : MediaLane.Music, lanes.Active);
        Assert.Equal(leaves, lanes.Parked is not null);
    }

    [Fact]
    public void A_title_that_waits_is_released_when_the_viewer_chooses_it_but_not_in_the_session()
    {
        Private(true);
        Open(Film);
        _history.Chosen(Film);
        Private(false);
        Assert.True(_history.IsFromPrivate(Film));
        _history.Chosen(Film);
        Assert.False(_history.IsFromPrivate(Film));
    }

    /// <summary>An album of the session is parked, and an ordinary queue comes to one of its songs.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // it only waited there while the session was on
    public void A_song_that_comes_back_is_as_private_as_it_was_whatever_came_to_it_since(bool inTheSession)
    {
        Private(inTheSession);
        Open(Song);
        Private(false);
        var parked = new ParkedLane(MediaLane.Music, Song, null) { Private = _history.IsFromPrivate(Song) }.Copy(0);
        Open(Film);
        Private(true);
        Private(false);
        parked.Guest = true;
        Open(Next);
        Open(Song, inQueue: true, byViewer: false);
        Assert.False(_history.IsFromPrivate(Song));
        Assert.Equal(100, _history.Get(Song)!.Position);

        bool fromPrivate = _queue.OpensFromPrivate(
            Song, inQueue: false, parked.Queue, front: Song, returning: true, parked.Private);
        _history.Opened(Song, byViewer: true, again: true, fromPrivate);
        _queue.QueueReturned(parked.Withheld, parked.Guest);
        _history.Loaded();
        _history.Record(Song, 600, 6000);
        Assert.Equal(inTheSession, _history.IsPrivate(Song));
        Assert.Equal(inTheSession ? 100 : 600, Saved().Get(Song)!.Position);
        Assert.True(_queue.OpensFromPrivate(inQueue: true)); // the song after it, either way
    }

    /// <summary>The server refused the song before it, so it was never open. It opens when the viewer presses Play.</summary>
    [Theory]
    [InlineData(true)] // the queue is of a private session, which is over by then
    [InlineData(false)] // it only waited through one
    public void What_a_stopped_queue_waits_at_is_as_private_as_the_queue(bool inTheSession)
    {
        var queue = new Playlist([Song, Next], Song, sort: false);
        if (inTheSession)
            Private(true);
        Open(Song);
        queue.SetCurrent(Next);
        _queue.StopsAt(_history, Next);
        _history.Closed();
        if (!inTheSession)
            Private(true);
        Private(false);
        Assert.Equal(inTheSession, _history.IsPrivate(Next));

        _history.Opened(Next, byViewer: true, fromPrivate: FromPrivate(Next, queue, front: Next, inQueue: true));
        _history.Loaded();
        _history.Record(Next, 600, 6000);
        Assert.Equal(!inTheSession, Saved().Get(Next) is not null);

        _history.Opened(Next, byViewer: true); // chosen by itself
        _history.Loaded();
        _history.Record(Next, 700, 6000);
        Assert.NotNull(Saved().Get(Next));
    }

    /// <summary>The viewer turns to a song before the file has loaded that an ordinary queue has come to, and goes back.</summary>
    [Theory]
    [InlineData(false, false)]
    [InlineData(false, true)] // twice
    [InlineData(true, false)] // a private session began and ended under the song
    public void A_file_that_was_on_its_way_when_a_song_parked_it_is_ordinary_once_it_loads(bool session, bool twice)
    {
        Private(true);
        Open(Film);
        Private(false);
        Open(Next);
        Assert.False(_history.IsReached(Next));
        _history.Opened(Film, byViewer: false, fromPrivate: _queue.OpensFromPrivate(inQueue: true));
        _open = null;
        for (int i = 0; i < (twice ? 2 : 1); i++)
        {
            Assert.True(_history.IsReached(Film));
            Assert.False(_history.IsReached(Next));
            var lanes = new MediaLanes();
            lanes.Open(MediaLane.Music, inQueue: false, new ParkedLane(MediaLane.Video, Film, null)
            {
                Guest = _queue.Guest, Private = _history.IsFromPrivate(Film), Reached = _history.IsReached(Film),
            }.Copy(0));
            Open(Song);
            Assert.False(_history.IsReached(Film));
            _open = null;
            if (session)
            {
                Private(true);
                lanes.Withhold(privateSession: true);
                Private(false);
            }
            var parked = lanes.Parked!;
            bool fromPrivate = _queue.OpensFromPrivate(
                Film, inQueue: false, parked.Queue, front: Song, returning: true, parked.ReturnsPrivate);
            _history.Opened(Film, byViewer: true, again: true, fromPrivate, parked.Arrives);
            _queue.QueueReturned(parked.Withheld, parked.Guest);
            Assert.True(_history.IsPrivate(Film)); // nothing of it is written down before it is there
        }
        _history.Loaded();
        _history.Record(Film, 600, 6000);
        Assert.Equal(session, _history.IsPrivate(Film));
        Assert.Equal(session ? null : 600, Saved().Get(Film)?.Position);
    }

    [Fact]
    public void A_parked_queue_takes_along_whose_it_is()
    {
        var lanes = new MediaLanes();
        Open(Film);
        lanes.Open(MediaLane.Music, inQueue: false, new ParkedLane(MediaLane.Video, Film, null) { Guest = _queue.Guest });
        lanes.Withhold(); // History was cleared: that makes it none of a private session
        Assert.False(lanes.Parked!.Guest);
        lanes.Withhold(privateSession: true);
        Assert.True(lanes.Parked.Copy(0).Guest);

        _queue.QueueReturned(lanes.Parked.Withheld, lanes.Parked.Guest);
        Open(Next, inQueue: true);
        Assert.Equal([Film], Kept);
        _queue.HistoryCleared();
        _queue.QueueOpened(privateSession: false);
        _queue.HistoryCleared();
        Assert.Equal((true, false), (_queue.Withheld, _queue.Guest));
    }
}
