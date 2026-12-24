using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>Which item Home leads with, and whether its button plays, resumes or returns.</summary>
public sealed class HomeLeadTests : IDisposable
{
    private const string Film = @"C:\media\film.mkv";
    private readonly DirectoryInfo _folder = Directory.CreateTempSubdirectory("okplayer-home-");

    public void Dispose() => _folder.Delete(recursive: true);

    private static FileRecord Opened(string at, double position = 0, double duration = 0, bool finished = false)
        => new() { LastOpenedUtc = at, Position = position, Duration = duration, Finished = finished };

    private static HomeLead Lead(FileRecord record, string path = Film, bool resume = true, string? active = null)
        => HomeLead.For(path, record, "50m left", resume, active);

    /// <summary>What Home does: the listed history, newest first, and the action for the first item.</summary>
    private static HomeLead? LeadOf(HistoryService history)
        => HomeLead.ByRecency(history.Recents(30)).Select(x => Lead(x.Record, x.Path)).FirstOrDefault();

    private string File(string name)
    {
        string path = Path.Combine(_folder.FullName, name);
        System.IO.File.WriteAllText(path, "x");
        return path;
    }

    private HistoryService History(params (string Path, FileRecord Record)[] entries)
    {
        string file = Path.Combine(_folder.FullName, "history.json");
        System.IO.File.WriteAllText(file, System.Text.Json.JsonSerializer.Serialize(
            entries.ToDictionary(x => x.Path, x => x.Record)));
        return new HistoryService(file);
    }

    [Fact]
    public void Lead_IsTheLatestItem_WhateverItsSourceOrProgress()
    {
        string film = File("film.mkv"), clip = File("clip.mp4");
        const string stream = "https://example.org/watch";
        var resumable = Opened("2026-12-23T10:00:00.0000000Z", 3000, 6000);
        var finished = Opened("2026-12-23T11:00:00.0000000Z", 0, 90, finished: true);

        // A film that could be resumed does not outrank what was watched after it.
        var lead = LeadOf(History((film, resumable), (clip, finished)));
        Assert.Equal((clip, HomeAction.Play), (lead!.Path, lead.Action));

        lead = LeadOf(History((film, resumable), (clip, finished), (stream, Opened("2026-12-23T12:00:00.0000000Z"))));
        Assert.Equal((stream, HomeAction.Play), (lead!.Path, lead.Action));
    }

    [Fact]
    public void Lead_SkipsMissingFiles()
    {
        string film = File("film.mkv"), gone = Path.Combine(_folder.FullName, "gone.mkv");
        var history = History(
            (film, Opened("2026-12-23T10:00:00.0000000Z", 3000, 6000)),
            (gone, Opened("2026-12-23T11:00:00.0000000Z", 3000, 6000)));

        var lead = LeadOf(history);
        Assert.Equal((film, HomeAction.Resume), (lead!.Path, lead.Action));
        Assert.Equal(2, history.All().Count); // History still lists the missing one
    }

    [Fact]
    public void Lead_IsAbsent_WhenEveryFileIsMissing()
        => Assert.Null(LeadOf(History((Path.Combine(_folder.FullName, "gone.mkv"), Opened("2026-12-23T11:00:00Z")))));

    [Fact]
    public void ByRecency_ComparesTimes_NotText()
    {
        var order = HomeLead.ByRecency(new[]
        {
            ("unreadable", Opened("yesterday")),
            ("12:00 local, 10:00 UTC", Opened("2026-12-23T12:00:00+02:00")),
            ("whole second", Opened("2026-12-23T11:00:00Z")),
            ("half a second later", Opened("2026-12-23T11:00:00.5000000Z")),
            ("never", Opened("")),
        }).Select(x => x.Path);
        Assert.Equal(new[] { "half a second later", "whole second", "12:00 local, 10:00 UTC", "unreadable", "never" }, order);
    }

    [Theory]
    [InlineData(300, 6000, false)]   // exactly 5%
    [InlineData(301, 6000, true)]
    [InlineData(5969, 6000, true)]
    [InlineData(5970, 6000, false)]  // exactly 30 seconds before the end
    [InlineData(20, 40, false)]      // a clip shorter than a minute has no middle to resume in
    [InlineData(500, 0, false)]      // unknown length
    [InlineData(0, 0, false)]
    [InlineData(double.NaN, 6000, false)]
    [InlineData(500, double.PositiveInfinity, false)]
    public void Resume_IsOffered_ExactlyWhereOpeningResumes(double position, double duration, bool resumes)
    {
        Assert.Equal(resumes, HomeLead.IsResumable(Film, position, duration));
        var lead = Lead(Opened("2026-12-23T10:00:00Z", position, duration));
        Assert.Equal(resumes ? HomeAction.Resume : HomeAction.Play, lead.Action);
        Assert.Equal(resumes ? "Resume" : "Play", lead.Button);
        Assert.Equal(resumes, lead.ShowsProgress);
        Assert.Equal(resumes ? "50m left" : "", lead.State);
    }

