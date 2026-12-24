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

    private static readonly TrashFacts Fine = new(Size: Gigabyte, BinRoom: 50 * Gigabyte);

    private readonly string _dir = Directory.CreateTempSubdirectory("okplayer-trash-").FullName;
    private readonly List<string> _steps = new();
    private readonly HistoryService _history;
    private readonly Bin _bin;
    private bool _playing, _answer = true;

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

        public TrashFacts Look(string path) => Looks.Count > 1 ? Looks.Dequeue() : Looks.Peek();

        public RecycleResult Recycle(string path)
        {
            steps.Add("recycle");
            Recycled.Add(path);
            return Result;
        }
    }

    private Task<TrashOutcome> Move(string path = Film) => new HistoryTrash(
        _bin,
        entry => { _steps.Add("forget"); return _history.Remove(entry); },
        _ => { if (_playing) _steps.Add("close"); return _playing; },
        () => { _steps.Add("wait"); return Task.CompletedTask; })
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
        Assert.Equal(new[] { "ask", "recycle", "forget" }, _steps);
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
    public async Task APlayingFile_IsClosedBeforeItIsMoved_AndGivenAMomentToBeLetGo()
    {
        _playing = true;
        TrashFacts busy = Fine with { InUse = true };
        Answers(busy, busy, busy, busy, Fine);

        TrashOutcome outcome = await Move();

        Assert.Equal(new[] { "ask", "close", "wait", "wait", "recycle", "forget" }, _steps);
        Assert.Equal((TrashEnd.Moved, true), (outcome.End, outcome.Closed));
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

    [Fact]
    public async Task AFileThatChangesWhileItIsLetGo_IsLookedAtOnceMore()
    {
        _playing = true;
        Answers(Fine, Fine, Fine with { InUse = true }, Fine with { IsLink = true });

        TrashOutcome outcome = await Move();

        Assert.Equal(new TrashOutcome(TrashEnd.Refused, TrashProblem.Link, Closed: true), outcome);
        Assert.Empty(_bin.Recycled);
        Assert.EndsWith("Playback was closed", HistoryTrash.Say(outcome, "film.mkv"));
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
    public void AQueue_LosesTheFile_ButNotTheOneThatPlays()
    {
        var queue = new Playlist(new[] { Film, Other, Film.ToUpperInvariant(), @"C:\media\third.mkv" }, Other, sort: false);
        Assert.True(queue.RemoveMedia(Film));
        Assert.Equal(new[] { Other, @"C:\media\third.mkv" }, queue.Items);
        Assert.Equal(Other, queue.Current);
        Assert.False(queue.RemoveMedia(Other));
    }
}
