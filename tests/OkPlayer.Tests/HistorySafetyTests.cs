using System.Text.Json;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>What was saved is not lost to a file that could not be read, and what was removed stays removed.</summary>
public sealed class HistorySafetyTests : IDisposable
{
    private const string Film = @"C:\media\film.mkv";
    private const string Other = @"C:\media\other.mkv";
    private const string Linked = @"C:\link\film.mkv"; // the path of Film through a linked folder
    private const string Video = "https://www.youtube.com/watch?v=abcdefghijk";

    private readonly string _dir = Directory.CreateTempSubdirectory("okplayer-safety-").FullName;
    private string JsonPath => Path.Combine(_dir, "history.json");
    private string Posters => Path.Combine(_dir, "posters");

    public void Dispose() => Directory.Delete(_dir, recursive: true);

    private HistoryService New() => new(JsonPath, posters: Posters);

    /// <summary>As a virus scanner does: nobody else can open the file.</summary>
    private FileStream Lock() => new(JsonPath, FileMode.Open, FileAccess.Read, FileShare.None);

    /// <summary>Nothing can be written: the temporary file is a folder.</summary>
    private void BlockSaving() => Directory.CreateDirectory(ViewerFile.Staged(JsonPath));
    private void AllowSaving() => Directory.Delete(ViewerFile.Staged(JsonPath));

    private string[] Copies() => Directory.GetFiles(_dir, "history.json.unreadable-*").Order().ToArray();

    private void Seed(Action<HistoryService>? more = null)
    {
        var h = New();
        h.Record(Film, 3000, 6000, subtitleId: 2);
        h.AddBookmark(Film, 30);
        h.AddUserChapter(Film, 40, "Mark");
        h.Record(Other, 100, 6000);
        more?.Invoke(h);
    }

    // ---- a file in use ----

    [Fact]
    public async Task AFileInUseForAMomentAtTheStart_IsReadAllTheSame()
    {
        Seed();
        FileStream locked = Lock();
        Task release = BriefLock.Release(locked, 80);

        var h = New();

        await release;
        Assert.Equal(2, h.All().Count);
        Assert.Null(h.TakeNotice());
    }

    [Fact]
    public void AFileInUseForLonger_IsNotReplaced_AndIsPutTogetherWithWhatWasRecordedMeanwhile()
    {
        Seed();
        string before = File.ReadAllText(JsonPath);
        HistoryService h;
        using (Lock())
        {
            h = New();
            Assert.Empty(h.All());
            h.Record(Film, 20, 6000);
            h.AddBookmark(Film, 50);
            h.AddUserChapter(Film, 60, "Later");
            h.Record(Video, 700, 3600);
            Assert.Contains("can't be read", h.TakeNotice());
            Assert.Null(h.TakeNotice()); // said once
        }
        Assert.Equal(before, File.ReadAllText(JsonPath));
        int changed = 0;
        h.Changed += () => changed++;

        h.Record(Video, 710, 3600);

        Assert.Equal(1, changed); // Home and History show what was read
        foreach (var service in new[] { h, New() })
        {
            Assert.Equal(new[] { Film, Other, Video }.Order(), service.All().Select(x => x.Path).Order());
            FileRecord film = service.Get(Film)!;
            Assert.Equal((3000, 2), (film.Position, film.SubtitleId));
            Assert.Equal(new[] { 30.0, 50.0 }, film.Bookmarks);
            Assert.Equal(new[] { "Mark", "Later" }, film.UserChapters.Select(c => c.Title));
            Assert.Equal(710, service.Get(Video)!.Position);
        }
        Assert.Empty(Copies());
    }

    [Fact]
    public void AFileReadWhenTheViewerIsWellIntoTheFilm_KeepsItsPlaceUntilTheViewerHasComeThatFar()
    {
        Seed();
        HistoryService h;
        using (Lock())
        {
            h = New();
            h.Opened(Film, byViewer: true);
            h.Record(Film, 31, 6000);
        }
        h.Record(Film, 41, 6000); // reads the file
        double place = h.Get(Film)!.Position;
        Assert.Equal(3000, place);
        Assert.False(ResumePlace.GoesToLate(place, 41, found: false)); // the picture does not jump away

        if (ResumePlace.StaysInHistory(place, 41, found: false, resume: true))
            h.KeepPlace();
        h.Record(Film, 51, 6000);
        Assert.Equal(3000, New().Get(Film)!.Position); // the next start goes there

        h.Record(Film, 3010, 6000);
        Assert.Equal(3010, New().Get(Film)!.Position);
    }

