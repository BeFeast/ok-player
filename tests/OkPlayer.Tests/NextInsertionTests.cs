using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>"Play Next" on Home and in History: which queue it goes into, and what the user is told.</summary>
public sealed class NextInsertionTests
{
    private const string Film = "/films/a.mkv", Later = "/films/b.mkv", New = "/films/new.mkv";
    private const string Song = "/music/a.flac", Next = "/music/b.flac", NewSong = "/music/new.flac";
    private const string Online = "https://www.youtube.com/watch?v=aB3dE5gH7jK";

    private static Playlist Films() => new([Film, Later], Film, sort: false);

    private static Playlist Songs() => new([Song, Next], Song, sort: false);

    /// <summary>Music plays, and a film may wait.</summary>
    private static MediaLanes MusicInFront(Playlist? films = null)
    {
        var lanes = new MediaLanes();
        lanes.Open(MediaLane.Music, inQueue: false, films is null ? null : new ParkedLane(MediaLane.Video, Film, films));
        return lanes;
    }

    /// <summary>A film plays while music waits.</summary>
    private static MediaLanes MusicBehind(Playlist songs)
    {
        MediaLanes lanes = MusicInFront();
        lanes.Open(chosen: null, inQueue: false, new ParkedLane(MediaLane.Music, Song, songs));
        return lanes;
    }

    [Theory]
    [InlineData(New)]
    [InlineData(Online)]
    public void A_video_plays_after_the_one_that_plays(string video)
    {
        Playlist films = Films();
        var insertion = NextInsertion.Insert(new MediaLanes(), films, video, "New");
        Assert.Equal(new NextInsertion(NextInsertionOutcome.Queued, Waits: false, "\u201CNew\u201D plays next."), insertion);
        Assert.Equal([Film, video, Later], films.Items);
        Assert.Equal(Film, films.Current);
        Assert.Equal(video, films.PeekNext);
    }

    [Fact]
    public void One_that_is_in_the_queue_moves_up()
    {
        Playlist films = new([Film, Later, New], Film, sort: false);
        Assert.Equal(NextInsertionOutcome.Queued, NextInsertion.Insert(new MediaLanes(), films, New, "New").Outcome);
        Assert.Equal([Film, New, Later], films.Items);
    }

    [Fact]
    public void A_song_goes_into_the_music_that_waits_and_never_after_a_film()
    {
        Playlist films = Films(), songs = Songs();
        var insertion = NextInsertion.Insert(MusicBehind(songs), films, NewSong, "New");
        Assert.Equal((true, "\u201CNew\u201D plays next when you return to the music."), (insertion.Waits, insertion.Message));
        Assert.Equal([Song, NewSong, Next], songs.Items);
        Assert.Equal([Film, Later], films.Items);

        insertion = NextInsertion.Insert(new MediaLanes(), films, NewSong, "New");
        Assert.Equal(NextInsertionOutcome.NoQueue, insertion.Outcome);
        Assert.StartsWith("No music is playing.", insertion.Message);
        Assert.Equal([Film, Later], films.Items);
    }

    [Fact]
    public void A_film_goes_into_the_video_that_waits_and_never_after_a_song()
    {
        Playlist films = Films(), songs = Songs();
        var insertion = NextInsertion.Insert(MusicInFront(films), songs, New, "New");
        Assert.Equal((true, "\u201CNew\u201D plays next when you return to the video."), (insertion.Waits, insertion.Message));
        Assert.Equal([Film, New, Later], films.Items);
        Assert.Equal([Song, Next], songs.Items);

        insertion = NextInsertion.Insert(MusicInFront(), songs, New, "New");
        Assert.Equal(NextInsertionOutcome.NoQueue, insertion.Outcome);
        Assert.StartsWith("No video is playing.", insertion.Message);
        Assert.Equal([Song, Next], songs.Items);
    }

    [Fact]
    public void A_film_that_waits_without_its_folder_gets_a_queue()
    {
        var lanes = new MediaLanes();
        lanes.Open(MediaLane.Music, inQueue: false, new ParkedLane(MediaLane.Video, Film, null) { Repeat = RepeatMode.All });
        Assert.Equal(NextInsertionOutcome.NoQueue, NextInsertion.Insert(lanes, null, NewSong, "New").Outcome);
        Assert.Null(lanes.Parked!.Queue);

        Assert.True(NextInsertion.Insert(lanes, Songs(), New, "New") is { Outcome: NextInsertionOutcome.Queued, Waits: true });
        Assert.Equal([Film, New], lanes.Parked.Queue!.Items);
        Assert.Equal((Film, RepeatMode.All), (lanes.Parked.Source, lanes.Parked.Queue.Repeat));
    }

    [Fact]
    public void A_song_opened_from_a_folder_or_from_history_is_music_too()
    {
        Playlist songs = Songs(); // in the video lane, as everything that was not chosen in Music
        Assert.Equal(NextInsertionOutcome.Queued, NextInsertion.Insert(new MediaLanes(), songs, NewSong, "New").Outcome);
        Assert.Equal([Song, NewSong, Next], songs.Items);
    }

    [Fact]
    public void What_plays_or_waits_cannot_be_next()
    {
        Playlist films = Films(), songs = Songs();
        Assert.Equal(new NextInsertion(NextInsertionOutcome.Current, false, "\u201CA\u201D is playing already."),
            NextInsertion.Insert(new MediaLanes(), films, Film, "A"));
        Assert.Equal(new NextInsertion(NextInsertionOutcome.Current, true, "\u201CA\u201D is waiting already."),
            NextInsertion.Insert(MusicInFront(films), songs, Film, "A"));
        Assert.Equal([Film, Later], films.Items);
    }

    [Fact]
    public void With_nothing_open_nothing_starts()
    {
        Assert.Equal(NextInsertionOutcome.NoQueue, NextInsertion.Insert(new MediaLanes(), null, New, "New").Outcome);
        Assert.Equal(NextInsertionOutcome.NoQueue, NextInsertion.Insert(new MediaLanes(), null, NewSong, "New").Outcome);
    }
}
