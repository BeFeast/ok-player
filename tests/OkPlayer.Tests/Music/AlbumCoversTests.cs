using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

public sealed class AlbumCoversTests : MusicFiles
{
    private static readonly TimeSpan Patience = TimeSpan.FromSeconds(20);

    private readonly List<string> _beside = [], _inside = []; // folders of the songs that were asked
    private bool _private;

    private static string FolderOf(string song) => Path.GetFileName(Path.GetDirectoryName(song))!;

    /// <summary>Covers without a wait. By default no album has a picture.</summary>
    private AlbumCovers<string> Covers(Func<string, Task<string?>>? beside = null, Func<string, Task<string?>>? inside = null,
                                       Func<Task>? settle = null) =>
        new(song => { lock (_beside) _beside.Add(FolderOf(song)); return beside?.Invoke(song) ?? Task.FromResult<string?>(null); },
            song => { lock (_inside) _inside.Add(FolderOf(song)); return inside?.Invoke(song) ?? Task.FromResult<string?>(null); },
            path => $"loaded {path}", () => _private)
        { Settle = settle ?? (() => Task.CompletedTask) };

    private MusicGroup Album(string name)
    {
        string path = At($"music/{name}/1.flac");
        if (!File.Exists(path))
            Write($"music/{name}/1.flac", Flac($"ALBUM={name}"));
        return Library(At("music")).Groups(MusicView.Albums).Single(album => album.Title == name);
    }

    private static Task<string?> Open(AlbumCovers<string> covers, MusicGroup album, Func<bool>? stillOpen = null) =>
        covers.OpenAsync(album, stillOpen ?? (() => true)).WaitAsync(Patience);

    [Fact]
    public async Task A_song_that_is_only_in_the_cloud_is_not_opened_for_its_cover()
    {
        MusicGroup here = Album("a");
        MusicGroup cloud = here with { Songs = [here.Songs[0] with { OnThisComputer = false }] };
        var covers = Covers(inside: _ => Task.FromResult<string?>("in.png"));
        Assert.Null(await Open(covers, cloud));
        Assert.Equal(["a"], _beside); // a picture beside it may still be there
        Assert.Empty(_inside);
        Assert.Equal("loaded in.png", await Open(covers, here)); // downloaded since, as the next scan found
    }

    [WindowsFact]
    public async Task A_song_that_left_this_computer_after_the_scan_is_not_opened_for_its_cover()
    {
        MusicGroup album = Album("a");
        File.SetAttributes(album.Songs[0].Path, FileAttributes.Offline);
        var covers = Covers(inside: _ => Task.FromResult<string?>("in.png"));
        Assert.Null(await Open(covers, album));
        Assert.Empty(_inside);
        File.SetAttributes(album.Songs[0].Path, FileAttributes.Normal);
        Assert.Equal("loaded in.png", await Open(covers, album));
    }

    [Fact]
    public async Task Songs_are_opened_one_at_a_time_and_albums_passed_meanwhile_not_at_all()
    {
        MusicGroup a = Album("a"), b = Album("b"), c = Album("c");
        string open = "a";
        var first = new TaskCompletionSource<string?>(TaskCreationOptions.RunContinuationsAsynchronously);
        using var started = new SemaphoreSlim(0);
        var covers = Covers(inside: song =>
        {
            started.Release();
            return FolderOf(song) == "a" ? first.Task : Task.FromResult<string?>("c.png");
        });
        Task<string?> openA = Open(covers, a, () => open == "a");
        Assert.True(await started.WaitAsync(Patience));
        open = "b";
        Task<string?> openB = Open(covers, b, () => open == "b");
        open = "c";
        Task<string?> openC = Open(covers, c, () => open == "c");
        Assert.False(await started.WaitAsync(300)); // the first one is not done
        Assert.Equal(["a"], _inside);
        first.SetResult("a.png");
        Assert.Equal("loaded a.png", await openA);
        Assert.Null(await openB);
        Assert.Equal("loaded c.png", await openC);
        Assert.Equal(["a", "c"], _inside);
    }

