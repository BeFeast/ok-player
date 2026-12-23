using System.Diagnostics;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>How a scan treats links, on a file system in memory: the same on every platform.</summary>
public class LinkedFolderScanTests : IDisposable
{
    private readonly FakeFolderFiles _files = new();

    public void Dispose() => _files.Dispose();

    private string[] Scan(string root) => Real(_files.Scan().Run([_files[root]]));
    private string[] Real(FolderScanResult result) => result.Media.Select(item => Name(item.Path)).ToArray();
    private string[] Shown(FolderScanResult result) => result.Media.Select(item => Name(item.ShownPath)).ToArray();
    private string Name(string path) => path[(_files["x"].Length - 1)..].Replace('\\', '/');

    [Fact]
    public void ALinkedFolder_IsListedWhereTheLinkIs_ButPlaysFromItsRealPlace()
    {
        _files.Folder("films", "a.mkv", "z.mkv").Link("films/server", "nas/films").Folder("nas/films/2024", "new.mkv");

        var result = _files.Scan().Run([_files["films"]]);

        Assert.Equal(new[] { "films/a.mkv", "films/server/2024/new.mkv", "films/z.mkv" }, Shown(result));
        Assert.Equal(new[] { "films/a.mkv", "nas/films/2024/new.mkv", "films/z.mkv" }, Real(result));
        Assert.True(result.Complete);
        Assert.Empty(result.Skipped);
    }

    [Fact]
    public void AShortcutIsShownWithoutItsExtension()
    {
        _files.Folder("films").Link("films/Server.lnk", "nas").Folder("nas", "a.mkv");

        Assert.Equal(new[] { "films/Server/a.mkv" }, Shown(_files.Scan().Run([_files["films"]])));
    }

    [Fact]
    public void LinksInACircle_ListEveryFolderOnce()
    {
        _files.Folder("a", "a.mkv").Link("a/to-b", "b").Folder("b", "b.mkv").Link("b/to-a", "a").Link("b/self", "b");
        var listed = new List<string>();
        _files.Listing = folder => { lock (listed) listed.Add(Name(folder)); };

        Assert.Equal(new[] { "a/a.mkv", "b/b.mkv" }, Scan("a"));
        Assert.Equal(new[] { "a", "b" }, listed);
    }

    [Fact]
    public void ALinkToAFolderAbove_AddsWhatIsNewThereAndEnds()
    {
        _files.Folder("top", "top.mkv").Folder("top/films", "film.mkv").Link("top/films/up", "top");

        Assert.Equal(new[] { "top/films/film.mkv", "top/top.mkv" }, Scan("top/films").Order());
    }

    [Fact]
    public void ALinkInsideTheDroppedFolder_ShowsTheVideoAtItsRealPlaceOnly()
    {
        // "0-link" sorts first, but the real folder wins.
        _files.Folder("films").Link("films/0-link", "films/real").Folder("films/real", "a.mkv")
            .Link("films/1-a.mkv", "films/real/a.mkv");

        Assert.Equal(new[] { "films/real/a.mkv" }, Shown(_files.Scan().Run([_files["films"]])));
    }

    [Fact]
    public void DepthCountsThroughLinks()
    {
        _files.Folder("a", "0.mkv").Link("a/l", "b").Folder("b", "1.mkv").Folder("b/c", "2.mkv").Folder("b/c/d", "3.mkv")
            .Link("b/c/far", "e").Folder("e", "far.mkv");
        var scan = new FolderScan { Files = _files, Patience = new Patience(), MaxDepth = 2 };

        Assert.Equal(new[] { "0.mkv", "1.mkv", "2.mkv" },
            scan.Run([_files["a"]]).Media.Select(item => Path.GetFileName(item.Path)).Order());
    }