    [Fact]
    public void AKeptPlace_IsWhereTheNextStartGoes()
    {
        Seed();
        var h = New();
        Assert.Null(h.KeptPlace);
        h.Opened(Film, byViewer: true);
        Assert.Null(h.KeptPlace);
        h.KeepPlace();
        h.Record(Film, 51, 6000);
        Assert.Equal(3000, h.KeptPlace);

        h.Record(Film, 3010, 6000); // from here on the next start goes to where the viewer is
        Assert.Null(h.KeptPlace);
    }

    [Fact]
    public void AKeptPlace_GoesWhenTheViewerIsInTheFinalStretch()
    {
        Seed();
        var h = New();
        h.Opened(Film, byViewer: true);
        h.KeepPlace();
        h.Record(Film, 0, 6000); // back at the start, which is not the end
        Assert.Equal(3000, h.KeptPlace);

        h.Record(Film, 0, 6000, atEnd: true);
        Assert.Null(h.KeptPlace);
        Assert.Equal((0, false), (New().Get(Film)!.Position, New().Get(Film)!.Finished));
    }

    [Fact]
    public void AKeptPlace_StaysWhileTheFilmWaitsForTheMusic()
    {
        Seed();
        var h = New();
        h.Opened(Film, byViewer: true);
        h.KeepPlace();
        h.Record(Film, 51, 6000);
        h.Opened(Other, byViewer: true); // the film is parked
        Assert.Null(h.KeptPlace);
        h.Record(Other, 20, 6000);
        h.Opened(Film, byViewer: true, again: true); // and comes back
        h.Record(Film, 61, 6000);

        var saved = New();
        Assert.Equal((3000, 20), (saved.Get(Film)!.Position, saved.Get(Other)!.Position));
    }

    [Fact]
    public void AnOldNameWithParentSteps_InAFileThatIsReadLate_IsStillTheSameFilm()
    {
        const string small = "https://www.youtube.com/watch?v=abcdefghijk", large = "https://www.youtube.com/watch?v=ABCDEFGHIJK";
        var before = New();
        before.Record(@"C:\media\lists\..\film.mkv", 3000, 6000, subtitleId: 2);
        before.Record(small, 100, 3600);
        before.Record(large, 200, 3600); // the two videos stay two while names are put in order
        HistoryService h;
        using (Lock())
        {
            h = New();
            h.Record(Film, 20, 6000);
        }
        h.Record(Other, 1, 6000);

        foreach (var service in new[] { h, New() })
        {
            Assert.Equal(new[] { Film, Other, small, large }.Order(), service.All().Select(x => x.Path).Order());
            Assert.Equal((3000, 2), (service.Get(Film)!.Position, service.Get(Film)!.SubtitleId));
            Assert.Equal((100, 200), (service.Get(small)!.Position, service.Get(large)!.Position));
        }
    }

    [Fact]
    public void AFinishedFilmStartedAgainMeanwhile_IsNoLongerFinished()
    {
        New().Record(Film, 0, 6000, finished: true);
        HistoryService h;
        using (Lock())
        {
            h = New();
            h.Record(Film, 900, 6000);
        }
        h.Record(Other, 1, 6000);
        Assert.Equal((900, false), (New().Get(Film)!.Position, New().Get(Film)!.Finished));
    }

    [Fact]
    public async Task AFileInUse_IsTriedAgainInTheBackground()
    {
        Seed();
        HistoryService h;
        Task later;
        using (Lock())
        {
            h = New();
            h.Record(Video, 700, 3600);
            later = h.CatchUpLaterAsync(TimeSpan.FromMilliseconds(20));
            await Task.Delay(60);
            Assert.Single(h.All());
        }
        await later.WaitAsync(TimeSpan.FromSeconds(10));
        Assert.Equal(3, h.All().Count);
        Assert.Equal(3, New().All().Count);
        Assert.Null(h.TakeNotice()); // nothing to tell any more
    }

    [Fact]
    public void WhileTheFileIsInUse_NothingIsReportedRemoved()
    {
        Seed();
        HistoryService h;
        using (Lock())
        {
            h = New();
            h.Record(Film, 20, 6000);
            Assert.Equal(HistoryEditResult.NotSaved, h.Remove(Film));
            Assert.Null(h.Clear());
            Assert.NotNull(h.Get(Film));
        }
        Assert.Equal(HistoryEditResult.Done, h.Remove(Film));
        Assert.Equal(Other, New().All().Single().Path); // neither the new nor the old entry is left
    }

