using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>"Move to Trash" in History: the order of its steps, and every way it can end.</summary>
public sealed class HistoryTrashTests : IDisposable
{
    private const string Film = @"C:\media\film.mkv";
    private const string Other = @"C:\media\other.mkv";
    private const string Video = "https://www.youtube.com/watch?v=abcdefghijk";
    private const long Gigabyte = 1L << 30;

    private static readonly FileIdentity FilmFile = new(1, 7, 0);
    private static readonly TrashFacts Fine = new(Size: Gigabyte, BinRoom: 50 * Gigabyte, File: FilmFile);

    private readonly string _dir = Directory.CreateTempSubdirectory("okplayer-trash-").FullName;
    private readonly List<string> _steps = new();
    private readonly HistoryService _history;
    private readonly Bin _bin;
    private readonly List<Exception> _failures = new();
    private bool _playing, _answer = true, _comesBack = true;
    private Action _onForget = () => { }, _onDrop = () => { };

    public HistoryTrashTests()
    {
        _history = new HistoryService(JsonPath);
        _history.Record(Film, 3000, 6000);
        _history.Record(Other, 100, 6000);
        _bin = new Bin(_steps);
    }

    public void Dispose() => Directory.Delete(_dir, recursive: true);

    private string JsonPath => Path.Combine(_dir, "history.json");

    /// <summary>The Recycle Bin of a test. Each look takes the next answer, and the last one stays.</summary>
    private sealed class Bin(List<string> steps) : IRecycleBin
    {
        public Queue<TrashFacts> Looks { get; } = new([Fine]);
        public RecycleResult Result { get; set; } = RecycleResult.InBin;
        public List<string> Recycled { get; } = new();
        public int Looked { get; private set; }
        public Action OnRecycle { get; set; } = () => { };

        public TrashFacts Look(string path)
        {
            Looked++;
            return Looks.Count > 1 ? Looks.Dequeue() : Looks.Peek();
        }

        public RecycleResult Recycle(string path, FileIdentity? expected)
        {
            steps.Add("recycle");
            Recycled.Add(path);
            Assert.Equal(FilmFile, expected); // the one the viewer was asked about
            OnRecycle();
            return Result;
        }
    }

    private Task<TrashOutcome> Move(string path = Film) => new HistoryTrash(
        _bin,
        entry => { _steps.Add("forget"); HistoryEditResult result = _history.Remove(entry); _onForget(); return result; },
        _ =>
        {
            if (!_playing)
                return null;
            _steps.Add("close");
            _playing = false;
            return () => { _steps.Add("bring back"); return _playing = _comesBack; };
        },
        _ => { _steps.Add("drop"); _onDrop(); },
        _failures.Add,
        () => { _steps.Add("wait"); return Task.CompletedTask; },
        () => _steps.Add("over"))
        .MoveAsync(path, () => { _steps.Add("ask"); return Task.FromResult(_answer); });

    private void Answers(params TrashFacts[] looks)
    {
        _bin.Looks.Clear();
        foreach (TrashFacts look in looks)
            _bin.Looks.Enqueue(look);
    }

    private void AssertHistoryUntouched()
    {
        Assert.Equal(3000, new HistoryService(JsonPath).Get(Film)?.Position);
        Assert.Equal(2, _history.All().Count);
    }

    [Fact]
    public async Task Success_AsksThenRecyclesThenForgets_AndTouchesNothingElse()
    {
        TrashOutcome outcome = await Move();

        Assert.Equal(new TrashOutcome(TrashEnd.Moved, Forgotten: true), outcome);
        Assert.Equal(new[] { "ask", "recycle", "drop", "forget", "over" }, _steps);
        Assert.Equal(new[] { Film }, _bin.Recycled);
        Assert.Equal(new[] { Other }, new HistoryService(JsonPath).All().Select(entry => entry.Path));
        Assert.Equal("Moved to Trash and removed from history", HistoryTrash.Say(outcome, "film.mkv"));
    }

    [Fact]
    public async Task Cancel_ChangesNothing_AndSaysNothing()
    {
        _answer = false;
        _playing = true;

        TrashOutcome outcome = await Move();

        Assert.Equal(new[] { "ask" }, _steps);
        Assert.Null(HistoryTrash.Say(outcome, "film.mkv"));
        AssertHistoryUntouched();
    }