    [Theory]
    [InlineData(typeof(DirectoryNotFoundException), LinkProblem.Missing, true)]
    [InlineData(typeof(FileNotFoundException), LinkProblem.Missing, true)]
    [InlineData(typeof(UnauthorizedAccessException), LinkProblem.Denied, false)]
    [InlineData(typeof(DriveNotFoundException), LinkProblem.NotConnected, false)]
    [InlineData(typeof(IOException), LinkProblem.NotConnected, false)]
    [InlineData(typeof(InvalidOperationException), LinkProblem.NotConnected, false)]
    public void ALinkThatFails_IsReported_AndTheRestIsListed(Type fault, LinkProblem problem, bool complete)
    {
        _files.Folder("films", "a.mkv").Link("films/broken", "gone").Folder("films/z", "z.mkv")
            .Link("films/good", "other").Folder("other", "o.mkv")
            .Fail("films/broken", (Exception)Activator.CreateInstance(fault)!);

        var result = _files.Scan().Run([_files["films"]]);

        Assert.Equal(new[] { "films/a.mkv", "other/o.mkv", "films/z/z.mkv" }, Real(result));
        Assert.Equal(new SkippedLink("broken", problem), Assert.Single(result.Skipped));
        Assert.Equal(complete, result.Complete);
    }

    [Fact]
    public void ALinkedFolderThatMayNotBeRead_IsReported_APlainSubfolderIsNot()
    {
        _files.Folder("films", "a.mkv").Link("films/link", "private").Folder("private").Folder("films/own")
            .Fail("private", new UnauthorizedAccessException()).Fail("films/own", new UnauthorizedAccessException());

        var result = _files.Scan().Run([_files["films"]]);

        Assert.Equal(new[] { "films/a.mkv" }, Real(result));
        Assert.Equal(new SkippedLink("link", LinkProblem.Denied), Assert.Single(result.Skipped));
        Assert.Equal(2, result.Unread.Count);
    }

    [Fact]
    public void ASilentLink_CostsItsPatienceOnce_AndTheRestIsListed()
    {
        _files.Folder("films", "a.mkv").Link("films/away", "nas").Silence("films/away")
            .Link("films/good", "other").Folder("other", "o.mkv");
        var scan = _files.Scan();

        var watch = Stopwatch.StartNew();
        var result = scan.Run([_files["films"]]);
        Assert.Equal(new[] { "films/a.mkv", "other/o.mkv" }, Real(result));
        Assert.Equal(new SkippedLink("away", LinkProblem.NotConnected), Assert.Single(result.Skipped));
        Assert.True(watch.Elapsed < TimeSpan.FromSeconds(10), $"waited {watch.Elapsed}");

        // Its thread is still stuck: the next scan does not ask again.
        Assert.Equal(new[] { "films/a.mkv", "other/o.mkv" }, Real(scan.Run([_files["films"]])));
        Assert.Equal(1, _files.AskedSilent);

        _files.Folder("nas", "n.mkv").Wake();
        Assert.True(SpinWait.SpinUntil(() => scan.Run([_files["films"]]).Media.Count == 3, 5000),
            "a server that answers again must be asked again");
    }

    [Fact]
    public void ManyLinksToOneSilentServer_AskItOnce()
    {
        _files.Folder("films", "a.mkv");
        for (int i = 0; i < 30; i++)
            _files.Link($"films/away{i}", $"nas/{i}", server: "nas").Silence($"films/away{i}");
        _files.Link("films/other", "other", server: "other").Folder("other", "o.mkv");

        var result = _files.Scan().Run([_files["films"]]);

        Assert.Equal(new[] { "films/a.mkv", "other/o.mkv" }, Real(result));
        Assert.Equal(30, result.Skipped.Count);
        Assert.Equal(1, _files.AskedSilent);
    }

