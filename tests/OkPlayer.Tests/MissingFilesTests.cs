using System.Diagnostics;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>Which remembered files count as missing, on real folders. The kind of drive is injected, so the
/// answers are the same on every test machine.</summary>
public sealed class FileCheckTests : IDisposable
{
    private readonly string _dir = Directory.CreateTempSubdirectory("okplayer-filecheck-").FullName;

    public void Dispose()
    {
        string link = At("home", "share");
        if (Directory.Exists(link))
            Directory.Delete(link); // the link itself, before what is behind it
        Directory.Delete(_dir, recursive: true);
    }

    private string At(params string[] parts) => Path.Combine(_dir, Path.Combine(parts));

    private string Put(params string[] parts)
    {
        string path = At(parts);
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllText(path, "x");
        return path;
    }

    private FileAvailability Check(string path, DriveType? drive = DriveType.Fixed)
        => FileCheck.Check(path, new[] { At("home") }, _ => drive);

    [Fact]
    public void AFileThatIsThere_IsPresent()
        => Assert.Equal(FileAvailability.Present, Check(Put("films", "here.mkv")));

    [Fact]
    public void ADeletedFile_IsMissing_WhenItsFolderStillHoldsFiles()
    {
        Put("films", "other.mkv");
        Assert.Equal(FileAvailability.Missing, Check(At("films", "deleted.mkv")));
    }

