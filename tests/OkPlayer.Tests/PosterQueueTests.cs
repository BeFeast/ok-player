using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The pictures of History entries: which are made, in what order, and which never are.</summary>
public sealed class PosterQueueTests : IDisposable
{
    private const string Video = "https://www.youtube.com/watch?v=abcdefghijk";
    private const double Black = 5, Dim = 30, Bright = 100;

    private readonly string _folder = Directory.CreateTempSubdirectory("okp-posters-").FullName;
    private readonly HistoryService _history;
    private readonly Maker _maker = new();
    private readonly List<string> _downloads = [];
    private readonly Dictionary<string, byte> _online = []; // the name of a picture on YouTube, and its brightness
    private readonly List<(string Path, string? Poster)> _changes = [];
    private readonly HashSet<string> _away = [];
    private readonly Dictionary<string, ManualResetEventSlim> _hanging = [];
    private Func<CancellationToken, Task> _silence = cancel => Task.Delay(Timeout.Infinite, cancel);
    private PosterQueue? _made;

    public PosterQueueTests() => _history = new HistoryService(null, posters: _folder);

    private PosterQueue Queue => _made ??= NewQueue();

    private PosterQueue NewQueue()
    {
        var queue = new PosterQueue(_history, _folder, _maker, new Rules(), new YouTubePosters((address, _) =>
        {
            string name = address.Segments[^1];
            lock (_downloads) _downloads.Add(name);
            return _online.TryGetValue(name, out byte luma)
                ? Task.FromResult(new byte[] { 0xFF, 0xD8, 0xFF, luma }) : Task.FromException<byte[]>(new HttpRequestException());
        }))
        {
            IsHere = path =>
            {
                if (_hanging.TryGetValue(path, out var disk))
                    disk.Wait();
                return !_away.Contains(path);
            },
            Silence = cancel => _silence(cancel),
        };
        queue.Changed += (path, poster) => { lock (_changes) _changes.Add((path, poster)); };
        return queue;
    }

    public void Dispose()
    {
        _maker.Release();
        foreach (var disk in _hanging.Values)
            disk.Set();
        _made?.Dispose();
        Directory.Delete(_folder, recursive: true);
    }

    // ---- the parts that are not here ----

    /// <summary>Simple rules, so that a test says what is asked of the queue and not what the numbers are.</summary>
    private sealed class Rules : IPosterRules
    {
        public IReadOnlyList<double> Offsets(double? duration) => duration is { } d ? [d * 0.25, d * 0.5, d * 0.75] : [30];
        public PosterLight Judge(double luma) => luma >= 50 ? PosterLight.Lit : luma >= 20 ? PosterLight.Usable : PosterLight.Black;
        public IPlaybackPosterSampler Sampler() => new PlaybackSampler();
    }

    private sealed class PlaybackSampler : IPlaybackPosterSampler
    {
        private double _best = 19, _next;
        public bool Begin(double position, double duration)
        {
            if (position < _next || _best >= 50)
                return false;
            _next = position + 10;
            return true;
        }
        public bool IsBetter(double luma) => luma > _best;
        public void Keep(double luma) => _best = luma;
        public void Dispose() { }
    }

    /// <summary>A decoder whose pictures are one byte: the brightness.</summary>
    private sealed class Maker : IPosterMaker
    {
        private TaskCompletionSource? _hold;
        private int _open;

        public readonly List<(string Film, double? At, bool Loaded)> Frames = [];
        public readonly List<(string Song, bool Inside)> Covers = [];
        public Func<string, double?, PosterShot?> Film = (_, _) => new PosterShot(Bright, 0);
        public PosterCover Cover = PosterCover.Found;
        public Queue<double> Playing = new();
        public int Captures, MostOpen, Lumas;
        public bool HeedsStop = true;

        /// <summary>Every frame waits from now on.</summary>
        public void Hold() => _hold = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public void Release() => Interlocked.Exchange(ref _hold, null)?.TrySetResult();

        public List<string> Films { get { lock (Frames) return Frames.Select(frame => frame.Film).ToList(); } }