    [Fact]
    public void ALinkedVideo_IsListedOnce_AndStaysWhenItsServerIsSilent()
    {
        _files.Folder("films", "a.mkv").Link("films/b.lnk", "far/b.mkv").Link("films/c.lnk", "far/b.mkv")
            .Link("films/notes.lnk", "far/notes.txt").Link("films/d.mkv", "far/d.mkv").Silence("films/d.mkv")
            .Link("films/e.mkv", "store/0a1b2c");

        Assert.Equal(new[] { "films/a.mkv", "far/b.mkv", "films/d.mkv", "films/e.mkv" }, Scan("films"));
    }

    [Fact]
    public void AFolderThatFallsSilentHalfway_DoesNotHoldTheScan()
    {
        _files.Folder("films", "a.mkv");
        for (int i = 0; i < 20; i++)
            _files.Folder($"films/s{i}", "x.mkv").Silence($"films/s{i}");

        var result = _files.Scan().Run([_files["films"]]);

        Assert.Equal(new[] { "films/a.mkv" }, Real(result));
        Assert.Equal(20, result.Unread.Count);
        Assert.Equal(3, _files.AskedSilent); // then it gives up instead of waiting twenty times
    }

    [Fact]
    public void ASilentServer_DoesNotCostTheDisksTheirFolders()
    {
        _files.On(@"\\nas\films", "nas").On("D", "d").Folder("films", "a.mkv").Link("films/nas", "nas").Link("films/movies", "d");
        for (int i = 0; i < 5; i++)
            _files.Folder($"nas/{i}", "x.mkv").Silence($"nas/{i}");
        _files.Folder("d/series").Folder("d/series/season 1", "s1.mkv");

        var result = _files.Scan().Run([_files["films"]]);

        Assert.Equal(new[] { "films/a.mkv", "d/series/season 1/s1.mkv" }, Real(result));
        Assert.Equal(1, _files.AskedSilent);
        Assert.Equal(5, result.Unread.Count);
    }

    [Fact]
    public void OneDiskGivenUp_DoesNotCostTheOthersTheirFolders()
    {
        _files.On("E", "e").On("D", "d").Folder("films", "a.mkv").Link("films/e", "e").Link("films/movies", "d");
        for (int i = 0; i < 5; i++)
            _files.Folder($"e/{i}", "x.mkv").Silence($"e/{i}");
        _files.Folder("d/series").Folder("d/series/season 1", "s1.mkv");

        Assert.Equal(new[] { "films/a.mkv", "d/series/season 1/s1.mkv" }, Scan("films"));
        Assert.Equal(3, _files.AskedSilent);
    }

    [Fact]
    public void FoldersKnownToBeSilent_AreLeftOutWithoutGivingUpTheirDisk()
    {
        for (int i = 0; i < 4; i++)
            _files.Folder($"d/{i}", "x.mkv").Silence($"d/{i}");
        _files.Folder("d/z", "z.mkv");
        var scan = _files.Scan();
        for (int i = 0; i < 4; i++)
            Assert.Empty(scan.Run([_files[$"d/{i}"]]).Media);

        Assert.Equal(new[] { "d/z/z.mkv" }, Real(scan.Run([_files["d"]])));
        Assert.Equal(4, _files.AskedSilent);
    }

    [Fact]
    public void ManyLinksToOneSleepingDisk_DoNotCostTheOthersTheirAnswer()
    {
        _files.On("E", "e").On("D", "d").On(@"\\nas\v", "nas").Folder("films", "a.mkv").Folder("d", "d.mkv").Folder("nas", "n.mkv");
        for (int i = 0; i < 12; i++)
            _files.Link($"films/{i}", $"e/{i}").Silence($"films/{i}");
        _files.Link("films/x", "d").Link("films/y", "nas");

        var result = _files.Scan().Run([_files["films"]]);

        Assert.Equal(new[] { "films/a.mkv", "d/d.mkv", "nas/n.mkv" }, Real(result));
        Assert.Equal(12, result.Skipped.Count);
    }

