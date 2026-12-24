using OkPlayer.Core;
using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

/// <summary>"Play Next" and "Add to Queue" in the music library, and what its queues and songs are called.</summary>
public sealed class MusicInsertionTests : MusicFiles
{
    private const string Film = "/films/Interstellar.mkv";

    private static MusicSong Song(string name) => new($"/music/{name}.flac", name, null, "Album", null, "music", null, 1, null, null);

    private static string[] Paths(params string[] names) => [.. names.Select(name => $"/music/{name}.flac")];

    private static Playlist Queue(params string[] names) => new(Paths(names), Paths(names)[0], sort: false);

    private static MediaLanes MusicInFront(ParkedLane? film = null)
    {
        var lanes = new MediaLanes();
        lanes.Open(MediaLane.Music, inQueue: false, film);
        return lanes;
    }

    [Theory]
    [InlineData(QueueInsertMode.PlayNext, new[] { "a", "x", "y", "b" }, "2 songs play next.")]
    [InlineData(QueueInsertMode.Append, new[] { "a", "b", "x", "y" }, "2 songs were added to the music queue.")]
    public void Songs_go_into_the_music_in_front_and_what_plays_stays(QueueInsertMode mode, string[] expected, string message)
    {
        Playlist queue = Queue("a", "b");
        var insertion = MusicInsertion.Insert(MusicInFront(), queue, [Song("x"), Song("y")], mode);
        Assert.Equal(new MusicInsertion(MusicInsertionOutcome.Queued, Waits: false, message), insertion);
        Assert.Equal(Paths(expected), queue.Items);
        Assert.Equal(Paths("a")[0], queue.Current);
    }

    [Fact]
    public void While_a_film_plays_they_go_into_the_music_that_waits()
    {
        Playlist album = Queue("a", "b"), films = new([Film], Film);
        MediaLanes lanes = MusicInFront();
        lanes.Open(chosen: null, inQueue: false, new ParkedLane(MediaLane.Music, Paths("a")[0], album));

        var insertion = MusicInsertion.Insert(lanes, films, [Song("x")], QueueInsertMode.PlayNext);

        Assert.Equal((MusicInsertionOutcome.Queued, true), (insertion.Outcome, insertion.Waits));
        Assert.Equal("\u201Cx\u201D plays next when you return to the music.", insertion.Message);
        Assert.Equal(Paths("a", "x", "b"), album.Items);
        Assert.Equal([Film], films.Items);
        Assert.Equal(MediaLane.Video, lanes.Active);
        Assert.Equal(Paths("a")[0], lanes.Parked!.Source);
    }

    [Fact]
    public void Without_any_music_nothing_is_queued_and_the_film_is_left_alone()
    {
        Playlist films = new([Film], Film);
        Assert.Equal(MusicInsertionOutcome.NoMusic,
            MusicInsertion.Insert(new MediaLanes(), films, [Song("x")], QueueInsertMode.Append).Outcome);
        Assert.Equal([Film], films.Items);

        // The song was closed, and the film still waits.
        MediaLanes lanes = MusicInFront(new ParkedLane(MediaLane.Video, Film, films));
        Assert.Equal(MusicInsertionOutcome.NoMusic,
            MusicInsertion.Insert(lanes, front: null, [Song("x")], QueueInsertMode.PlayNext).Outcome);
        Assert.Equal([Film], films.Items);
    }

    [Fact]
    public void What_is_queued_already_is_not_queued_twice()
    {
        Playlist queue = Queue("a", "b", "c");
        MediaLanes lanes = MusicInFront();
        Assert.Equal(MusicInsertionOutcome.AlreadyQueued,
            MusicInsertion.Insert(lanes, queue, [Song("a"), Song("b")], QueueInsertMode.Append).Outcome);
        Assert.Equal("1 song plays next.",
            MusicInsertion.Insert(lanes, queue, [Song("a"), Song("c")], QueueInsertMode.PlayNext).Message);
        Assert.Equal(Paths("a", "c", "b"), queue.Items);
    }