        public async Task<PosterShot?> FrameAsync(string film, double? seconds, string file, bool loaded, CancellationToken cancel)
        {
            int open = Interlocked.Increment(ref _open);
            lock (Frames)
            {
                Frames.Add((film, seconds, loaded));
                MostOpen = Math.Max(MostOpen, open);
            }
            try
            {
                if (_hold is { } hold)
                    await hold.Task.WaitAsync(HeedsStop ? cancel : default);
                if (Film(film, seconds) is not { } shot)
                    return null;
                File.WriteAllBytes(file, [(byte)shot.Luma]);
                return shot;
            }
            finally { Interlocked.Decrement(ref _open); }
        }

        public Task<PosterCover> CoverAsync(string song, string file, bool lookInside, CancellationToken cancel)
        {
            lock (Covers) Covers.Add((song, lookInside));
            if (Cover == PosterCover.Found)
                File.WriteAllBytes(file, [(byte)Black]);
            return Task.FromResult(Cover);
        }

        public async Task<bool> CaptureAsync(string file, CancellationToken cancel)
        {
            Captures++;
            if (_hold is { } hold)
                await hold.Task; // the engine finishes a picture it has begun
            if (Playing.Count == 0)
                return false;
            File.WriteAllBytes(file, [(byte)Playing.Dequeue()]);
            return true;
        }

        public Task<double?> LumaAsync(string picture)
        {
            double luma = File.ReadAllBytes(picture)[^1];
            Interlocked.Increment(ref Lumas);
            return Task.FromResult<double?>(luma);
        }
    }

    // ---- helpers ----

    private static string Film(int number) => $@"C:\films\{number}.mkv";

    private string[] Films(int count)
    {
        string[] films = Enumerable.Range(1, count).Select(Film).ToArray();
        foreach (string film in films)
            Add(film);
        return films;
    }

    private void Add(string path, double duration = 400) => _history.Record(path, 100, duration);

    private string PictureOf(string path, string extension = ".png") => Path.Combine(_folder, PosterFiles.NameFor(path) + extension);

    private string Put(string path, double luma, string extension = ".png")
    {
        File.WriteAllBytes(PictureOf(path, extension), [(byte)luma]);
        return PictureOf(path, extension);
    }

    /// <summary>Pictures anywhere in the folder, also those that were never finished.</summary>
    private string[] Pictures() => Directory.GetFiles(_folder, "*", SearchOption.AllDirectories);

    // A limit for a broken queue only: no test expects anything to happen, or not to happen, within a time.
    private static async Task Until(Func<bool> done)
    {
        using var limit = new CancellationTokenSource(TimeSpan.FromMinutes(1));
        while (!done())
            await Task.Delay(2, limit.Token);
    }

    private Task Idle() => Until(() => Queue.IsIdle);

    // ---- which entries, and when ----

    [Fact]
    public async Task Only_the_entries_a_page_asks_for_are_decoded_one_after_another_in_its_order()
    {
        var films = Films(1000);
        Queue.Want(PosterPage.History, [films[500], films[501], films[499]]);
        await Idle();

        Assert.Equal([films[500], films[501], films[499]], _maker.Films);
        Assert.Equal(1, _maker.MostOpen);
        Assert.Equal(3, Pictures().Length);
        Assert.Equal(PictureOf(films[499]), _history.Get(films[499])!.PosterPath);
    }

    [Fact]
    public async Task After_scrolling_the_entries_now_on_screen_come_first_and_those_left_behind_are_not_made()
    {
        var films = Films(100);
        _maker.Hold();
        Queue.Want(PosterPage.History, films[..20]);
        await Until(() => _maker.Films.Count == 1);
        Queue.Want(PosterPage.History, films[80..83]);
        _maker.Release();
        await Idle();

        Assert.Equal([films[0], .. films[80..83]], _maker.Films);
    }

    [Fact]
    public async Task The_page_that_asked_last_goes_first_and_an_entry_of_both_is_made_once_for_both()
    {
        var films = Films(5);
        _maker.Hold();
        Queue.Want(PosterPage.Home, films[..3]);
        await Until(() => _maker.Films.Count == 1);
        Queue.Want(PosterPage.History, [films[4], films[0], films[1]]);
        _maker.Release();
        await Idle();

        Assert.Equal([films[0], films[4], films[1], films[2]], _maker.Films);
        Assert.Equal(4, _changes.Count);
        Assert.Contains((films[0], PictureOf(films[0])), _changes);
    }