    [Fact]
    public void ADiskThatHasToStart_GetsTheTimeOfADroppedItem_AndCostsTheOthersNothing()
    {
        _files.On("D", "d").On(@"\\nas\v", "nas").Folder("films", "a.mkv").Folder("d", "d.mkv").Folder("nas", "n.mkv")
            .Link("films/disk", "d").Slow("films/disk", 700).Link("films/nas", "nas");
        var scan = new FolderScan
        {
            Files = _files, Patience = new Patience(), RootPatience = TimeSpan.FromSeconds(20),
            LinkPatience = TimeSpan.FromMilliseconds(100), LinkedBudget = TimeSpan.FromMilliseconds(400),
        };

        var result = scan.Run([_files["films"]]);

        Assert.Equal(new[] { "films/a.mkv", "d/d.mkv", "nas/n.mkv" }, Real(result));
        Assert.True(result.Complete);
    }

    [Theory]
    [InlineData("elsewhere", false)]
    [InlineData("NAS", true)]      // the server of the dropped folder
    [InlineData("office", true)]   // a connected network drive
    [InlineData("nas.evil", false)]
    public void AShortcutInADroppedFolder_LeadsOnlyToServersInUse(string server, bool followed)
    {
        _files.Connected = ["Office"];
        _files.On(@"\\nas\films", "films").Folder("films", "a.mkv").Link("films/more.lnk", "far", server).Folder("far", "f.mkv");

        var result = _files.Scan().Run([_files["films"]]);

        Assert.Equal(followed ? new[] { "films/a.mkv", "far/f.mkv" } : ["films/a.mkv"], Real(result));
        Assert.Equal(followed ? [] : new[] { new SkippedLink("more", LinkProblem.OtherServer) }, result.Skipped);
    }

    [Fact]
    public void ADroppedShortcut_OpensItsServer_AndShortcutsThereToTheSameOne()
    {
        _files.On(@"\\nas\films", "nas").Folder("desk").Link("desk/films.lnk", "nas", "nas").Folder("nas", "n.mkv")
            .Link("nas/other.lnk", "other", "nas").Folder("other", "o.mkv").Link("nas/away.lnk", "away", "away").Folder("away", "x.mkv");

        var result = _files.Scan().Run([_files["desk/films.lnk"]]);

        Assert.Equal(new[] { "nas/n.mkv", "other/o.mkv" }, Real(result));
        Assert.Equal("away", Assert.Single(result.Skipped).Name);
    }

    [Fact]
    public void PlaybackStartsWithAFileThatAnswered()
    {
        _files.Folder("films", "2.mkv").Link("films/1.mkv", "far/1.mkv").Silence("films/1.mkv");

        var result = _files.Scan().Run([_files["films"]]);

        Assert.Equal(new[] { "films/1.mkv", "films/2.mkv" }, Real(result));
        Assert.Equal(_files["films/2.mkv"], result.First?.Path);
        Assert.Equal("“1.mkv” is not connected", FolderDrop.Describe(result));
    }

    [Fact]
    public void ALinkedVideoThatFellSilent_IsNotListedTwice()
    {
        _files.Folder("films", "2.mkv").Link("films/1.mkv", "far/1.mkv");
        var before = _files.Scan().Run([_files["films"]]);
        _files.Silence("films/1.mkv");

        Assert.Equal(new[] { "far/1.mkv", "films/2.mkv" }, Real(_files.Scan().Run([_files["films"]]).KeepUnread(before)));
    }

    [Fact]
    public async Task ADropThatOpensNothing_LeavesTheSearchOfTheListThatStays()
    {
        _files.Folder("films", "a.mkv").Link("films/Living Room", "nas").Folder("nas", "n.mkv").Folder("empty");
        var drop = new FolderDrop(_files.Scan());
        await drop.ScanAsync([_files["films"]]);
        drop.Use();

        Assert.Empty((await drop.ScanAsync([_files["empty"]]))!.Media); // and no Use

        Assert.True(drop.Matches("living", _files["nas/n.mkv"]));
        _files.Silence("films/Living Room");
        Assert.Equal(2, (await drop.ScanAsync([_files["films"]]))!.Media.Count);
    }