    [Fact]
    public void AnExtendedLengthPath_IsJudgedLikeThePlainOne()
    {
        if (!OperatingSystem.IsWindows())
            return; // the prefix exists on Windows only
        Put("films", "other.mkv");
        Assert.Equal(FileAvailability.Missing, Check(@"\\?\" + At("films", "deleted.mkv")));
    }

    [Theory]
    [InlineData("https://example.com/film.mkv")]
    [InlineData("rtsp://camera/stream")]
    [InlineData(@"\\nas\media\film.mkv")]
    [InlineData(@"\\?\UNC\nas\media\film.mkv")]
    public void AUrlOrNetworkShare_IsNeverMissing(string path)
        => Assert.Equal(FileAvailability.Present, Check(path));

    [Fact]
    public void AFileOnAMappedNetworkDrive_IsNeverMissing()
    {
        Put("films", "other.mkv");
        Assert.Equal(FileAvailability.Present, Check(At("films", "deleted.mkv"), DriveType.Network));
    }

    [Theory]
    [InlineData(DriveType.Removable)]       // another stick may have this letter now
    [InlineData(DriveType.CDRom)]
    [InlineData(DriveType.NoRootDirectory)] // unplugged
    [InlineData(null)]
    public void OnADriveThatProvesNothing_AFileIsOffline(DriveType? drive)
    {
        Put("films", "other.mkv");
        Assert.Equal(FileAvailability.Offline, Check(At("films", "deleted.mkv"), drive));
    }

    [Fact]
    public void ADriveLetterThatIsGone_IsOffline()
    {
        if (!OperatingSystem.IsWindows())
            return; // drive letters exist on Windows only
        string? free = "ZYXWVUTSRQPONMLKJIHGFED".Select(c => c + @":\").FirstOrDefault(root => !Directory.Exists(root));
        Assert.NotNull(free);
        Assert.Equal(FileAvailability.Offline, Check(free + @"films\film.mkv"));       // the letter is not there
        Assert.Equal(FileAvailability.Offline, FileCheck.Check(free + @"films\film.mkv")); // and by the real probe
    }

    [Fact]
    public void AnEmptyFolder_ProvesNothing_HiddenFilesAside()
    {
        Directory.CreateDirectory(At("home", "nas"));
        Assert.Equal(FileAvailability.Offline, Check(At("home", "nas", "film.mkv"))); // as an unmounted volume leaves it
        string hidden = Put("home", "nas", ".settings");
        string ini = Put("home", "nas", OperatingSystem.IsWindows() ? "desktop.ini" : ".desktop");
        if (OperatingSystem.IsWindows())
            File.SetAttributes(ini, FileAttributes.Hidden | FileAttributes.System);
        Assert.True(File.Exists(hidden));
        Assert.Equal(FileAvailability.Offline, Check(At("home", "nas", "film.mkv")));
        Assert.Equal(FileAvailability.Offline, Check(At("home", "nas", "films", "film.mkv")));
    }

    [Fact]
    public void ADeletedFolder_MakesItsFilesMissing_OnlyBelowTheUsersOwnFolders()
    {
        Put("home", "Downloads", "here.mkv");
        Put("srv", "films", "other.mkv");
        Assert.Equal(FileAvailability.Missing, Check(At("home", "Downloads", "deleted folder", "film.mkv")));
        Assert.Equal(FileAvailability.Offline, Check(At("srv", "nas", "film.mkv"))); // maybe another drive's folder
    }

    [Fact]
    public void AFileBehindALink_IsOffline()
    {
        Put("elsewhere", "other.mkv");
        Directory.CreateDirectory(At("home"));
        if (OperatingSystem.IsWindows()) // a junction needs no special rights, a symbolic link does
            Process.Start("cmd.exe", $"/c mklink /J \"{At("home", "share")}\" \"{At("elsewhere")}\"").WaitForExit();
        else
            Directory.CreateSymbolicLink(At("home", "share"), At("elsewhere"));
        Assert.True(File.Exists(At("home", "share", "other.mkv")));
        Assert.Equal(FileAvailability.Offline, Check(At("home", "share", "film.mkv")));
    }

    [Theory]
    [InlineData("film.mkv")]
    [InlineData("")]
    public void APathThatNamesNoPlace_IsOffline(string path)
        => Assert.Equal(FileAvailability.Offline, Check(path));

    [Fact]
    public void ClosestFolder_IsTheLastOneThatStillExists()
    {
        Put("films", "other.mkv");
        Assert.Equal(At("films"), FileCheck.ClosestFolder(At("films", "gone", "too", "film.mkv")));
        Assert.Null(FileCheck.ClosestFolder("film.mkv"));
    }
}

/// <summary>Finding a moved file and removing missing ones, with history.json on a real disk.</summary>
public sealed class HistoryMissingTests : IDisposable
{
    private readonly string _dir = Directory.CreateTempSubdirectory("okplayer-missing-").FullName;
    private readonly HashSet<string> _missing = new();
    private const string Old = @"C:\old\film.mkv";
    private const string Url = "https://example.com/film.mkv";

    private string JsonPath => Path.Combine(_dir, "history.json");

    public void Dispose() => Directory.Delete(_dir, recursive: true);

    private HistoryService New() => new(JsonPath, new MissingFiles(Look));

    private FileAvailability Look(string path)
    {
        lock (_missing)
            return _missing.Contains(path) ? FileAvailability.Missing : FileAvailability.Present;
    }

    private void SetMissing(params string[] paths)
    {
        lock (_missing)
        {
            _missing.Clear();
            _missing.UnionWith(paths);
        }
    }

    private string Media(string name)
    {
        string path = Path.Combine(_dir, name);
        File.WriteAllText(path, "x");
        return path;
    }

    private static void WaitFor(Func<bool> condition)
        => Assert.True(SpinWait.SpinUntil(condition, TimeSpan.FromSeconds(10)), "timed out");

    /// <summary>While the returned stream is open nothing can replace history.json: on Windows because it is
    /// open, elsewhere because its temporary file is a folder.</summary>
    private IDisposable BlockSaving()
    {
        Directory.CreateDirectory(ViewerFile.Staged(JsonPath));
        return new FileStream(JsonPath, FileMode.Open, FileAccess.Read, FileShare.Read);
    }

    [Fact]
    public void CheckFiles_ReportsWhatTheDiskSays_AndSkipsUrls()
    {
        File.WriteAllText(JsonPath, $$"""{ "C:\\old\\film.mkv": {}, "C:\\here.mkv": {}, "{{Url}}": {} }""");
        var h = New();
        SetMissing(Old, Url);
        int raised = 0;
        h.AvailabilityChanged += () => Interlocked.Increment(ref raised);
        Assert.Null(h.Availability(Old)); // nothing is claimed before the disk has answered

        h.CheckFiles();
        WaitFor(() => Volatile.Read(ref raised) == 1);
        Assert.Equal(FileAvailability.Missing, h.Availability(Old));
        Assert.Equal(FileAvailability.Present, h.Availability(@"C:\here.mkv"));
        Assert.Null(h.Availability(Url));
        Assert.Equal(3, h.All().Count); // missing entries stay listed

        SetMissing();
        h.CheckFiles();
        WaitFor(() => Volatile.Read(ref raised) == 2); // back again
        Assert.Equal(FileAvailability.Present, h.Availability(Old));
    }

    [Fact]
    public async Task Relocate_MovesTheWholeRecord_AndPersists()
    {
        var h = New();
        h.Record(Old, 120, 600, subtitleId: 3, audioId: -1);
        h.AddBookmark(Old, 42);
        h.AddUserChapter(Old, 30, "Intro");
        h.SetPoster(Old, "poster.png");
        string opened = h.Get(Old)!.LastOpenedUtc;
        string moved = Media("film renamed.mkv");
        int changed = 0;
        h.Changed += () => changed++;

        Assert.Equal(HistoryEditResult.Done, await h.RelocateAsync(Old, moved));
        Assert.Equal(1, changed);
        Assert.Equal(FileAvailability.Present, h.Availability(moved));
        foreach (var service in new[] { h, New() }) // in memory and from disk
        {
            var (path, r) = service.All().Single();
            Assert.Equal(moved, path);
            Assert.Equal((120, 600, false), (r.Position, r.Duration, r.Finished));
            Assert.Equal((3, -1), (r.SubtitleId, r.AudioId));
            Assert.Equal(new[] { 42.0 }, r.Bookmarks);
            Assert.Equal("Intro", r.UserChapters.Single().Title);
            Assert.Equal("poster.png", r.PosterPath);
            Assert.Equal(opened, r.LastOpenedUtc);
            Assert.Equal("film renamed", r.Title);
            Assert.Equal(moved, service.Recents(10).Single().Path); // Continue watching has it again
        }
    }

    [Fact]
    public async Task Relocate_KeepsATitleThatIsNotTheFileName()
    {
        var h = New();
        h.Record(Old, 1, 600);
        h.Get(Old)!.Title = "The Film";
        string moved = Media("b.mkv");
        await h.RelocateAsync(Old, moved);
        Assert.Equal("The Film", h.Get(moved)!.Title);
    }

    [Fact]
    public async Task Relocate_OntoARememberedFile_MergesTheTwo()
    {
        var h = New();
        string moved = Media("film.mkv");
        h.Record(Old, 300, 600, subtitleId: 3);
        h.AddBookmark(Old, 10);
        h.AddBookmark(Old, 80);
        h.Record(moved, 20, 601, subtitleId: 1, audioId: 2);
        h.AddBookmark(moved, 50);
        h.AddBookmark(moved, 80.2); // the same mark
        h.AddUserChapter(moved, 5, "New");
        string latest = h.Get(moved)!.LastOpenedUtc;

        Assert.Equal(HistoryEditResult.Done, await h.RelocateAsync(Old, moved));
        var (path, r) = New().All().Single(); // one entry, not two
        Assert.Equal(moved, path);
        Assert.Equal((300, 600), (r.Position, r.Duration)); // the furthest progress
        Assert.Equal((3, 2), (r.SubtitleId, r.AudioId));    // the moved entry's choice, then the other's
        Assert.Equal(new[] { 10.0, 50.0, 80.0 }, r.Bookmarks);
        Assert.Equal("New", r.UserChapters.Single().Title);
        Assert.Equal(latest, r.LastOpenedUtc);
    }

    [Theory]
    [InlineData(100, false, 200, false, 200, false)] // the new place is further
    [InlineData(200, false, 0, true, 0, true)]       // finished is furthest
    [InlineData(0, true, 200, false, 0, true)]       // from either side
    public async Task Relocate_Merge_KeepsTheFurthestProgress(
        double oldPosition, bool oldFinished, double newPosition, bool newFinished, double position, bool finished)
    {
        var h = New();
        string moved = Media("film.mkv");
        h.Record(Old, oldPosition, 600, oldFinished);
        h.Record(moved, newPosition, 600, newFinished);
        await h.RelocateAsync(Old, moved);
        Assert.Equal((position, finished), (h.Get(moved)!.Position, h.Get(moved)!.Finished));
    }

    [Theory]
    [InlineData(300, 20.0, true)]
    [InlineData(300, null, true)]  // nothing was saved for the new place yet
    [InlineData(100, 200.0, false)]  // the viewer is further already
    public async Task Relocate_OntoTheOpenFile_KeepsThePlaceThatCameBackForThePlayer(
        double oldPosition, double? newPosition, bool comesBack)
    {
        var h = New();
        string moved = Media("film.mkv");
        h.Record(Old, oldPosition, 600);
        h.Opened(moved, byViewer: true);
        if (newPosition is { } position)
            h.Record(moved, position, 600);
        Assert.False(h.TakeFoundPlace());

        Assert.Equal(HistoryEditResult.Done, await h.RelocateAsync(Old, moved));
        h.Record(moved, 30, 600, subtitleId: 2); // the player saves before it has gone there
        Assert.Equal((comesBack ? oldPosition : 30, 2), (h.Get(moved)!.Position, h.Get(moved)!.SubtitleId));

        Assert.Equal(comesBack, h.TakeFoundPlace());
        Assert.False(h.TakeFoundPlace()); // once
        h.Record(moved, 310, 600);
        Assert.Equal(310, h.Get(moved)!.Position);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task Relocate_OntoTheOpenFile_IsNotTakenForWhatComesBackAfterIt(bool same)
    {
        var h = New();
        string moved = Media("film.mkv");
        h.Record(Old, 300, 600);
        h.Opened(moved, byViewer: true);
        await h.RelocateAsync(Old, moved);
        h.Opened(same ? moved : Media("other.mkv"), byViewer: true, again: true);
        Assert.Equal(same, h.TakeFoundPlace());
    }

    [Fact]
    public async Task Relocate_OntoTheOpenFile_WithResumeOff_KeepsThePlaceUntilTheViewerHasComeThatFar()
    {
        var h = New();
        string moved = Media("film.mkv");
        h.Record(Old, 300, 600);
        h.Opened(moved, byViewer: true);
        h.Record(moved, 20, 600);
        await h.RelocateAsync(Old, moved);
        bool found = h.TakeFoundPlace();
        if (ResumePlace.StaysInHistory(h.Get(moved)!.Position, 20, found, resume: false))
            h.KeepPlace();

        h.Record(moved, 30, 600, subtitleId: 2);
        Assert.Equal((300, 2), (h.Get(moved)!.Position, h.Get(moved)!.SubtitleId));
        h.Opened(moved, byViewer: true, again: true); // back from Home to the video
        h.Record(moved, 40, 600);
        Assert.Equal(300, New().Get(moved)!.Position);

        h.Record(moved, 310, 600);
        h.Record(moved, 200, 600); // from here on it goes with the viewer, also back
        Assert.Equal(200, h.Get(moved)!.Position);
    }

    [Theory]
    [InlineData(true)]  // played to its end
    [InlineData(false)] // opened once more
    public async Task Relocate_OntoTheOpenFile_WithResumeOff_DoesNotKeepThePlaceForever(bool finished)
    {
        var h = New();
        string moved = Media("film.mkv");
        h.Record(Old, 300, 600);
        h.Opened(moved, byViewer: true);
        await h.RelocateAsync(Old, moved);
        h.TakeFoundPlace();
        h.KeepPlace();
        if (!finished)
            h.Opened(moved, byViewer: true);
        h.Record(moved, 0, 600, finished);
        Assert.Equal((0, finished), (h.Get(moved)!.Position, h.Get(moved)!.Finished));
    }

    [Fact]
    public async Task Relocate_OntoAFileThatIsNotOpen_LeavesThePlayerAlone()
    {
        var h = New();
        string moved = Media("film.mkv");
        h.Record(Old, 300, 600);
        h.Opened(Media("other.mkv"), byViewer: true);
        await h.RelocateAsync(Old, moved);
        Assert.False(h.TakeFoundPlace());

        h.Record(Old, 400, 600);
        h.Opened(moved, byViewer: true);
        await h.RelocateAsync(Old, moved);
        h.Opened(Media("other.mkv"), byViewer: true); // the place belonged to the file before
        Assert.False(h.TakeFoundPlace());
    }

    [Fact]
    public async Task Relocate_RefusesWhatIsNoPlaceForTheEntry_AndChangesNothing()
    {
        var h = New();
        h.Record(Old, 120, 600);
        string moved = Media("film.mkv");
        int changed = 0;
        h.Changed += () => changed++;

        Assert.Equal(HistoryEditResult.NotThere, await h.RelocateAsync(Old, Path.Combine(_dir, "no.mkv")));
        Assert.Equal(HistoryEditResult.NotThere, await h.RelocateAsync(Old, Url));
        Assert.Equal(HistoryEditResult.NotMedia, await h.RelocateAsync(Old, Media("notes.txt")));
        Assert.Equal(HistoryEditResult.Unchanged, await h.RelocateAsync(@"C:\unknown.mkv", moved));
        h.Private = true;
        Assert.Equal(HistoryEditResult.Unchanged, await h.RelocateAsync(Old, moved));

        Assert.Equal(0, changed);
        Assert.Equal(120, h.Get(Old)!.Position);
        Assert.Null(h.Get(moved));
    }

    [Fact]
    public async Task Relocate_ToItsOwnPlace_KeepsTheEntry()
    {
        var h = New();
        string back = Media("film.mkv");
        h.Record(back, 120, 600);
        Assert.Equal(HistoryEditResult.Unchanged, await h.RelocateAsync(back, back));
        Assert.Equal(120, h.Get(back)!.Position);
    }

    [Fact]
    public async Task Relocate_ThatCannotBeSaved_IsRolledBack()
    {
        var h = New();
        string moved = Media("film.mkv");
        h.Record(Old, 300, 600);
        h.Record(moved, 20, 600);
        using (BlockSaving())
            Assert.Equal(HistoryEditResult.NotSaved, await h.RelocateAsync(Old, moved));
        foreach (var service in new[] { h, New() })
        {
            Assert.Equal(300, service.Get(Old)!.Position);
            Assert.Equal(20, service.Get(moved)!.Position);
        }
    }

    [Fact]
    public async Task RemoveMissing_ForgetsAllConfirmedFilesThatAreStillGone_AndPersists()
    {
        const string second = @"C:\old\second.mkv", back = @"C:\old\back.mkv", unasked = @"C:\old\unasked.mkv";
        var h = New();
        foreach (string path in new[] { Old, second, back, unasked })
            h.Record(path, 10, 600);
        SetMissing(Old, second, unasked, @"C:\never\recorded.mkv"); // `back` returned after the question was asked
        int changed = 0;
        h.Changed += () => changed++;

        Assert.Equal(HistoryEditResult.Done,
            await h.RemoveMissingAsync(new[] { Old, second, back, @"C:\never\recorded.mkv" }));
        Assert.Equal(1, changed); // one edit, not one per file
        foreach (var service in new[] { h, New() })
            Assert.Equal(new[] { back, unasked }, service.All().Select(x => x.Path).Order());

        Assert.Equal(HistoryEditResult.Unchanged, await h.RemoveMissingAsync(new[] { back }));
        Assert.Equal(HistoryEditResult.Unchanged, await h.RemoveMissingAsync(Array.Empty<string>()));
        Assert.Equal(1, changed);
    }

    [Fact]
    public async Task RemoveMissing_KeepsOfflineFilesAndUrls()
    {
        File.WriteAllText(JsonPath, $$"""{ "C:\\old\\film.mkv": {}, "{{Url}}": {} }""");
        var h = new HistoryService(JsonPath, new MissingFiles(
            path => path == Url ? FileAvailability.Missing : FileAvailability.Offline));
        Assert.Equal(HistoryEditResult.Unchanged, await h.RemoveMissingAsync(new[] { Old, Url }));
        Assert.Equal(2, h.All().Count);
    }

    /// <summary>The drive is taken away while the player asks. Then nobody knows whether the files are there.</summary>
    [Theory]
    [InlineData(FileAvailability.Offline)]
    [InlineData(FileAvailability.Present)]
    public async Task RemoveMissing_DoesNotSayThatTheFilesAreBack(FileAvailability later)
    {
        File.WriteAllText(JsonPath, """{ "C:\\old\\film.mkv": {} }""");
        var h = new HistoryService(JsonPath, new MissingFiles(_ => later));

        Assert.Equal("Nothing removed: the files may still be there",
            HistoryFormat.MissingRemovedLabel(await h.RemoveMissingAsync(new[] { Old })));
        Assert.Single(h.All());
    }

    [Fact]
    public void Remove_ForgetsOneMissingEntry_AndPersists()
    {
        const string second = @"C:\old\second.mkv";
        var h = New();
        h.Record(Old, 10, 600);
        h.Record(second, 10, 600);
        SetMissing(Old, second);
        Assert.Equal(HistoryEditResult.Done, h.Remove(Old));
        Assert.Equal(second, New().All().Single().Path);
    }

    [Fact]
    public async Task RemoveMissing_ThatCannotBeSaved_IsRolledBack()
    {
        var h = New();
        h.Record(Old, 10, 600);
        SetMissing(Old);
        using (BlockSaving())
            Assert.Equal(HistoryEditResult.NotSaved, await h.RemoveMissingAsync(new[] { Old }));
        Assert.NotNull(h.Get(Old));
        Assert.NotNull(New().Get(Old));
    }

    [Fact]
    public async Task ADiskThatHangs_HoldsUpNeitherTheAnswerNorTheCleanUp()
    {
        using var released = new ManualResetEventSlim();
        int looks = 0;
        var files = new MissingFiles(_ =>
        {
            Interlocked.Increment(ref looks);
            released.Wait(TimeSpan.FromSeconds(30));
            return FileAvailability.Missing;
        }, confirmTimeout: TimeSpan.FromMilliseconds(50));
        var h = new HistoryService(JsonPath, files);
        h.Record(Old, 10, 600);

        h.CheckFiles();
        Assert.Null(h.Availability(Old));
        Assert.Equal(HistoryEditResult.NoAnswer, await h.RemoveMissingAsync(new[] { Old }));
        for (int i = 0; i < 50; i++) // asking again and again piles up no further looks
        {
            h.CheckFiles();
            Assert.Equal(HistoryEditResult.NoAnswer, await h.RemoveMissingAsync(new[] { Old }));
        }
        WaitFor(() => Volatile.Read(ref looks) == 2); // one check, one last look
        Assert.NotNull(h.Get(Old));

        released.Set();
        WaitFor(() => h.Availability(Old) == FileAvailability.Missing);
        Assert.NotNull(h.Get(Old)); // the late answer removed nothing
        HistoryEditResult result = HistoryEditResult.NoAnswer;
        for (int i = 0; i < 100 && result == HistoryEditResult.NoAnswer; i++)
        {
            result = await h.RemoveMissingAsync(new[] { Old });
            await Task.Delay(10);
        }
        Assert.Equal(HistoryEditResult.Done, result);
        Assert.Null(h.Get(Old));
    }
}