    [Fact]
    public async Task What_gave_no_picture_is_tried_again_only_when_a_page_is_opened_anew()
    {
        var films = Films(1);
        _maker.Film = (_, _) => null;
        Queue.Want(PosterPage.History, films);
        await Idle();
        Queue.Want(PosterPage.History, films); // scrolling
        await Idle();
        Assert.Single(_maker.Films);

        _maker.Film = (_, _) => new PosterShot(Bright, 0);
        Queue.Want(PosterPage.History, films, again: true);
        await Idle();
        Assert.Equal(PictureOf(films[0]), _history.Get(films[0])!.PosterPath);
    }

    // ---- while something plays ----

    [Fact]
    public async Task Opening_media_stops_the_decoder_and_closing_it_goes_on_with_the_same_entry()
    {
        var films = Films(2);
        _maker.Hold();
        Queue.Want(PosterPage.History, films);
        await Until(() => _maker.Films.Count == 1);

        Queue.Playing(active: true, loaded: null); // it is still being opened
        await Idle(); // the frame was never released: it was let go
        Queue.Playing(active: true, loaded: @"C:\music\song.flac");
        Queue.Want(PosterPage.History, films, again: true);
        await Idle();
        Assert.Single(_maker.Films);
        Assert.Empty(Pictures());

        _maker.Release();
        Queue.Playing(active: false, loaded: null);
        await Idle();
        Assert.Equal([films[0], films[0], films[1]], _maker.Films);
    }

    [Fact]
    public async Task The_film_that_plays_gets_its_picture_from_the_engine_that_has_it_open()
    {
        var films = Films(3);
        _away.Add(films[1]); // which is not even asked
        Queue.Playing(active: true, loaded: films[1].ToUpperInvariant());
        Queue.Want(PosterPage.History, films);
        await Idle();

        Assert.Equal([(films[1], 100, true)], _maker.Frames);
    }

    [Fact]
    public async Task Pictures_that_are_only_downloaded_come_while_a_film_plays()
    {
        var films = Films(1);
        Add(Video);
        _online["hq720.jpg"] = (byte)Bright;
        Queue.Playing(active: true, loaded: @"C:\other.mkv");
        Queue.Want(PosterPage.History, [films[0], Video]);
        await Idle();

        Assert.Empty(_maker.Films);
        Assert.Equal(PictureOf(Video, ".jpg"), _history.Get(Video)!.PosterPath);
    }

    // ---- disks ----

    [Fact]
    public async Task A_silent_disk_holds_up_only_its_own_entries_and_they_come_when_it_answers()
    {
        string[] server = [@"\\server\films\1.mkv", @"\\SERVER\more\2.mkv"], local = Films(2);
        foreach (string film in server)
            Add(film);
        using var disk = new ManualResetEventSlim();
        _hanging[server[0]] = disk;
        int waits = 0; // only the first wait, for that disk, takes too long
        _silence = cancel => Interlocked.Increment(ref waits) == 1 ? Task.CompletedTask : Task.Delay(Timeout.Infinite, cancel);

        Queue.Want(PosterPage.History, [server[0], server[1], .. local]);
        await Until(() => _changes.Count == 2);
        Assert.Equal(local, _maker.Films);

        disk.Set();
        await Idle();
        Assert.Equal([.. local, .. server], _maker.Films);
    }

    [Fact]
    public async Task A_decoder_stuck_on_a_disk_is_left_behind_and_closing_does_not_wait_for_it()
    {
        Add(@"D:\1.mkv");
        Add(Film(1));
        _maker.HeedsStop = false;
        _maker.Hold();
        _silence = _ => Task.CompletedTask;
        Queue.Want(PosterPage.History, [@"D:\1.mkv", Film(1)]);
        await Until(() => _maker.Films.Count == 2);

        Queue.Dispose(); // neither has answered
        Assert.Empty(_changes);
    }

    [Fact]
    public async Task A_file_that_is_away_or_only_in_the_cloud_is_never_opened()
    {
        var films = Films(2);
        const string song = @"C:\music\song.flac";
        Add(song);
        _away.UnionWith([films[0], song]);
        _maker.Cover = PosterCover.None;
        Queue.Want(PosterPage.History, [films[0], song, films[1]]);
        await Idle();

        Assert.Equal([films[1]], _maker.Films);
        Assert.Equal([(song, false)], _maker.Covers); // only an image beside it
        Assert.Null(_history.Get(films[0])!.PosterPath); // and it is asked for again when it is back
        Assert.Null(_history.Get(song)!.PosterPath);
    }