    [Fact]
    public async Task APlayingFile_IsMovedFirst_AndThenClosedAndForgotten()
    {
        _playing = true;

        TrashOutcome outcome = await Move();

        Assert.Equal(new[] { "ask", "recycle", "close", "drop", "forget", "over" }, _steps);
        Assert.Equal(new TrashOutcome(TrashEnd.Moved, Closed: true, Forgotten: true), outcome);
    }

    /// <summary>An episode that was watched goes while the next one plays.</summary>
    [Fact]
    public async Task TheQueueItLeaves_IsStillKeptForTheNextStart()
    {
        var queue = new Playlist([Film, Other], Other, sort: false);
        bool? withheld = null;
        _onDrop = () => queue.RemoveMedia(Film);
        _history.Removed += paths => withheld = OkPlayer.Core.Ffi.QueueResume.MayHold(queue, paths);

        await Move();

        Assert.False(withheld);
        Assert.Equal(new[] { Other }, queue.Items);
    }

    [Fact]
    public async Task APlayingFileInUse_IsClosedBeforeItIsMoved_AndGivenAMomentToBeLetGo()
    {
        _playing = true;
        TrashFacts busy = Fine with { InUse = true };
        Answers(busy, busy, busy, busy, Fine);

        TrashOutcome outcome = await Move();

        Assert.Equal(new[] { "ask", "close", "wait", "wait", "recycle", "drop", "forget", "over" }, _steps);
        Assert.Equal((TrashEnd.Moved, true), (outcome.End, outcome.Closed));
    }

    [Fact]
    public async Task AFilmOpenedAgainWhileItIsMoved_IsClosedOnceMore()
    {
        _playing = true;
        Answers(Fine with { InUse = true }, Fine with { InUse = true }, Fine);
        _bin.OnRecycle = () => _playing = true;

        TrashOutcome outcome = await Move();

        Assert.Equal(new[] { "ask", "close", "recycle", "close", "drop", "forget", "over" }, _steps);
        Assert.Equal((TrashEnd.Moved, true, false), (outcome.End, outcome.Closed, _playing));
    }

    [Fact]
    public async Task AFileThatStaysInUse_IsGivenUp_AndStays()
    {
        Answers(Fine with { InUse = true });

        TrashOutcome outcome = await Move();

        Assert.Equal((TrashEnd.Refused, TrashProblem.InUse), (outcome.End, outcome.Problem));
        Assert.Empty(_bin.Recycled);
        AssertHistoryUntouched();
    }

    public static TheoryData<TrashProblem, TrashFacts> WouldBeLost => new()
    {
        { TrashProblem.NotThere, Fine with { Exists = false } },
        { TrashProblem.Link, Fine with { IsLink = true } },
        { TrashProblem.OnlineOnly, Fine with { IsOnlineOnly = true } },
        { TrashProblem.Network, Fine with { Drive = DriveType.Network } },
        { TrashProblem.Removable, Fine with { Drive = DriveType.Removable } },
        { TrashProblem.Removable, Fine with { Drive = DriveType.CDRom } },
        { TrashProblem.Removable, Fine with { Drive = DriveType.Unknown } },
        { TrashProblem.BinOff, Fine with { BinRoom = null } },
        { TrashProblem.TooBig, Fine with { Size = 50 * Gigabyte + 1 } },
        { TrashProblem.NoAccess, Fine with { AccessDenied = true } },
        { TrashProblem.Unclear, Fine with { IsUnclear = true } },
        { TrashProblem.OddName, Fine with { HasOddName = true } },
    };

    [Theory]
    [MemberData(nameof(WouldBeLost))]
    public async Task AFileThatCannotBeRecovered_IsRefusedBeforeTheQuestion(TrashProblem problem, TrashFacts facts)
    {
        _playing = true;
        Answers(facts);

        TrashOutcome outcome = await Move();

        Assert.Equal(new TrashOutcome(TrashEnd.Refused, problem), outcome);
        Assert.Empty(_steps);
        AssertHistoryUntouched();
    }

    [Fact]
    public async Task ABinSwitchedOffDuringTheQuestion_IsNoticed_WhileThePlaybackGoesOn()
    {
        _playing = true;
        Answers(Fine, Fine with { BinRoom = null });

        TrashOutcome outcome = await Move();

        Assert.Equal(TrashProblem.BinOff, outcome.Problem);
        Assert.Equal(new[] { "ask" }, _steps);
    }

    public static TheoryData<TrashProblem, TrashFacts> NoLongerTheFilm => new()
    {
        { TrashProblem.Link, Fine with { IsLink = true } },
        { TrashProblem.Replaced, Fine with { File = new FileIdentity(1, 8, 0) } },
        { TrashProblem.NotThere, Fine with { Exists = false } },
    };