    [Fact]
    public void Limits_EndTheScanAndSaySo()
    {
        _files.Folder("films", "a.mkv");
        for (int i = 0; i < 5; i++)
            _files.Link($"films/l{i}", $"t{i}").Folder($"t{i}", $"{i}.mkv");

        var fewLinks = new FolderScan { Files = _files, Patience = new Patience(), MaxLinks = 2 }.Run([_files["films"]]);
        Assert.Equal(3, fewLinks.Media.Count);
        Assert.Equal(3, fewLinks.Unread.Count);

        var noTime = new FolderScan { Files = _files, Patience = new Patience(), LinkedBudget = TimeSpan.FromMilliseconds(-1) }
            .Run([_files["films"]]);
        Assert.Equal(new[] { "films/a.mkv" }, Real(noTime));
        Assert.Equal(5, noTime.Unread.Count);
    }

    [Fact]
    public void DroppedItems_FilesFoldersAndShortcuts_BecomeOneList()
    {
        _files.Folder("d", "one.mkv", "skip.txt").Folder("d/box", "two.mkv").Link("d/three.lnk", "far").Folder("far", "x.mkv");

        var result = _files.Scan().Run(
            [_files["d/three.lnk"], _files["d/one.mkv"], _files["d/skip.txt"], _files["d/box"], _files["d/box"]]);

        Assert.Equal(new[] { "d/box/two.mkv", "d/one.mkv", "far/x.mkv" }, Real(result));
    }

    [Fact]
    public void AnIncompleteScan_KeepsWhatWasKnownBehindTheSilentLink()
    {
        _files.Folder("films", "a.mkv", "old.mkv").Link("films/nas", "nas").Folder("nas", "n1.mkv", "n2.mkv")
            .Link("films/gone", "gone").Folder("gone", "g.mkv");
        var before = _files.Scan().Run([_files["films"]]);
        Assert.Equal(5, before.Media.Count);

        using var later = new FakeFolderFiles();
        later.Folder("films", "a.mkv", "new.mkv").Link("films/nas", "nas").Silence("films/nas")
            .Link("films/gone", "gone").Fail("films/gone", new DirectoryNotFoundException());
        var after = later.Scan().Run([later["films"]]).KeepUnread(before);

        // The server's videos stay, a deleted file and a dead link do not.
        Assert.Equal(new[] { "films/a.mkv", "nas/n1.mkv", "nas/n2.mkv", "films/new.mkv" }, Real(after));
        Assert.Equal(new[] { false, true, true, false }, after.Media.Select(item => item.Kept));
    }

    [Fact]
    public void KeepUnread_DoesNotMixUpFoldersWithTheSameBeginning()
    {
        string Item(string name) => _files[name];
        var before = new FolderScanResult(
            [new(Item("f/nas/a.mkv"), Item("f/nas/a.mkv")), new(Item("f/nas2/b.mkv"), Item("f/nas2/b.mkv"))], [], []);
        var after = new FolderScanResult([], [], [Item("f/nas")]).KeepUnread(before);

        Assert.Equal(new[] { "f/nas/a.mkv" }, Real(after));
    }

    [Fact]
    public async Task ACancelledScan_GivesNoResult_AndForgetsNothing()
    {
        _files.Folder("films", "a.mkv").Link("films/nas", "nas").Folder("nas", "n.mkv");
        var drop = new FolderDrop(_files.Scan(patienceMs: 30_000));
        Assert.Equal(2, (await drop.ScanAsync([_files["films"]]))!.Media.Count);
        drop.Use();

        _files.Silence("films/nas");
        using var cancel = new CancellationTokenSource();
        var cancelled = drop.ScanAsync([_files["films"]], cancel.Token);
        Assert.True(SpinWait.SpinUntil(() => _files.AskedSilent == 1, 5000));
        cancel.Cancel();
        Assert.Null(await cancelled.WaitAsync(TimeSpan.FromSeconds(5)));

        var replaced = drop.ScanAsync([_files["films"]]);
        Assert.True(SpinWait.SpinUntil(() => _files.AskedSilent == 2, 5000)); // a cancelled wait blames nobody
        _files.Wake();
        var newest = drop.ScanAsync([_files["films"]]);
        Assert.Equal(2, (await newest)!.Media.Count);
        Assert.Null(await replaced.WaitAsync(TimeSpan.FromSeconds(5)));
    }