    [Fact]
    public void ARetentionAskedForWhileTheFileIsInUse_AppliesOnceItIsRead()
    {
        File.WriteAllText(JsonPath, """{"C:\\old.mkv": {"Position": 1, "Duration": 9, "LastOpenedUtc": "2001-01-01T00:00:00Z"}}""");
        HistoryService h;
        using (Lock())
        {
            h = New();
            Assert.Equal(0, h.PruneOlderThan(30));
        }
        h.Record(Film, 20, 6000);
        Assert.Equal(Film, New().All().Single().Path);
    }

    [Fact]
    public void AnEmptyChapterInTheFile_DoesNotStopTheRestFromComingBack()
    {
        File.WriteAllText(JsonPath, """
            {"C:\\media\\film.mkv": {"Position": 3000, "Duration": 6000, "UserChapters": [null, {"Time": 40, "Title": "Mark"}]},
             "C:\\media\\other.mkv": {"Position": 100, "Duration": 6000}}
            """);
        HistoryService h;
        using (Lock())
        {
            h = New();
            h.Record(Film, 20, 6000);
            h.AddUserChapter(Film, 60, "Later");
        }
        h.Record(Video, 700, 3600);

        var later = New();
        Assert.Equal(new[] { Film, Other, Video }.Order(), later.All().Select(x => x.Path).Order());
        Assert.Equal(3000, later.Get(Film)!.Position);
        Assert.Equal(new[] { "Mark", "Later" }, later.GetUserChapters(Film).Select(c => c.Title));
    }

    [Fact]
    public void WhatCannotBePutTogether_IsCopiedBeforeAnythingIsWritten()
    {
        Seed();
        string before = File.ReadAllText(JsonPath);
        HistoryService h;
        using (Lock())
        {
            h = New();
            h.Record(Film, 20, 6000);
            h.Record(Other, 30, 6000);
        }
        int joined = 0;
        h.Joining = (recorded, stored) => ++joined == 2 ? throw new InvalidOperationException() : stored;

        h.Record(Video, 700, 3600);

        Assert.Equal(before, File.ReadAllText(Assert.Single(Copies())));
        Assert.Contains("damaged", h.TakeNotice());
        // All of what was recorded here, and nothing half put together.
        Assert.Equal((20, 30, 700), (New().Get(Film)!.Position, New().Get(Other)!.Position, New().Get(Video)!.Position));
    }

    // ---- a damaged file ----

    [Theory]
    [InlineData("{\"C:\\\\media\\\\film.mkv\": {\"Posi")]
    [InlineData("")]
    [InlineData("null")]
    [InlineData("[1, 2]")]
    public void ADamagedFile_IsCopiedBeforeTheFirstWrite(string damaged)
    {
        File.WriteAllText(JsonPath, damaged);
        var h = New();
        Assert.Empty(h.All());
        Assert.Contains("damaged", h.TakeNotice());
        Assert.Null(h.TakeNotice());
        Assert.Empty(Copies()); // reading alone changes nothing
        Assert.Equal(damaged, File.ReadAllText(JsonPath));

        h.Record(Film, 20, 6000);
        h.Record(Film, 30, 6000);

        Assert.Equal(damaged, File.ReadAllText(Assert.Single(Copies())));
        Assert.Equal(30, New().Get(Film)!.Position);
        Assert.Null(New().TakeNotice());
    }

    [Fact]
    public void ACopyOfADamagedFile_NeverReplacesAnEarlierOne()
    {
        File.WriteAllText(JsonPath + ".unreadable-5", "first");
        File.WriteAllText(JsonPath, "second");
        ViewerFile.KeepCopy(JsonPath, 5);
        File.WriteAllText(JsonPath, "third");
        ViewerFile.KeepCopy(JsonPath, 5);
        Assert.Equal(new[] { "first", "second", "third" }, Copies().Select(File.ReadAllText));
        Assert.EndsWith(".unreadable-5-2", Copies()[2]);
    }