    [Fact]
    public void Play_next_means_next_also_when_shuffled()
    {
        for (int seed = 0; seed < 20; seed++)
        {
            string[] all = Paths("a", "b", "c", "d", "e", "f");
            var queue = new Playlist(all, all[2], new Random(seed), sort: false) { Shuffle = true };
            queue.Next();
            string current = queue.Current!;
            string[] rest = [.. queue.ShuffledOrder.Skip(2).Select(i => queue.Items[i]).Where(path => path != all[5])];
            MusicSong[] songs = current == all[5] ? [Song("x"), Song("y")] : [Song("x"), Song("f")];

            MusicInsertion.Insert(MusicInFront(), queue, songs, QueueInsertMode.PlayNext);

            Assert.Equal(current, queue.Current);
            Assert.Equal(queue.Count, queue.ShuffledOrder.Distinct().Count());
            var after = new List<string>();
            while (queue.Next() is { } next)
                after.Add(next);
            Assert.Equal([.. songs.Select(song => song.Path), .. rest], after);
        }
    }

    // ---- the library ----

    private MusicLibrary TwoAlbums()
    {
        Write("m/One/1.flac", Flac("ALBUM=First Light", "ARTIST=Night Harbour", "TITLE=a"));
        Write("m/One/2.flac", Flac("ALBUM=First Light", "ARTIST=Night Harbour", "TITLE=b"));
        Write("m/Two/1.flac", Flac("ALBUM=Evening Transit", "ARTIST=Night Harbour", "TITLE=c"));
        Write("m/Two/2.wav");
        return new MusicLibrary(Scan(At("m")).Tracks);
    }

    private static string? Header(MusicGroup group) =>
        QueueHeader.For(MusicQueue.From(group.Songs, origin: group.Origin)!.ToPlaylist())?.Text;

    [Fact]
    public void A_queue_is_called_after_what_was_played()
    {
        MusicLibrary library = TwoAlbums();
        Assert.Equal("First Light \u00B7 2", Header(library.Groups(MusicView.Albums).Single(album => album.Title == "First Light")));
        Assert.Equal("Night Harbour \u00B7 4", // the file without tags is of that album too
            Header(library.Groups(MusicView.Artists).Single(artist => artist.Title == "Night Harbour")));
        Assert.Equal("FROM THIS FOLDER \u00B7 2", Header(library.Groups(MusicView.Folders)[0]));

        var found = library.Find(MusicView.Albums, "first");
        Assert.Equal("IN THE QUEUE \u00B7 2", QueueHeader.For(MusicQueue.From(found)!.ToPlaylist())!.Text);
    }

    [Fact]
    public void Songs_without_an_artist_are_not_called_after_one()
    {
        Write("u/1.wav");
        Write("u/2.wav");
        var artist = Assert.Single(new MusicLibrary(Scan(At("u")).Tracks).Groups(MusicView.Artists));
        Assert.Equal("IN THE QUEUE \u00B7 2", Header(artist));
    }

    [Fact]
    public void The_album_of_a_song_is_found_only_when_the_library_has_it()
    {
        MusicLibrary library = TwoAlbums();
        Assert.Equal("Evening Transit", library.AlbumOf(At("m/Two/1.flac"))?.Title);
        Assert.Null(library.AlbumOf(At("m/Two/3.flac")));
        Assert.Null(MusicLibrary.Empty.AlbumOf(At("m/Two/1.flac")));
    }

    [Fact]
    public async Task The_folders_are_read_for_a_playing_song_once_and_only_when_they_may_have_it()
    {
        string song = Write("m/One/1.flac", Flac("ALBUM=First Light"));
        var catalog = new MusicCatalog(new MusicFolderStore(At("folders.json"), () => false), new MusicScanner());
        Assert.Null(catalog.ScanFor(song)); // no folders
        Assert.Equal(MusicFolderEdit.Done, catalog.Folders.Add(At("m")));
        Assert.Null(catalog.ScanFor(At("elsewhere/1.flac")));

        Task? scan = catalog.ScanFor(song);
        Assert.NotNull(scan);
        await scan;
        Assert.Equal("First Light", catalog.Library.AlbumOf(song)?.Title);
        Assert.Null(catalog.ScanFor(song));
    }
}