    [Theory]
    [MemberData(nameof(NoLongerTheFilm))]
    public async Task WhatTookThePlaceOfTheFilmWhileItWasLetGo_IsNeitherMovedNorOpened(TrashProblem problem, TrashFacts facts)
    {
        _playing = true;
        TrashFacts busy = Fine with { InUse = true };
        Answers(Fine, busy, busy, facts);

        TrashOutcome outcome = await Move();

        Assert.Equal(new TrashOutcome(TrashEnd.Refused, problem, Closed: true), outcome);
        Assert.Equal(new[] { "ask", "close", "wait" }, _steps);
        Assert.EndsWith("Playback was closed", HistoryTrash.Say(outcome, "film.mkv"));
    }

    [Fact]
    public async Task AFilmThatOutgrowsTheBinWhileItIsLetGo_IsBroughtBack()
    {
        _playing = true;
        TrashFacts busy = Fine with { InUse = true };
        Answers(Fine, busy, busy, Fine with { Size = 60 * Gigabyte });

        TrashOutcome outcome = await Move();

        Assert.Equal(new TrashOutcome(TrashEnd.Refused, TrashProblem.TooBig, Closed: true, BroughtBack: true), outcome);
        Assert.Equal(new[] { "ask", "close", "wait", "bring back" }, _steps);
        Assert.EndsWith("Playback is paused", HistoryTrash.Say(outcome, "film.mkv"));
    }

    [Fact]
    public async Task WindowsRefuses_AndHistoryIsAsItWas()
    {
        _bin.Result = RecycleResult.NotMoved;

        TrashOutcome outcome = await Move();

        Assert.Equal(new TrashOutcome(TrashEnd.Refused, TrashProblem.Failed), outcome);
        Assert.DoesNotContain("forget", _steps);
        AssertHistoryUntouched();
    }

    [Fact]
    public async Task ARefusalAfterTheFilmWasClosed_BringsItBack_OrSaysThatItIsClosed()
    {
        _playing = true;
        Answers(Fine with { InUse = true });

        TrashOutcome outcome = await Move();
        Assert.Equal(new TrashOutcome(TrashEnd.Refused, TrashProblem.InUse, Closed: true, BroughtBack: true), outcome);
        Assert.Equal("bring back", _steps[^1]);

        _comesBack = false;
        outcome = await Move();
        Assert.EndsWith("Playback was closed", HistoryTrash.Say(outcome, "film.mkv"));
        AssertHistoryUntouched();
    }