    [Fact]
    public void TenCopiesOfDamagedFiles_AreEnough_AndTheLargestIsOneOfThem()
    {
        const string whole = "all the films the viewer has seen, and the places in them";
        foreach (string name in Enumerable.Range(0, 12).Select(number => $"10-{number}").Append("mine"))
            File.WriteAllText($"{JsonPath}.unreadable-{name}", name);
        File.WriteAllText($"{JsonPath}.unreadable-9", whole);
        File.WriteAllText(JsonPath, "damaged");
        ViewerFile.KeepCopy(JsonPath, 11);
        string[] left = Copies().Select(File.ReadAllText).ToArray();
        Assert.Equal(11, left.Length); // ten, and one with a name of the viewer's own
        Assert.Contains("damaged", left);
        Assert.Contains("mine", left);
        Assert.Contains(whole, left);
        Assert.DoesNotContain("10-3", left);
        Assert.Contains("10-4", left);

        // The clock was ahead when the others were made. The new copy still stays.
        File.WriteAllText(JsonPath, "damaged again");
        ViewerFile.KeepCopy(JsonPath, 1);
        Assert.Contains("damaged again", Copies().Select(File.ReadAllText));
        Assert.Contains(whole, Copies().Select(File.ReadAllText));
        Assert.Equal(11, Copies().Length);
    }

    [Fact]
    public void ADamagedFileThatCannotBeCopied_IsNotTakenForAMissingOne()
    {
        Directory.CreateDirectory(JsonPath); // there, but File.Exists says no, as it does when it may not look
        Exception? refused = Record.Exception(() => ViewerFile.KeepCopy(JsonPath, 5));
        Assert.True(refused is IOException or UnauthorizedAccessException, $"{refused}");
        ViewerFile.KeepCopy(Path.Combine(_dir, "none.json"), 5); // nothing there, nothing to keep
        Assert.Empty(Copies());
    }

    [Fact]
    public void EmptyEntriesInTheFile_DoNoHarm()
    {
        File.WriteAllText(JsonPath, """{"C:\\a.mkv": null, "C:\\media\\film.mkv": {"Position": 5, "Bookmarks": null, "UserChapters": null}}""");
        var h = New();
        Assert.True(h.AddBookmark(Film, 7));
        Assert.True(h.AddUserChapter(Film, 8, "x"));
        Assert.Equal(5, New().All().Single().Record.Position);
    }

    // ---- removed while it plays ----

    /// <summary>Everything the player writes down by itself, or for the viewer, about what plays.</summary>
    private static void WriteEverything(HistoryService h, string path)
    {
        h.Record(path, 200, 6000);                 // the timer, going Home, closing
        h.Record(path, 0, 6000, finished: true);   // the end of the film
        h.SetPoster(path, "poster.png");
        Assert.False(h.AddBookmark(path, 5));
        Assert.False(h.AddUserChapter(path, 5, "x"));
        Assert.False(h.RenameUserChapter(path, 5, "y"));
    }

    [Theory]
    [InlineData(Film, Film, false)]
    [InlineData(Film, Film, true)]
    [InlineData("https://youtu.be/abcdefghijk?t=9", Video, false)]
    [InlineData("https://youtu.be/abcdefghijk?t=9", Video, true)]
    public void WhatIsRemovedWhileItPlays_ComesBackOnlyWhenTheViewerOpensItAgain(string opened, string listed, bool clear)
    {
        var h = New();
        h.Opened(opened, byViewer: true);
        h.Record(opened, 100, 6000);
        if (clear)
            Assert.Equal(1, h.Clear());
        else
            Assert.Equal(HistoryEditResult.Done, h.Remove(listed));

        WriteEverything(h, opened);
        h.Opened(opened, byViewer: false); // the queue comes round to it
        WriteEverything(h, opened);
        h.Closed();
        WriteEverything(h, opened);
        Assert.Empty(h.All());
        Assert.Empty(New().All());
        Assert.True(h.IsRemoved(listed));

        h.Record(Other, 10, 6000); // anything else is kept as ever
        h.Opened(opened, byViewer: true);
        h.Record(opened, 300, 6000);
        Assert.True(h.AddBookmark(opened, 5));
        Assert.Equal(new[] { listed, Other }.Order(), New().All().Select(x => x.Path).Order());
    }

    [Fact]
    public void ClearingBeforeTheFirstWrite_AlsoHoldsForWhatPlays()
    {
        var h = New();
        h.Opened(Film, byViewer: true);
        Assert.Equal(0, h.Clear());
        h.Record(Film, 100, 6000);
        Assert.Empty(h.All());
    }

