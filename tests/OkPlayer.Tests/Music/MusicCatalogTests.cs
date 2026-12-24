using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

public sealed class MusicCatalogTests : MusicFiles
{
    private static readonly TimeSpan Patience = TimeSpan.FromSeconds(20);

    private MusicCatalog Open(MusicScanner? scanner = null, bool isPrivate = false) =>
        new(new MusicFolderStore(At("appdata/music-folders.json"), () => isPrivate), scanner ?? new MusicScanner());

    [Fact]
    public async Task The_scan_leaves_the_caller_alone_and_the_library_stays_until_it_is_done()
    {
        Write("a/1.mp3");
        using var go = new ManualResetEventSlim(true);
        var music = Open(new MusicScanner
        {
            List = folder =>
            {
                go.Wait(Patience);
                return new DirectoryInfo(folder).EnumerateFileSystemInfos();
            },
        });
        music.Folders.Add(At("a"));
        await music.ScanAsync().WaitAsync(Patience);
        Assert.Single(music.Library.Songs);

        Write("a/2.mp3");
        go.Reset();
        int changes = 0;
        music.Changed += () => Interlocked.Increment(ref changes);
        Task scan = music.ScanAsync(); // returns although the disk does not answer
        Assert.False(scan.IsCompleted);
        Assert.True(music.Scanning);
        Assert.Single(music.Library.Songs);
        Assert.Equal(1, changes);
        go.Set();
        await scan.WaitAsync(Patience);
        Assert.False(music.Scanning);
        Assert.Equal(2, music.Library.Songs.Count);
        Assert.Equal(2, music.Found);
        Assert.Equal(2, changes);
    }

    [Fact]
    public async Task The_same_songs_are_the_same_library()
    {
        Write("a/1.flac", Flac("TITLE=One"));
        var music = Open();
        music.Folders.Add(At("a"));
        await music.ScanAsync().WaitAsync(Patience);
        MusicLibrary before = music.Library;
        await music.ScanAsync().WaitAsync(Patience);
        Assert.Same(before, music.Library);
        Write("a/1.flac", Flac("TITLE=Another"));
        await music.ScanAsync().WaitAsync(Patience);
        Assert.Equal("Another", Assert.Single(music.Library.Songs).Title);
    }

    [Fact]
    public async Task A_newer_scan_wins_over_a_slow_one()
    {
        Write("a/1.mp3");
        Write("b/2.mp3");
        using var first = new ManualResetEventSlim();
        using var second = new ManualResetEventSlim();
        int calls = 0;
        var music = Open(new MusicScanner
        {
            List = folder =>
            {
                (Interlocked.Increment(ref calls) == 1 ? first : second).Wait(Patience);
                return new DirectoryInfo(folder).EnumerateFileSystemInfos();
            },
        });
        music.Folders.Add(At("a"));
        Task slow = music.ScanAsync();
        Assert.True(SpinWait.SpinUntil(() => Volatile.Read(ref calls) == 1, Patience));
        music.Folders.Add(At("b"));
        Task newer = music.ScanAsync();
        first.Set();
        await slow.WaitAsync(Patience); // ends without a word
        Assert.True(music.Scanning);
        Assert.Empty(music.Library.Songs);
        second.Set();
        await newer.WaitAsync(Patience);
        Assert.Equal(2, music.Library.Songs.Count);
        Assert.False(music.Scanning);
    }

    [Fact]
    public void Adding_and_removing_folders_changes_the_library()
    {
        Write("a/1.mp3");
        var music = Open();
        Assert.Equal(MusicFolderEdit.Done, music.Add(At("a")));
        Assert.True(SpinWait.SpinUntil(() => !music.Scanning, Patience));
        Assert.Single(music.Library.Songs);
        Assert.Equal(MusicFolderEdit.Unchanged, music.Add(At("a")));
        Assert.False(music.Scanning);
        Assert.Equal(MusicFolderEdit.Done, music.Remove(At("a")));
        Assert.True(SpinWait.SpinUntil(() => !music.Scanning, Patience));
        Assert.Empty(music.Library.Songs);
    }

    [Fact]
    public async Task A_folder_that_is_away_keeps_the_library_and_the_list()
    {
        Write("a/1.mp3");
        var music = Open();
        music.Folders.Add(At("a"));
        await music.ScanAsync().WaitAsync(Patience);
        Directory.Move(At("a"), At("away"));
        await music.ScanAsync().WaitAsync(Patience);
        Assert.Single(music.Library.Songs);
        Assert.Equal([At("a")], music.Unread);
        Assert.Equal([At("a")], music.Folders.Folders);
        Directory.Move(At("away"), At("a"));
        await music.ScanAsync().WaitAsync(Patience);
        Assert.Empty(music.Unread);
    }

    [Fact]
    public async Task A_private_session_browses_and_writes_nothing()
    {
        Write("a/1.mp3");
        Open().Folders.Add(At("a"));
        string[] before = Directory.GetFiles(Root, "*", SearchOption.AllDirectories);
        var music = Open(isPrivate: true);
        await music.ScanAsync().WaitAsync(Patience);
        Assert.Single(music.Library.Songs);
        Assert.Equal(MusicFolderEdit.Private, music.Remove(At("a")));
        Assert.False(music.Scanning);
        Assert.Equal(before, Directory.GetFiles(Root, "*", SearchOption.AllDirectories));
    }

    [Fact]
    public async Task Stopping_keeps_the_library()
    {
        Write("a/1.mp3");
        using var go = new ManualResetEventSlim();
        var music = Open(new MusicScanner { List = folder => { go.Wait(Patience); return new DirectoryInfo(folder).EnumerateFileSystemInfos(); } });
        music.Folders.Add(At("a"));
        async Task StopAScanAsync()
        {
            go.Reset();
            Task scan = music.ScanAsync();
            music.Stop();
            Assert.False(music.Scanning);
            go.Set();
            await scan.WaitAsync(Patience);
        }

        await StopAScanAsync();
        Assert.Empty(music.Library.Songs);
        await music.ScanAsync().WaitAsync(Patience);
        Write("a/2.mp3");
        await StopAScanAsync();
        Assert.EndsWith("1.mp3", Assert.Single(music.Library.Songs).Path); // as it was, without what the stopped scan found
    }
}