    [Fact]
    public async Task ARefusalByWindows_LeavesThePlaybackAlone_AndSaysWhy()
    {
        _playing = true;
        _bin.Result = RecycleResult.NotMoved;
        Answers(Fine, Fine, Fine with { Size = 60 * Gigabyte }); // it grew, and the last look before the move saw it

        TrashOutcome outcome = await Move();

        Assert.Equal(new TrashOutcome(TrashEnd.Refused, TrashProblem.TooBig), outcome);
        Assert.Equal(new[] { "ask", "recycle" }, _steps);
        AssertHistoryUntouched();
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task AnotherFileInItsPlace_IsRefused_BeforeThePlaybackIsClosed(bool inUse)
    {
        _playing = true;
        Answers(Fine, Fine with { File = new FileIdentity(1, 8, 0), InUse = inUse });

        TrashOutcome outcome = await Move();

        Assert.Equal(new TrashOutcome(TrashEnd.Refused, TrashProblem.Replaced), outcome);
        Assert.Equal(new[] { "ask" }, _steps);
        AssertHistoryUntouched();
    }

    [Theory]
    [InlineData("film.mkv", TrashProblem.NotFullPath)]
    [InlineData("C:film.mkv", TrashProblem.NotFullPath)]
    [InlineData(@"\film.mkv", TrashProblem.NotFullPath)]
    [InlineData(@"C:\media\film.mkv.", TrashProblem.OddName)]
    public async Task APathThatMayMeanAnotherFile_IsRefusedWithoutALookAtTheDisk(string path, TrashProblem problem)
    {
        TrashOutcome outcome = await Move(path);

        Assert.Equal(new TrashOutcome(TrashEnd.Refused, problem), outcome);
        Assert.Equal(0, _bin.Looked);
        Assert.Empty(_steps);
    }

    [Fact]
    public async Task ADiskThatThrows_IsARefusal()
    {
        var trash = new HistoryTrash(new BrokenBin(), _history.Remove, _ => null, log: _failures.Add);
        TrashOutcome outcome = await trash.MoveAsync(Film, () => Task.FromResult(true));
        Assert.Equal(new TrashOutcome(TrashEnd.Refused, TrashProblem.Unclear), outcome);
        Assert.Single(_failures);
    }

    private sealed class BrokenBin : IRecycleBin
    {
        public TrashFacts Look(string path) => throw new IOException("no answer");
        public RecycleResult Recycle(string path, FileIdentity? expected) => throw new IOException("no answer");
    }

    [Fact]
    public async Task AFileInTheBin_IsReportedSo_WhateverFailsAfterwards()
    {
        _onForget = () => throw new InvalidOperationException("a listener of History");
        _onDrop = () => throw new InvalidOperationException("the queue");

        TrashOutcome outcome = await Move();

        Assert.Equal(TrashEnd.MovedHistoryNotSaved, outcome.End);
        Assert.Contains("is in Trash", HistoryTrash.Say(outcome, "film.mkv"));
        Assert.Equal(2, _failures.Count);
        Assert.Contains("drop", _steps);
        Assert.Equal("over", _steps[^1]);
    }

    [Theory]
    [InlineData(RecycleResult.Gone, TrashEnd.Refused, TrashProblem.NotThere)]
    [InlineData(RecycleResult.Unconfirmed, TrashEnd.Unconfirmed, null)]
    [InlineData(RecycleResult.Unchecked, TrashEnd.Unchecked, null)]
    public async Task AFileThatWentAway_IsNotCalledUnmovedNorMoved(RecycleResult result, TrashEnd end, TrashProblem? problem)
    {
        _bin.Result = result;
        TrashOutcome outcome = await Move();
        Assert.Equal(new TrashOutcome(end, problem), outcome);
        AssertHistoryUntouched();
    }

    [Theory]
    [InlineData(true, true, false, RecycleResult.InBin)]
    [InlineData(true, true, null, RecycleResult.InBin)]
    [InlineData(false, false, null, RecycleResult.NotMoved)]
    [InlineData(false, true, true, RecycleResult.NotMoved)]
    [InlineData(false, true, false, RecycleResult.Unconfirmed)]
    [InlineData(false, true, null, RecycleResult.Unchecked)]
    public void WhatIsKnownAfterwards(bool inBin, bool handedOver, bool? stillThere, RecycleResult expected) =>
        Assert.Equal(expected, RecycleResults.After(inBin, handedOver, stillThere));

    [Fact]
    public void ResultsThatHaveToBeRead_StayLonger()
    {
        foreach (TrashEnd end in Enum.GetValues<TrashEnd>())
            Assert.Equal(end is TrashEnd.MovedHistoryNotSaved or TrashEnd.Unconfirmed or TrashEnd.Unchecked ? 7 : null,
                HistoryTrash.ToastTime(new TrashOutcome(end))?.TotalSeconds);
    }

    [Fact]
    public void TheQuestion_NamesTheFolder_AndAllThatIsForgotten()
    {
        var (title, body) = HistoryTrash.Question(@"D:\Films\Classics\1954\seven.mkv");
        Assert.Contains("\u201Cseven.mkv\u201D", title);
        Assert.StartsWith("In D:\\Films\\Classics\\1954\n", body);
        Assert.Contains("position", body);
        Assert.Contains("bookmarks", body);
        Assert.Contains("chapters", body);
    }

    public static TheoryData<bool, TrashFacts> LastLooks => new()
    {
        { true, Fine },
        { true, Fine with { InUse = true } }, // maybe by the shell itself
        { false, Fine with { Size = 50 * Gigabyte + 1 } },
        { false, Fine with { BinRoom = null } },
        { false, Fine with { IsUnclear = true } },
        { false, Fine with { Exists = false } },
        { false, Fine with { File = new FileIdentity(2, 7, 0) } },
        { false, Fine with { File = null } },
    };

    [Theory]
    [MemberData(nameof(LastLooks))]
    public void TheLastLook_LetsOnlyTheSameFileGo_WhenTheBinTakesIt(bool goes, TrashFacts facts)
    {
        Assert.Equal(goes, HistoryTrash.MayStillGo(facts, FilmFile));
        Assert.False(HistoryTrash.MayStillGo(facts with { File = null }, null));
    }

    [Fact]
    public async Task AFileGoneWithoutAPlaceInTheBin_IsNotCalledMoved()
    {
        _bin.Result = RecycleResult.Unconfirmed;

        TrashOutcome outcome = await Move();

        Assert.Equal(TrashEnd.Unconfirmed, outcome.End);
        Assert.Contains("did not confirm", HistoryTrash.Say(outcome, "film.mkv"));
        AssertHistoryUntouched();
    }

    [Fact]
    public async Task HistoryThatCannotBeSaved_IsReportedAsAPartialResult()
    {
        Directory.CreateDirectory(ViewerFile.Staged(JsonPath)); // nothing can be written

        TrashOutcome outcome = await Move();

        Assert.Equal(TrashEnd.MovedHistoryNotSaved, outcome.End);
        Assert.Equal(new[] { Film }, _bin.Recycled);
        Assert.Contains("history could not be saved", HistoryTrash.Say(outcome, "film.mkv"));
        AssertHistoryUntouched();
    }

    [Fact]
    public async Task AnEntryRemovedMeanwhile_IsNotClaimed()
    {
        _history.Remove(Film);

        TrashOutcome outcome = await Move();

        Assert.Equal(new TrashOutcome(TrashEnd.Moved), outcome);
        Assert.Equal("Moved to Trash", HistoryTrash.Say(outcome, "film.mkv"));
    }

    [Fact]
    public async Task AnAddress_NeverReachesTheBin()
    {
        TrashOutcome outcome = await Move(Video);

        Assert.Equal(TrashProblem.NotLocal, outcome.Problem);
        Assert.Empty(_steps);
    }

    [Fact]
    public void EveryRefusal_HasItsOwnReason()
    {
        var said = Enum.GetValues<TrashProblem>()
            .Select(problem => HistoryTrash.Say(new TrashOutcome(TrashEnd.Refused, problem), "film.mkv")).ToList();
        Assert.Equal(said.Count, said.Distinct().Count());
    }

    [Theory]
    [InlineData(false, 100L, null, 100L << 20)]        // as chosen for the drive
    [InlineData(false, 0L, null, 0L)]                  // takes nothing
    [InlineData(true, 100L, null, null)]               // "Don't move files to the Recycle Bin"
    [InlineData(false, null, null, 50 * Gigabyte)]     // nothing chosen yet
    [InlineData(false, 500_000L, 1, 10 * Gigabyte)]   // a policy allows less
    public void TheRoomInTheBin_FollowsTheSettingsOfWindows(bool off, long? megabytes, int? percent, long? expected) =>
        Assert.Equal(expected, RecycleBinRoom.Of(off, megabytes, percent, 1000 * Gigabyte));

    [Fact]
    public void TheStricterOfTwoPolicies_Counts()
    {
        Assert.Equal(10 * Gigabyte, RecycleBinRoom.From(null, 500_000, [null, 0], [30, 1], 1000 * Gigabyte));
        Assert.Equal(10 * Gigabyte, RecycleBinRoom.From(null, 500_000, [null, 0], [1, 30], 1000 * Gigabyte));
        Assert.Equal(50 * Gigabyte, RecycleBinRoom.From(0, null, [null, null], [null, null], 1000 * Gigabyte));
        Assert.Null(RecycleBinRoom.From(0, 100, [null, 1], [null, null], 1000 * Gigabyte));
        Assert.Null(RecycleBinRoom.From(1, 100, [null, null], [null, null], 1000 * Gigabyte));
    }

    [Fact]
    public void ASettingOfAnUnknownKind_MeansThatNothingIsKnown()
    {
        Assert.Null(RecycleBinRoom.From("0", 100, [null], [null], 1000 * Gigabyte));
        Assert.Null(RecycleBinRoom.From(null, 100L, [null], [null], 1000 * Gigabyte));
        Assert.Null(RecycleBinRoom.From(null, 100, [new byte[4]], [null], 1000 * Gigabyte));
        Assert.Null(RecycleBinRoom.From(null, 100, [null], ["5"], 1000 * Gigabyte));
        Assert.Null(RecycleBinRoom.From(null, 100, [null], [-1], 1000 * Gigabyte));
    }

    [Fact]
    public void AQueue_LosesTheFile_ButNotTheOneThatPlays()
    {
        var queue = new Playlist(new[] { Film, Other, Film.ToUpperInvariant(), @"C:\media\third.mkv" }, Other, sort: false);
        Assert.True(queue.RemoveMedia(Film));
        Assert.Equal(new[] { Other, @"C:\media\third.mkv" }, queue.Items);
        Assert.Equal(Other, queue.Current);
        Assert.False(queue.RemoveMedia(Other));
    }
}