    [Fact]
    public void RemovingTheEntryThroughALink_HoldsForTheRealPathThatPlays()
    {
        var h = New();
        h.Record(Linked, 100, 6000);
        h.AlsoKnownAs([(Film, Linked)]);
        h.Opened(Film, byViewer: true); // only the entry through the link is listed so far

        Assert.Equal(HistoryEditResult.Done, h.Remove(Linked));

        WriteEverything(h, Film);
        WriteEverything(h, Linked);
        Assert.Empty(New().All());
    }

    [Fact]
    public void AnEntryThroughALink_NamesTheRealPathToo()
    {
        var h = New();
        h.Record(Linked, 100, 6000);
        h.AlsoKnownAs([(Film, Linked)]);
        Assert.Equal([Linked, Film], h.NamesOf(Linked));
        Assert.Equal([Film], h.NamesOf(Film));
    }

    [Fact]
    public void WhatDidNotPlayWhenItWasRemoved_IsKeptWhenTheQueueComesToIt()
    {
        Seed();
        var h = New();
        h.Opened(Film, byViewer: true);
        h.Remove(Other);
        h.Opened(Other, byViewer: false);
        h.Record(Other, 10, 6000);
        Assert.Equal(10, New().Get(Other)!.Position);
    }

    [Fact]
    public async Task RemovingMissingFiles_AlsoHoldsForWhatPlays()
    {
        var h = new HistoryService(JsonPath, new MissingFiles(_ => FileAvailability.Missing));
        h.Opened(Film, byViewer: true);
        h.Record(Film, 100, 6000);
        Assert.Equal(HistoryEditResult.Done, await h.RemoveMissingAsync([Film]));
        WriteEverything(h, Film);
        Assert.Empty(h.All());
    }

    [Fact]
    public async Task RemovingMissingFiles_HoldsOnlyForTheOneThatPlays()
    {
        Seed();
        var h = new HistoryService(JsonPath, new MissingFiles(_ => FileAvailability.Missing));
        h.Opened(Film, byViewer: true);
        Assert.Equal(HistoryEditResult.Done, await h.RemoveMissingAsync([Film, Other]));

        h.Record(Film, 100, 6000);
        h.Opened(Other, byViewer: false); // its drive is back, and the queue comes to it
        h.Record(Other, 10, 6000);
        Assert.Equal(Other, New().All().Single().Path);
    }

    [Fact]
    public void TheYouTubeLists_AreToldOnlyOfWhatHistoryKeeps()
    {
        const string opened = "https://youtu.be/abcdefghijk";
        var h = New();
        h.Opened(opened, byViewer: true);
        h.Record(opened, 700, 3600);
        Assert.True(h.Records(Video));
        h.Remove(Video);
        Assert.False(h.Records(Video));
        h.Opened(opened, byViewer: false);
        Assert.False(h.Records(Video));
        h.Opened(opened, byViewer: true);
        Assert.True(h.Records(Video));
        h.Clear();
        Assert.False(h.Records(Video));
        h.Opened(opened, byViewer: true);
        h.Private = true;
        Assert.False(h.Records(Video));
    }

    [Fact]
    public void APictureThatComesLate_DoesNotBringARemovedEntryBack()
    {
        Seed();
        var h = New();
        h.Remove(Film); // it does not play
        h.SetPoster(Film, "poster.png");
        Assert.Null(h.Get(Film));
    }

    // ---- a write that fails ----

    [Fact]
    public void ARemovalThatCannotBeSaved_ChangesNothingAndSaysSo()
    {
        Seed();
        var h = New();
        h.Opened(Film, byViewer: true);
        int told = 0;
        h.Removed += _ => told++;
        h.Cleared += () => told++;
        h.Changed += () => told++;
        BlockSaving();

        Assert.Equal(HistoryEditResult.NotSaved, h.Remove(Film));
        Assert.Null(h.Clear());
        Assert.False(h.RemoveBookmark(Film, 30));
        Assert.False(h.RemoveUserChapter(Film, 40));

        Assert.Equal(0, told);
        Assert.Equal(2, h.All().Count);
        Assert.Equal(new[] { 30.0 }, h.GetBookmarks(Film));
        Assert.Single(h.GetUserChapters(Film));
        AllowSaving();
        h.Record(Film, 3100, 6000); // it was not removed, so it goes on being written down
        Assert.Equal(3100, New().Get(Film)!.Position);
        Assert.True(h.RemoveBookmark(Film, 30));
        Assert.Equal(HistoryEditResult.Done, h.Remove(Film));
        Assert.Equal(Other, New().All().Single().Path);
    }

