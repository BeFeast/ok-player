using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The line over the rows of Up Next.</summary>
public sealed class QueueHeaderTests
{
    [Theory]
    [InlineData(true, "Night", true)]
    [InlineData(true, "", true)]       // it has no name
    [InlineData(false, "Night", true)] // the next entry is loading
    [InlineData(false, "", false)]     // a queue that waits, or nothing at all
    [InlineData(false, null, false)]
    public void Only_what_plays_has_a_card_above_the_queue(bool hasMedia, string? title, bool shown) =>
        Assert.Equal(shown, QueueHeader.HasNowPlaying(hasMedia, title));

    private static string At(string folder, string file) => Path.Combine(Path.GetTempPath(), folder, file);

    private static readonly string A = At("one", "a.flac"), B = At("one", "b.flac"), Other = At("two", "c.flac");

    private static Playlist Queue(params string[] items) => new(items, items[0], sort: false);

    private static Playlist Album() =>
        new(new[] { A, B }, A, sort: false) { Origin = QueueOrigin.Of("Evening Transit") };

    private static string? Header(Playlist? queue) => QueueHeader.For(queue)?.Text;

    [Fact]
    public void The_files_of_one_folder_are_from_this_folder() =>
        Assert.Equal("FROM THIS FOLDER \u00B7 2", Header(Queue(A, B)));

    [Fact]
    public void Entries_of_several_places_are_not()
    {
        Assert.Equal("IN THE QUEUE \u00B7 2", Header(Queue(A, Other)));
        Assert.Equal("IN THE QUEUE \u00B7 2", Header(Queue("https://example.test/a.mp3", "https://example.test/b.mp3")));
        Assert.Equal("IN THE QUEUE \u00B7 2", Header(Queue(A, "https://example.test/b.mp3")));
        Assert.Equal("IN THE QUEUE \u00B7 2", Header(Queue("a.mp3", "b.mp3")));
    }

    [Fact]
    public void An_album_goes_by_its_name_and_the_count_stands_apart()
    {
        QueueHeader header = QueueHeader.For(Album())!;
        Assert.Equal(("Evening Transit", " \u00B7 2"), (header.Title, header.Count));
        Assert.Equal(QueueOrigin.Mixed, QueueOrigin.Of("  "));
    }

    [Fact]
    public void Nothing_and_one_file_alone_have_no_header()
    {
        Assert.Null(QueueHeader.For(null));
        Assert.Null(QueueHeader.For(Queue(A)));
    }

    [Theory]
    [InlineData(QueueInsertMode.Append)]
    [InlineData(QueueInsertMode.PlayNext)]
    public void An_album_with_something_else_in_it_is_no_longer_that_album(QueueInsertMode mode)
    {
        Playlist queue = Album();
        queue.QueueInsert(A, [Other], mode);
        Assert.Equal("IN THE QUEUE \u00B7 3", Header(queue));
    }

    [Fact]
    public void Moving_and_removing_its_own_songs_keeps_the_name()
    {
        string c = At("one", "c.flac");
        var queue = new Playlist(new[] { A, B, c }, A, sort: false) { Origin = QueueOrigin.Of("Evening Transit") };
        Assert.Equal(1, queue.QueueInsert(A, [c], QueueInsertMode.PlayNext));
        Assert.Null(queue.QueueInsert(A, [B], QueueInsertMode.Append));
        Assert.True(queue.Remove(2));
        Assert.Equal("Evening Transit \u00B7 2", Header(queue));
    }

    [Fact]
    public void A_folder_stays_one_only_with_files_of_that_folder()
    {
        Playlist queue = Queue(A);
        queue.QueueInsert(A, [B], QueueInsertMode.Append);
        Assert.Equal("FROM THIS FOLDER \u00B7 2", Header(queue));
        queue.QueueInsert(A, [Other], QueueInsertMode.Append);
        Assert.Equal("IN THE QUEUE \u00B7 3", Header(queue));
        queue.QueueInsert(A, [At("one", "d.flac")], QueueInsertMode.Append);
        Assert.Equal("IN THE QUEUE \u00B7 4", Header(queue));
    }

    [Fact]
    public void After_a_restart_it_claims_a_folder_only_when_that_is_true()
    {
        Assert.Equal("FROM THIS FOLDER \u00B7 2", Header(Playlist.Restore([A, B], 1, [], RepeatMode.Off)));
        Assert.Equal("IN THE QUEUE \u00B7 2", Header(Playlist.Restore([A, Other], 0, [], RepeatMode.Off)));
    }

    [Fact]
    public void It_waits_and_comes_back_with_its_queue()
    {
        var lanes = new MediaLanes();
        lanes.Open(MediaLane.Music, inQueue: false, front: null);
        lanes.Open(chosen: null, inQueue: false, new ParkedLane(MediaLane.Music, A, Album()));
        Assert.Equal("Evening Transit \u00B7 2", Header(lanes.Return(front: null)!.Queue));
    }
}