    [Fact]
    public async Task ASecondDrop_KeepsTheVideosOfAServerThatFellSilent()
    {
        _files.Folder("films", "a.mkv").Link("films/nas", "nas").Folder("nas", "n.mkv");
        var drop = new FolderDrop(_files.Scan());
        await drop.ScanAsync([_files["films"]]);
        drop.Use();
        _files.Silence("films/nas");

        var result = (await drop.ScanAsync([_files["films"]]))!;
        drop.Use();

        Assert.Equal(new[] { "films/a.mkv", "nas/n.mkv" }, Real(result));
        Assert.Equal("“nas” is not connected", FolderDrop.Describe(result));
        Assert.True(drop.Matches("nas n", _files["nas/n.mkv"]));
    }

    [Fact]
    public async Task Search_FindsVideosByTitleAndByTheLinkedFolder()
    {
        _files.Folder("films", "Solaris (1972).mkv").Link("films/Living Room", "nas/v1").Folder("nas/v1/Kubrick", "2001.mkv");
        var drop = new FolderDrop(_files.Scan());
        await drop.ScanAsync([_files["films"]]);
        drop.Use();
        string solaris = _files["films/Solaris (1972).mkv"], odyssey = _files["nas/v1/Kubrick/2001.mkv"];

        Assert.True(drop.Matches("", solaris));
        Assert.True(drop.Matches("  solaris 1972 ", solaris));
        Assert.True(drop.Matches("2001", odyssey));
        Assert.True(drop.Matches("LIVING kubrick", odyssey));
        Assert.False(drop.Matches("living solaris", solaris));
        Assert.False(drop.Matches("living solaris", odyssey));
        Assert.False(drop.Matches("fake", solaris)); // a folder above the dropped one matches nothing
        Assert.True(drop.Matches("other", _files["elsewhere/Other.mkv"])); // a list that no scan made
    }

    [Theory]
    [InlineData(false, "film.mkv")]
    [InlineData(false, "list.m3u")]
    [InlineData(false, "film.mkv", "film.srt")]
    [InlineData(true, "one.mkv", "two.mkv")]
    [InlineData(true, "folder/")]
    [InlineData(true, "film.mkv", "folder/")]
    [InlineData(true, "Server.LNK")]
    public void ADropNeedsAScan_ForFoldersShortcutsAndSeveralVideos(bool expected, params string[] items)
        => Assert.Equal(expected, FolderDrop.NeedsScan(items.Select(item => (item.TrimEnd('/'), item.EndsWith('/'))).ToList()));

    [Fact]
    public void Describe_NamesWhatWasLeftOut()
    {
        static FolderScanResult Skipped(params SkippedLink[] links) => new([], links, []);

        Assert.Null(FolderDrop.Describe(Skipped()));
        Assert.Equal("The original of “A” is no longer there", FolderDrop.Describe(Skipped(new SkippedLink("A", LinkProblem.Missing))));
        Assert.Equal("No access to “A”", FolderDrop.Describe(Skipped(new SkippedLink("A", LinkProblem.Denied))));
        Assert.Equal("4 linked folders did not open: A, B, C…", FolderDrop.Describe(Skipped(
            new("A", LinkProblem.Denied), new("B", LinkProblem.Missing), new("C", LinkProblem.Missing), new("D", LinkProblem.Missing))));
        Assert.Equal("Some folders could not be read", FolderDrop.Describe(new([], [], ["x"])));
    }
}