    private sealed record OpeningCase(string Path, double Position, double Duration, bool Resumes);

    private static string SharedCases()
    {
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            string file = Path.Combine(dir.FullName, "rust", "crates", "okp-core", "tests", "fixtures", "resume_opening.json");
            if (System.IO.File.Exists(file))
                return System.IO.File.ReadAllText(file);
        }
        throw new FileNotFoundException("resume_opening.json not found above the test output directory");
    }

    /// <summary>The cases the shared core is held to as well (recents_shelf.rs).</summary>
    [Fact]
    public void HomeHistoryAndThePlayer_AgreeOnTheSharedOpeningCases()
    {
        var cases = System.Text.Json.JsonSerializer.Deserialize<OpeningCase[]>(SharedCases(),
            new System.Text.Json.JsonSerializerOptions(System.Text.Json.JsonSerializerDefaults.Web))!;
        Assert.NotEmpty(cases);
        Assert.All(cases, x =>
        {
            Assert.Equal(x.Resumes, HomeLead.IsResumable(x.Path, x.Position, x.Duration));
            Assert.Equal(x.Resumes ? HomeAction.Resume : HomeAction.Play,
                Lead(Opened("2026-12-23T10:00:00Z", x.Position, x.Duration), x.Path).Action);
            Assert.Equal(x.Resumes ? HistoryStateKind.Progress : HistoryStateKind.Barely,
                HistoryFormat.DeriveState(x.Path, x.Position, x.Duration, finished: false).Kind);
        });
    }

    [Fact]
    public void FinishedItem_Plays_EvenWithAPosition()
    {
        var lead = Lead(Opened("2026-12-23T10:00:00Z", 3000, 6000, finished: true));
        Assert.Equal((HomeAction.Play, "Finished", "Recently played"), (lead.Action, lead.State, lead.Eyebrow));
    }

    [Fact]
    public void ResumeTurnedOff_Plays()
        => Assert.Equal(HomeAction.Play, Lead(Opened("2026-12-23T10:00:00Z", 3000, 6000), resume: false).Action);

    [Theory]
    [InlineData(@"C:\media\film.mkv", "Continue watching")]
    [InlineData(@"C:\media\song.flac", "Continue listening")]
    public void Eyebrow_NamesWatchingOrListening(string path, string expected)
        => Assert.Equal(expected, Lead(Opened("2026-12-23T10:00:00Z", 3000, 6000), path).Eyebrow);

    [Fact]
    public void LoadedItem_IsReturnedTo_NotOpenedAgain()
    {
        var record = Opened("2026-12-23T10:00:00Z", 3000, 6000);
        var lead = Lead(record, active: @"c:\MEDIA\film.mkv");
        Assert.Equal((HomeAction.ReturnToVideo, "Return to video", ""), (lead.Action, lead.Button, lead.State));
        Assert.False(lead.ShowsProgress); // the saved position is already behind the playing one
        Assert.Equal(HomeAction.Resume, Lead(record, active: @"C:\media\other.mkv").Action);
    }

    [Fact]
    public void LoadedMusic_ReturnsToNowPlaying()
        => Assert.Equal("Open Now Playing", HomeLead.ReturnLabel(@"C:\media\song.flac"));

    [Theory]
    [InlineData(@"C:\a.mkv", @"c:\A.MKV", true)]
    [InlineData("https://example.org/v?id=aB", "https://example.org/v?id=ab", false)] // another video
    [InlineData("https://example.org/v?id=aB", "https://example.org/v?id=aB", true)]
    [InlineData(@"C:\a.mkv", null, false)]
    public void SameMedia_IgnoresCaseInPathsOnly(string path, string? other, bool same)
        => Assert.Equal(same, HomeLead.IsSameMedia(path, other));

    [Theory]
    [InlineData(Film, null, true)]
    [InlineData(@"C:\media\song.flac", null, true)]
    [InlineData(Film, @"c:\MEDIA\film.mkv", true)]            // the loaded film, by its own engine
    [InlineData(@"C:\media\other.mkv", Film, false)]        // would need a second engine
    [InlineData(@"C:\media\song.flac", @"C:\media\song.flac", false)]
    public void WhileMediaIsLoaded_OnlyThatFilmGetsAPicture(string path, string? loaded, bool can)
        => Assert.Equal(can, HomeLead.CanMakePicture(path, loaded));
}
