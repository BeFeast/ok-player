using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

/// <summary>The files with the pictures that were taken out of songs (#1689).</summary>
public sealed class CoverFilesTests : IDisposable
{
    // One grey pixel.
    private static readonly byte[] Png = Convert.FromBase64String(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNoAAAAggCBd81ytgAAAABJRU5ErkJggg==");
    private static readonly TimeSpan Limit = TimeSpan.FromSeconds(20);

    private readonly string _folder = Directory.CreateTempSubdirectory("okplayer-covers-").FullName;
    private readonly string _song;
    private int _taken;

    public CoverFilesTests()
    {
        _song = Path.Combine(_folder, "song.mp3");
        File.WriteAllText(_song, "a song");
    }

    private string Covers => Path.Combine(_folder, "covers");

    public void Dispose() => Directory.Delete(_folder, recursive: true);

    private CoverFiles Files(Func<string, CoverTaken>? write = null) => new(Covers, (song, file) =>
    {
        Assert.Equal(_song, song);
        Interlocked.Increment(ref _taken);
        if (write is not null)
            return write(file);
        File.WriteAllBytes(file, Png);
        return CoverTaken.Written;
    });

    private async Task<string> CachedAsync()
    {
        string? file = (await Files().GetAsync(_song)).Path;
        Assert.NotNull(file);
        _taken = 0;
        return file;
    }

    [Fact]
    public async Task A_picture_is_taken_out_once_and_found_after_that()
    {
        string file = await CachedAsync();

        Assert.Equal((file, false), await Files().GetAsync(_song));

        Assert.Equal(0, _taken);
        Assert.Equal(Png, File.ReadAllBytes(file));
    }

    /// <summary>The window and the media panel of Windows ask for the same cover as a song opens.</summary>
    [Fact]
    public async Task Two_who_ask_at_once_share_one_picture_and_neither_gets_it_half_written()
    {
        using var half = new ManualResetEventSlim();
        using var goOn = new ManualResetEventSlim();
        CoverFiles files = Files(file =>
        {
            using var stream = new FileStream(file, FileMode.Create, FileAccess.Write, FileShare.ReadWrite);
            stream.Write(Png, 0, Png.Length / 2);
            stream.Flush();
            half.Set();
            Assert.True(goOn.Wait(Limit));
            stream.Write(Png, Png.Length / 2, Png.Length - Png.Length / 2);
            return CoverTaken.Written;
        });
        Task<(string? Path, bool)> first = files.GetAsync(_song);
        Assert.True(half.Wait(Limit));

        Task<(string? Path, bool)> second = files.GetAsync(_song);
        Task early = await Task.WhenAny(second, Task.Delay(300));
        bool answered = early == second;
        goOn.Set();

        Assert.False(answered, "The second has got a picture that was not whole.");
        Assert.Equal(await first.WaitAsync(Limit), await second.WaitAsync(Limit));
        Assert.Equal(1, _taken);
        Assert.Equal(Png, File.ReadAllBytes((await first).Path!));
    }

    [Fact]
    public async Task A_picture_has_its_name_only_when_it_is_whole()
    {
        string file = await CachedAsync();
        File.Delete(file);
        bool early = false;

        await Files(part =>
        {
            File.WriteAllBytes(part, Png[..^12]);
            early = File.Exists(file);
            File.WriteAllBytes(part, Png);
            return CoverTaken.Written;
        }).GetAsync(_song);

        Assert.False(early);
        Assert.Equal([file], Directory.GetFiles(Covers));
    }

    /// <summary>What a player that was ended while it wrote has left: it stayed for good.</summary>
    [Theory]
    [InlineData(0)]
    [InlineData(10)]
    [InlineData(40)]
    [InlineData(-1)]
    public async Task A_picture_that_was_cut_off_is_taken_out_again(int length)
    {
        string file = await CachedAsync();
        File.WriteAllBytes(file, length < 0 ? Png[..^1] : Png[..length]);

        Assert.Equal((file, false), await Files().GetAsync(_song));

        Assert.Equal(1, _taken);
        Assert.Equal(Png, File.ReadAllBytes(file));
    }

    [Fact]
    public async Task What_could_not_be_written_whole_is_not_given_and_the_next_try_works()
    {
        var bad = Files(file => { File.WriteAllBytes(file, Png[..20]); return CoverTaken.Written; });

        Assert.Equal((null, false), await bad.GetAsync(_song));
        Assert.NotNull((await Files().GetAsync(_song)).Path);
        Assert.Single(Directory.GetFiles(Covers));
    }

    [Fact]
    public async Task Only_a_song_without_a_picture_certainly_has_none()
    {
        Assert.Equal((null, true), await Files(_ => CoverTaken.None).GetAsync(_song));
        Assert.Equal((null, false), await Files(_ => CoverTaken.Failed).GetAsync(_song));
        Assert.Equal((null, false), await Files(_ => throw new IOException()).GetAsync(_song));
        Assert.Equal((null, false), await Files().GetAsync(Path.Combine(_folder, "gone.mp3")));
    }

    [Fact]
    public async Task Renewed_it_is_taken_out_also_when_the_file_looks_whole()
    {
        string file = await CachedAsync();
        byte[] broken = [.. Png];
        broken[45] ^= 0xFF;
        File.WriteAllBytes(file, broken);

        Assert.Equal((file, false), await Files().RenewAsync(_song));

        Assert.Equal(Png, File.ReadAllBytes(file));
    }
}