    // ---- never a black one ----

    [Fact]
    public async Task The_brightest_of_the_frames_is_kept_and_a_lit_one_ends_the_search()
    {
        var films = Films(2);
        _maker.Film = (film, at) => new PosterShot(film == films[0]
            ? at switch { 100 => Black, 200 => Dim, _ => Dim - 5 }
            : at switch { 100 => Black, 200 => Bright, _ => Bright + 50 }, 0);
        Queue.Want(PosterPage.History, films);
        await Idle();

        Assert.Equal([100, 200, 300, 100, 200], _maker.Frames.Select(frame => frame.At!.Value));
        Assert.Equal(Dim, File.ReadAllBytes(PictureOf(films[0]))[0]);
        Assert.Equal(Bright, File.ReadAllBytes(PictureOf(films[1]))[0]);
        Assert.Equal(2, Pictures().Length);
    }

    [Fact]
    public async Task A_film_that_is_black_throughout_keeps_its_placeholder_for_good()
    {
        var films = Films(1);
        _maker.Film = (_, _) => new PosterShot(Black, 0);
        Queue.Want(PosterPage.History, films);
        await Idle();
        Queue.Want(PosterPage.Home, films, again: true);
        await Idle();

        Assert.Equal(3, _maker.Films.Count);
        Assert.Equal(PosterFiles.None, _history.Get(films[0])!.PosterPath);
        Assert.Empty(Pictures());
    }

    [Fact]
    public async Task A_film_whose_disk_goes_away_among_black_frames_is_not_given_up()
    {
        var films = Films(1);
        _maker.Film = (_, at) => at == 100 ? new PosterShot(Black, 0) : null;
        Queue.Want(PosterPage.History, films);
        await Idle();
        Assert.Null(_history.Get(films[0])!.PosterPath);
        Assert.Empty(Pictures());
    }

    [Fact]
    public async Task A_black_picture_of_an_older_version_is_made_again_and_a_good_one_is_not()
    {
        var films = Films(2);
        _history.SetPoster(films[0], Put(films[0], Black));
        Put(films[1], Dim); // not named by its entry yet
        Queue.Want(PosterPage.History, films);
        await Idle();

        Assert.Equal([films[0]], _maker.Films);
        Assert.Equal(Bright, File.ReadAllBytes(PictureOf(films[0]))[0]);
        Assert.Equal(PictureOf(films[1]), _history.Get(films[1])!.PosterPath);
    }

    [Fact]
    public async Task A_film_of_unknown_length_is_measured_first_and_one_without_a_length_keeps_its_first_frame()
    {
        Add(Film(1), duration: 0);
        Add(Film(2), duration: 0);
        _maker.Film = (film, _) => new PosterShot(Bright, film == Film(1) ? 40 : 0);
        Queue.Want(PosterPage.History, [Film(1), Film(2)]);
        await Idle();

        Assert.Equal([(Film(1), null, false), (Film(1), 10, false), (Film(2), null, false)], _maker.Frames);
        Assert.Equal(2, Pictures().Length);
    }

    [Fact]
    public async Task A_song_without_a_cover_is_read_once_but_an_image_put_beside_it_is_found()
    {
        const string song = @"C:\music\song.flac";
        Add(song);
        _maker.Cover = PosterCover.None;
        Queue.Want(PosterPage.History, [song]);
        await Idle();
        Assert.Equal(PosterFiles.None, _history.Get(song)!.PosterPath);

        _maker.Cover = PosterCover.Found; // and it may be black
        Queue.Want(PosterPage.History, [song], again: true);
        await Idle();
        Queue.Want(PosterPage.History, [song], again: true);
        await Idle();
        Assert.Equal([(song, true), (song, false)], _maker.Covers);
        Assert.Equal(PictureOf(song), _history.Get(song)!.PosterPath);
    }

    // ---- online videos ----

    [Fact]
    public async Task A_black_picture_from_YouTube_is_passed_over_for_the_next_one()
    {
        Add(Video);
        _history.SetPoster(Video, Put(Video, Black, ".jpg"));
        _online["hq720.jpg"] = (byte)Black;
        _online["mqdefault.jpg"] = (byte)Dim;
        Queue.Want(PosterPage.History, [Video]);
        await Idle();

        Assert.Equal(Dim, File.ReadAllBytes(PictureOf(Video, ".jpg"))[^1]);
        Assert.Single(Pictures());
    }

