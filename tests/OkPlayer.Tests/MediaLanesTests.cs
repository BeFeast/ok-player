using System.Text.Json;
using System.Text.Json.Serialization;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The film and the music beside each other: what is in front, and what waits.</summary>
public sealed class MediaLanesTests
{
    private const string Film = "/films/Interstellar.mkv";
    private const string Song = "/music/02.flac";

    private sealed record Case(string Name, Step[] Steps);

    private sealed record Step(
        string Do, MediaLane? Lane, string? Queue, double Left, string? Front, MediaLane Active, Waiting? Parked);

    private sealed record Waiting(string Queue, MediaLane Lane, double Position);

    private static string SharedCases()
    {
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            string file = Path.Combine(dir.FullName, "rust", "crates", "okp-core", "tests", "fixtures", "media_lanes.json");
            if (File.Exists(file))
                return File.ReadAllText(file);
        }
        throw new FileNotFoundException("media_lanes.json not found above the test output directory");
    }

    /// <summary>The cases the shared core is held to as well (media_lanes.rs).</summary>
    [Fact]
    public void The_shared_cases()
    {
        var options = new JsonSerializerOptions(JsonSerializerDefaults.Web);
        options.Converters.Add(new JsonStringEnumConverter(JsonNamingPolicy.SnakeCaseLower));
        var cases = JsonSerializer.Deserialize<Case[]>(SharedCases(), options)!;
        Assert.NotEmpty(cases);
        foreach (var (name, steps) in cases)
        {
            var lanes = new MediaLanes();
            string? front = null;
            foreach (var (index, step) in steps.Index())
            {
                var outgoing = front is null ? null : new ParkedLane(lanes.Active, front, null) { Position = step.Left };
                switch (step.Do)
                {
                    case "choose":
                        lanes.Open(step.Lane!.Value, inQueue: false, outgoing);
                        front = step.Queue;
                        break;
                    case "return":
                        front = lanes.Return(outgoing)!.Source;
                        break;
                    case "close":
                        front = null;
                        break;
                    default:
                        Assert.Fail($"unknown step {step.Do}");
                        break;
                }
                var parked = lanes.Parked is { } waits ? new Waiting(waits.Source, waits.Lane, waits.Position!.Value) : null;
                Assert.Equal((name, index, step.Front, step.Active, step.Parked), (name, index, front, lanes.Active, parked));
            }
        }
    }

    private static MediaLanes WithSong(out ParkedLane film)
    {
        var lanes = new MediaLanes();
        film = new ParkedLane(MediaLane.Video, Film, new Playlist([Film, "/films/b.mkv"], Film)) { Position = 4320 };
        Assert.True(lanes.Open(MediaLane.Music, inQueue: false, film));
        return lanes;
    }

    private static ParkedLane Album() => new(MediaLane.Music, Song, new Playlist(["/music/01.flac", Song], Song));

    [Fact]
    public void A_song_from_Music_parks_a_film_even_when_its_queue_has_the_song()
    {
        var lanes = new MediaLanes();
        var film = new ParkedLane(MediaLane.Video, Film, null);
        Assert.True(lanes.Open(MediaLane.Music, inQueue: true, film));
        Assert.Same(film, lanes.Parked);
    }

    [Fact]
    public void An_open_from_elsewhere_parks_the_song_but_a_step_in_its_queue_does_not()
    {
        var lanes = WithSong(out var film);
        Assert.False(lanes.Open(chosen: null, inQueue: true, Album()));
        Assert.Equal((MediaLane.Music, film), (lanes.Active, lanes.Parked));

        var album = Album();
        Assert.True(lanes.Open(chosen: null, inQueue: false, album));
        Assert.Equal((MediaLane.Video, album), (lanes.Active, lanes.Parked));

        Assert.False(lanes.Open(chosen: null, inQueue: false, film)); // another film
        Assert.Same(album, lanes.Parked);
    }

    [Fact]
    public void What_waits_goes_with_its_file_and_otherwise_only_loses_the_entry()
    {
        var lanes = WithSong(out var film);
        Assert.False(lanes.RemoveMedia("/films/b.mkv"));
        Assert.Same(film, lanes.Parked);
        Assert.Equal([Film], film.Queue!.Items);

        Assert.True(lanes.RemoveMedia(Film));
        Assert.Null(lanes.Parked);
        Assert.False(lanes.RemoveMedia(Film));
        Assert.Equal(MediaLane.Music, lanes.Active);
    }

    /// <summary>The server refuses the album that waits under a film.</summary>
    [Theory]
    [InlineData(true)] // the queue is of a private session
    [InlineData(false)]
    public void What_waits_loses_only_what_is_refused_and_waits_at_the_next_entry(bool guest)
    {
        const string Other = "/music/own.flac", Last = "/music/last.flac";
        var queue = new Playlist(["a", Song, "b", Other, Last], Song, sort: false);
        var lanes = new MediaLanes();
        lanes.Open(MediaLane.Music, inQueue: false, front: null);
        lanes.Open(null, inQueue: false, new ParkedLane(MediaLane.Music, Song, queue)
        {
            Position = 40, Paused = true, Repeat = RepeatMode.All, Shuffle = true, Title = "Song", Withheld = true, Guest = guest,
        });
        ParkedLane before = lanes.Parked!;
        Assert.False(lanes.Withdraw(new HashSet<string> { "a" }, path => path, _ => false));
        Assert.Same(before, lanes.Parked);
        Assert.Equal([Song, "b", Other, Last], queue.Items);

        Assert.True(lanes.Withdraw(new HashSet<string> { Song, "b" }, path => path == Other ? "Low Tide.flac" : path, path => path == Last));
        ParkedLane waits = lanes.Parked!;
        Assert.Equal((Other, MediaLane.Music, "Low Tide"), (waits.Source, waits.Lane, waits.Title));
        Assert.Same(queue, waits.Queue);
        Assert.Equal([Other, Last], queue.Items);
        Assert.Null(waits.Position); // that was of the song
        Assert.Equal((true, RepeatMode.All, true, true, guest, guest),
            (waits.Paused, waits.Repeat, waits.Shuffle, waits.Withheld, waits.Guest, waits.Private));

        Assert.True(lanes.Withdraw(new HashSet<string> { Other }, path => path, path => path == Last));
        Assert.Equal((Last, true), (lanes.Parked!.Source, lanes.Parked.Private));
        Assert.True(lanes.Withdraw(new HashSet<string> { Last }, path => path, _ => false));
        Assert.Null(lanes.Parked);
        Assert.False(lanes.Withdraw(new HashSet<string> { Last }, path => path, _ => false));
    }

    [Fact]
    public void An_album_that_has_played_to_its_end_is_not_parked()
    {
        var lanes = WithSong(out var film);
        Assert.False(lanes.Open(chosen: null, inQueue: true, front: null)); // Previous, at the end
        Assert.Same(film, lanes.Return(front: null));
        Assert.Null(lanes.Parked);
        Assert.Null(lanes.Return(front: film));
        Assert.Equal(MediaLane.Video, lanes.Active);
    }

    [Fact]
    public void A_queue_comes_back_at_the_same_entry_and_in_the_same_order()
    {
        var lanes = new MediaLanes();
        var queue = Playlist.Restore([Film, "b", Film, "c"], 2, [3, 2, 0, 1], RepeatMode.All);
        lanes.Open(MediaLane.Music, inQueue: false, new ParkedLane(MediaLane.Video, Film, queue));

        var back = lanes.Return(Album())!;
        Assert.Equal((2, Film), (back.Queue!.CurrentIndex, back.Source));
        Assert.Equal([3, 2, 0, 1], back.Queue.ShuffledOrder);
    }

    [Fact]
    public void What_is_forgotten_or_seen_in_a_private_session_does_not_come_back_after_a_restart()
    {
        var lanes = WithSong(out var film);
        lanes.HistoryRemoved([Song]);
        Assert.False(film.Withheld);
        lanes.HistoryRemoved(["/FILMS/b.mkv"]);
        Assert.True(film.Withheld);

        lanes = WithSong(out film);
        lanes.Withhold(); // Clear, or the switch of the private session
        Assert.True(lanes.Return(null)!.Withheld);

        lanes = new MediaLanes();
        lanes.Withhold();
        lanes.HistoryRemoved([Film]);
        lanes.Open(MediaLane.Music, inQueue: false, new ParkedLane(MediaLane.Video, Film, queue: null));
        lanes.HistoryRemoved([Song]);
        Assert.True(lanes.Parked!.Withheld); // its folder was not listed yet, so it may hold it
    }

    [Theory]
    [InlineData("Interstellar.mp4", "Interstellar")]
    [InlineData("  The Last Beacon  ", "The Last Beacon")]
    [InlineData("notes.txt", "notes.txt")]
    public void The_way_back_names_the_film_and_not_its_file(string title, string shown) =>
        Assert.Equal(shown, ParkedLane.DisplayTitle(title));
}