    [Fact]
    public async Task A_song_is_opened_only_when_its_album_is_still_open_after_the_wait()
    {
        MusicGroup album = Album("a");
        var wait = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        bool open = true;
        var covers = Covers(settle: () => wait.Task);
        Task<string?> cover = Open(covers, album, () => open);
        Assert.False(cover.IsCompleted);
        open = false;
        wait.SetResult();
        Assert.Null(await cover);
        Assert.Empty(_inside);
        open = true; // passing it is not an answer
        await Open(covers, album, () => open);
        Assert.Equal(["a"], _inside);
    }

    [Fact]
    public async Task The_wait_is_long_enough_for_a_held_key()
    {
        MusicGroup album = Album("a");
        var covers = new AlbumCovers<string>(_ => Task.FromResult<string?>(null), _ => Task.FromResult<string?>("in.png"), path => path, () => false);
        var clock = System.Diagnostics.Stopwatch.StartNew();
        Assert.Equal("in.png", await Open(covers, album));
        Assert.True(clock.ElapsedMilliseconds >= 150, $"{clock.ElapsedMilliseconds} ms");
    }

    [Fact]
    public async Task No_picture_is_remembered()
    {
        MusicGroup album = Album("a");
        var covers = Covers();
        Assert.Null(await Open(covers, album));
        Assert.Null(await Open(covers, Album("a"))); // the same album of another list
        Assert.Null(await covers.BesideAsync(album));
        Assert.Equal(["a"], _beside);
        Assert.Equal(["a"], _inside);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_picture_is_loaded_once_and_known_from_then_on(bool isBeside)
    {
        MusicGroup album = Album("a");
        Func<string, Task<string?>> picture = _ => Task.FromResult<string?>("it.png");
        var covers = Covers(isBeside ? picture : null, isBeside ? null : picture);
        Assert.Null(covers.Known(album));
        string? cover = await Open(covers, album);
        Assert.Equal("loaded it.png", cover);
        Assert.Same(cover, covers.Known(Album("a")));
        Assert.Same(cover, await Open(covers, album));
        Assert.Equal(["a"], _beside);
        Assert.Equal(isBeside ? [] : ["a"], _inside);
    }

    [Fact]
    public async Task A_changed_file_is_looked_up_again()
    {
        string? picture = null;
        var covers = Covers(inside: _ => Task.FromResult(picture));
        Assert.Null(await Open(covers, Album("a")));
        picture = "new.png";
        Assert.Null(await Open(covers, Album("a")));
        Write("music/a/1.flac", Flac("ALBUM=a", "TITLE=With a picture now"));
        MusicGroup changed = Album("a");
        Assert.Equal("loaded new.png", await Open(covers, changed));
        // The same size at another time is another file too.
        File.SetLastWriteTimeUtc(changed.Songs[0].Path, new DateTime(2001, 2, 3, 4, 5, 6, DateTimeKind.Utc));
        Assert.Null(covers.Known(Album("a")));
    }

    [Fact]
    public async Task A_private_session_takes_no_picture_out_of_a_song()
    {
        MusicGroup album = Album("a");
        var covers = Covers(inside: _ => Task.FromResult<string?>("in.png"));
        _private = true;
        Assert.Null(await Open(covers, album));
        Assert.Empty(_inside);
        _private = false; // that was no answer
        Assert.Equal("loaded in.png", await Open(covers, album));
    }

    [Fact]
    public async Task A_private_session_that_begins_during_the_wait_counts()
    {
        var covers = Covers(settle: () => { _private = true; return Task.CompletedTask; });
        Assert.Null(await Open(covers, Album("a")));
        Assert.Empty(_inside);
    }

    [Fact]
    public async Task Nothing_starts_after_the_window_closed()
    {
        MusicGroup album = Album("a");
        AlbumCovers<string>? covers = null;
        covers = Covers(settle: () => { covers!.Close(); return Task.CompletedTask; });
        await Open(covers, album);
        Assert.Empty(_inside);
        await covers.BesideAsync(Album("b"));
        Assert.Equal(["a"], _beside);
    }
}