    [Fact]
    public async Task Without_a_usable_picture_the_frames_of_the_playback_are_looked_at_until_one_is_lit()
    {
        Add(Video);
        _history.SetPoster(Video, Put(Video, Black, ".jpg"));
        _online["hq720.jpg"] = _online["mqdefault.jpg"] = (byte)Black;
        _maker.Playing = new([Black, Dim, Dim - 5, Bright, 200]);
        Queue.Playing(active: true, loaded: Video);

        for (double at = 0; at < 100; at += 5)
        {
            Queue.Observe(Video, at, 600);
            await Idle();
        }

        Assert.Equal(4, _maker.Captures);
        Assert.Equal(PictureOf(Video, ".jpg"), _history.Get(Video)!.PosterPath);
        Assert.Equal(Bright, File.ReadAllBytes(PictureOf(Video, ".jpg"))[^1]);
        Assert.Equal((Video, null), _changes[0]); // the black one was taken away at once
        Assert.Equal(3, _changes.Count);
        Assert.Equal(2, _downloads.Count); // and YouTube was not asked again
    }

    [Fact]
    public async Task A_video_with_a_good_picture_or_without_an_entry_is_not_captured()
    {
        _maker.Playing = new([Bright, Bright]);
        Queue.Playing(active: true, loaded: Video);
        Queue.Observe(Video, 0, 600);
        await Idle();
        Assert.Empty(_downloads);

        Add(Video);
        _online["hq720.jpg"] = (byte)Bright;
        for (double at = 0; at < 50; at += 5)
        {
            Queue.Observe(Video, at, 600);
            await Idle();
        }
        Assert.Equal(0, _maker.Captures);
        Assert.Single(_downloads);
    }

    // ---- what must leave no picture ----

    [Theory]
    [InlineData("remove")]
    [InlineData("clear")]
    [InlineData("retention")]
    public async Task An_entry_that_goes_while_its_frame_is_decoded_leaves_no_picture(string how)
    {
        var films = Films(1);
        _maker.HeedsStop = false; // the frame comes all the same
        _maker.Hold();
        Queue.Want(PosterPage.History, films);
        await Until(() => _maker.Films.Count == 1);
        switch (how)
        {
            case "remove": _history.Remove(films[0]); break;
            case "clear": _history.Clear(); break;
            default:
                _history.Get(films[0])!.LastOpenedUtc = DateTime.UtcNow.AddDays(-40).ToString("o");
                _history.PruneOlderThan(30);
                break;
        }
        _maker.Release();
        await Idle();

        Assert.Null(_history.Get(films[0]));
        Assert.Empty(Pictures());
        Assert.Empty(_changes);
    }

    [Fact]
    public void History_takes_no_picture_for_an_entry_that_is_gone_or_in_a_private_session()
    {
        string film = Films(1)[0], made = Path.Combine(_folder, "made.png");
        File.WriteAllText(made, "x");
        _history.Private = true;
        Assert.False(_history.AddPoster(film, made, PictureOf(film)));
        _history.Private = false;
        Assert.False(_history.AddPoster(Film(2), made, PictureOf(Film(2))));
        Assert.Null(_history.Get(Film(2)));
        Assert.Equal([made], Pictures());
        Assert.True(_history.AddPoster(film, made, PictureOf(film)));
        Assert.Equal([PictureOf(film)], Pictures());
    }

    [Fact]
    public async Task Removing_an_entry_stops_its_decoder_at_once()
    {
        var films = Films(1);
        _maker.Hold();
        Queue.Want(PosterPage.History, films);
        await Until(() => _maker.Films.Count == 1);
        _history.Remove(films[0]);
        await Idle(); // without the frame ever being released
    }