    // ---- pictures ----

    private string Picture(string name)
    {
        Directory.CreateDirectory(Posters);
        string file = Path.Combine(Posters, name);
        File.WriteAllText(file, "x");
        return file;
    }

    [Fact]
    public void ThePicturesOfRemovedEntries_AreDeleted_AndNothingElseIs()
    {
        string film = Picture(PosterFiles.NameFor(Film) + ".png"), other = Picture(PosterFiles.NameFor(Other) + ".png"),
            video = Picture(PosterFiles.NameFor(Video) + ".jpg"),
            cutOff = Picture(PosterFiles.NameFor(Video) + $".jpg.{Guid.NewGuid():N}.tmp"),
            moved = Picture(PosterFiles.NameFor(@"C:\before\it\moved.mkv") + ".png"),
            foreign = Picture("holiday.png"), nearly = Picture(PosterFiles.NameFor(Film) + ".txt"),
            cover = Path.Combine(_dir, PosterFiles.NameFor("cover") + ".png");
        File.WriteAllText(cover, "x"); // beside a film, and even named like ours
        Seed(h =>
        {
            h.SetPoster(Film, film);
            h.SetPoster(Other, moved); // its own picture is not named: it was made in a private session
            h.Record(Video, 700, 3600);
            h.SetPoster(Video, cover);
        });

        var h = New();
        BlockSaving();
        h.Remove(Film);
        Assert.True(File.Exists(film)); // the entry is still there
        AllowSaving();

        h.Remove(Film);
        Assert.False(File.Exists(film));
        Assert.All(new[] { other, video, moved }, file => Assert.True(File.Exists(file)));
        h.Clear();
        Assert.All(new[] { other, video, cutOff, moved }, file => Assert.False(File.Exists(file)));
        Assert.All(new[] { foreign, nearly, cover }, file => Assert.True(File.Exists(file)));
    }

    [Fact]
    public void APictureMadeForAnEntryThatIsGone_IsDeleted()
    {
        var h = New();
        string late = Picture(PosterFiles.NameFor(Film) + ".png");
        h.SetPoster(Film, late);
        Assert.False(File.Exists(late));
    }

    // ---- what the pages say ----

    [Theory]
    [InlineData(0, "kept forever")]
    [InlineData(1, "keeping last 1 day")]
    [InlineData(90, "keeping last 90 days")]
    [InlineData(365, "keeping last 365 days")]
    public void TheRetentionShown_IsTheOneSet(int days, string label) => Assert.Equal(label, HistoryFormat.RetentionLabel(days));

    [Theory]
    [InlineData(false, 0, 0, "Not saved: the settings file can't be written right now. Nothing was removed")]
    [InlineData(true, 0, 0, "History kept forever")]
    [InlineData(true, 30, 0, "Retention updated")]
    [InlineData(true, 30, 1, "Removed 1 older item")]
    public void SettingsSay_WhatBecameOfTheChoice(bool saved, int days, int pruned, string label) =>
        Assert.Equal(label, HistoryFormat.RetentionChangeLabel(saved, days, pruned));

    [Fact]
    public void ThePages_SayWhatIsWrittenDown()
    {
        Assert.Equal("Recording history", HistoryFormat.RecordingLabel(isPrivate: false));
        Assert.Equal("Private mode", HistoryFormat.RecordingLabel(isPrivate: true));
        Assert.Equal("Private session — bookmark not saved", HistoryFormat.NotAddedLabel(true, true, true, "bookmark"));
        Assert.Equal("Removed from history — reopen the file to save bookmarks", HistoryFormat.NotAddedLabel(false, true, true, "bookmark"));
        Assert.Null(HistoryFormat.NotAddedLabel(false, false, false, "chapter"));
        Assert.Equal("Private session — chapter not renamed", HistoryFormat.NotRenamedLabel(true, true, true, "chapter"));
        Assert.Equal("Removed from history — reopen the file to rename chapters", HistoryFormat.NotRenamedLabel(false, true, true, "chapter"));
        Assert.Null(HistoryFormat.NotRenamedLabel(false, false, false, "chapter"));
        // The session is over, so it is not to blame by itself.
        Assert.Equal("Open since the private session — reopen the file to save bookmarks",
            HistoryFormat.NotAddedLabel(false, false, true, "bookmark"));
        Assert.Equal("Open since the private session — reopen the file to rename chapters",
            HistoryFormat.NotRenamedLabel(false, false, true, "chapter"));
    }
}