    [Fact]
    public async Task A_private_session_makes_none_and_drops_the_one_under_way()
    {
        var films = Films(2);
        Add(Video);
        _online["hq720.jpg"] = (byte)Bright;
        _maker.HeedsStop = false;
        _maker.Hold();
        Queue.Want(PosterPage.History, [films[0], Video, films[1]]);
        await Until(() => _maker.Films.Count == 1);
        _history.Private = true; // the queue has not even been told
        _maker.Release();
        await Idle();
        Queue.PrivateChanged();
        Queue.Playing(active: true, loaded: Video);
        Queue.Observe(Video, 0, 600);
        Queue.Want(PosterPage.Home, films, again: true);
        await Idle();
        Assert.Empty(Pictures());
        Assert.Empty(_downloads);
        Assert.Empty(_changes);

        Queue.Playing(active: false, loaded: null);
        _history.Private = false;
        Queue.PrivateChanged();
        await Idle();
        Assert.All([.. films, Video], path => Assert.True(File.Exists(_history.Get(path)!.PosterPath)));
    }

    /// <summary>The video is in History from before the session and has no picture there.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // the engine is at a frame meanwhile, and done before the queue is told of the session
    public async Task A_video_that_plays_on_after_a_private_session_gets_no_frame_of_it(bool underWay)
    {
        Add(Video);
        _maker.Playing = new([Bright, Bright]);
        _history.Opened(Video, byViewer: true);
        Queue.Playing(active: true, loaded: Video);
        if (underWay)
        {
            Queue.Observe(Video, 0, 600); // YouTube has no picture
            await Idle();
            _maker.Hold();
            Queue.Observe(Video, 0, 600);
            await Until(() => _maker.Captures == 1);
        }
        foreach (bool on in new[] { true, false })
        {
            _history.Private = on;
            if (!underWay)
                Queue.PrivateChanged();
        }
        _maker.Release();
        for (double at = 0; at < 50; at += 5)
        {
            Queue.Observe(Video, at, 600);
            await Idle();
        }
        if (underWay) // it is looked at, and then kept or thrown away
            await Until(() => Volatile.Read(ref _maker.Lumas) == 1 && Directory.GetFiles(Path.Combine(_folder, "new")).Length == 0);
        Assert.Equal(underWay ? 1 : 0, _maker.Captures);
        Assert.Empty(Pictures());
        Assert.DoesNotContain(_changes, change => change.Poster is not null);

        _history.Opened(Video, byViewer: true); // chosen again
        Queue.Playing(active: true, loaded: null);
        Queue.Playing(active: true, loaded: Video);
        for (double at = 0; at < 50; at += 5)
        {
            Queue.Observe(Video, at, 600);
            await Idle();
        }
        Assert.Equal(PictureOf(Video, ".jpg"), _history.Get(Video)!.PosterPath);
    }

    [Fact]
    public async Task A_picture_left_unfinished_by_an_earlier_run_is_cleared_away()
    {
        Directory.CreateDirectory(Path.Combine(_folder, "new"));
        File.WriteAllText(Path.Combine(_folder, "new", "left.png"), "x");
        var films = Films(1);
        Queue.Want(PosterPage.Home, films);
        await Idle();
        Assert.Equal([PictureOf(films[0])], Pictures());
    }
}

public class PosterWindowTests
{
    [Fact]
    public void Entries_on_screen_come_first_then_the_nearest_up_to_half_a_screen_away()
    {
        // Lines of 10 from -50 on; the screen shows 0 to 40.
        var picked = PosterWindow.Pick([new PosterBlock(1000, 1, -50, 10000)], 40);
        Assert.Equal([5, 6, 7, 8, 4, 9, 3, 10], picked);
    }

    [Fact]
    public void Groups_and_columns_are_counted_through()
    {
        // Two groups of cards, three to a line; the second begins below the first.
        var picked = PosterWindow.Pick([new PosterBlock(4, 3, -100, 200), new PosterBlock(5, 3, 130, 200)], 200);
        Assert.Equal([3, 4, 5, 6, 0, 1, 2, 7, 8], picked);
    }

    [Theory]
    [InlineData(0)]
    [InlineData(double.NaN)]
    public void A_page_that_is_not_laid_out_yet_asks_for_nothing(double height) =>
        Assert.Empty(PosterWindow.Pick([new PosterBlock(10, 1, 0, 100)], height));

    [Theory]
    [InlineData(169, 1)]
    [InlineData(345, 1)]
    [InlineData(346, 2)]
    [InlineData(900, 5)]
    [InlineData(0, 1)]
    public void Columns_are_those_of_the_grid(double width, int columns) => Assert.Equal(columns, PosterWindow.Columns(width, 170, 6));
}
