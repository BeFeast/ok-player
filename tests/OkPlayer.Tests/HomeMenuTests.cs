using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The menu of the cards on Home, what the viewer is told after a removal, and where the focus goes.</summary>
public sealed class HomeMenuTests
{
    private const string Film = @"C:\media\film.mkv";
    private const string Song = @"C:\media\song.flac";
    private const string Video = "https://www.youtube.com/watch?v=aB3dE5gH7jK";

    private static readonly FileRecord Halfway = new() { Position = 3000, Duration = 6000 };

    private static IReadOnlyList<HomeMenuItem> Menu(string path = Film, FileRecord? record = null, bool resume = true,
        string? active = null, ParkedLane? parked = null)
        => HomeMenu.For(path, record ?? Halfway, resume, active, parked);

    private static string FirstOf(IReadOnlyList<HomeMenuItem> menu)
    {
        Assert.Equal(HomeMenuAction.Open, menu[0].Action);
        return menu[0].Text;
    }

    [Fact]
    public void File_HasFiveItems_InThreeGroups()
        => Assert.Equal(new HomeMenuItem[]
        {
            new(HomeMenuAction.Open, "Resume"),
            new(HomeMenuAction.PlayFromStart, "Play from start"),
            new(HomeMenuAction.PlayNext, "Play Next"),
            new(HomeMenuAction.ShowInHistory, "Show in History", BeginsGroup: true),
            new(HomeMenuAction.Remove, "Remove from history", BeginsGroup: true),
        }, Menu());

    [Fact]
    public void OnlineVideo_CanBeSavedToo()
        => Assert.Equal(new HomeMenuItem[]
        {
            new(HomeMenuAction.Open, "Resume"),
            new(HomeMenuAction.PlayFromStart, "Play from start"),
            new(HomeMenuAction.PlayNext, "Play Next"),
            new(HomeMenuAction.SaveVideo, "Save Video\u2026", BeginsGroup: true),
            new(HomeMenuAction.ShowInHistory, "Show in History"),
            new(HomeMenuAction.Remove, "Remove from history", BeginsGroup: true),
        }, Menu(Video));

    [Fact]
    public void FirstItem_Plays_WhereThereIsNothingToResume()
    {
        Assert.Equal("Play", FirstOf(Menu(record: new() { Position = 100, Duration = 6000 }))); // the opening
        Assert.Equal("Play", FirstOf(Menu(record: new() { Position = 3000, Duration = 6000, Finished = true })));
        Assert.Equal("Play", FirstOf(Menu(resume: false)));
    }

    [Fact]
    public void LoadedItem_IsReturnedTo_InTheWordsOfTheLargeCard()
    {
        Assert.Equal("Return to video", FirstOf(Menu(active: @"c:\MEDIA\film.mkv")));
        Assert.Equal("Open Now Playing", FirstOf(Menu(Song, active: Song)));
        Assert.Equal("Resume", FirstOf(Menu(active: Song)));
    }

    [Fact]
    public void ParkedItem_IsReturnedTo_InTheWordsOfTheBar()
    {
        Assert.Equal("Return to video", FirstOf(Menu(active: Song, parked: new(MediaLane.Video, Film, null))));
        Assert.Equal("Return to Now Playing", FirstOf(Menu(Song, active: Film, parked: new(MediaLane.Music, Song, null))));
        Assert.Equal("Resume", FirstOf(Menu(active: Song, parked: new(MediaLane.Video, @"C:\media\other.mkv", null))));
    }

    [Fact]
    public void ItemThatIsLoadedAndParked_GoesToTheLoadedOne() // as a click on the card does
        => Assert.Equal("Open Now Playing", FirstOf(Menu(Song, active: Song, parked: new(MediaLane.Music, Song, null))));

    [Theory]
    [InlineData("a", "b")] // the next one becomes the large card
    [InlineData("b", "c")]
    [InlineData("d", "c")] // the last one: the one before it
    public void AfterARemoval_TheNeighbourGetsTheFocus(string removed, string expected)
    {
        string[] before = ["a", "b", "c", "d"];
        Assert.Equal(expected, HomeMenu.NeighbourOf(removed, before, before.Where(path => path != removed).ToList()));
    }

    [Fact]
    public void Neighbour_IsOneThatIsStillThere()
    {
        string[] before = ["a", "b", "c", "d"];
        Assert.Equal("d", HomeMenu.NeighbourOf("b", before, ["a", "d"]));       // "c" went as well
        Assert.Equal("a", HomeMenu.NeighbourOf("c", before, ["a"]));
        Assert.Equal("new", HomeMenu.NeighbourOf("a", before, ["new"]));
        Assert.Null(HomeMenu.NeighbourOf("a", ["a"], []));
    }

    [Fact]
    public void Removal_ThatWasNotSaved_IsToldWithItsReason()
    {
        Assert.Equal("Removed from history", HistoryFormat.RemovalLabel(HistoryEditResult.Done));
        Assert.Equal("Removed from history", HistoryFormat.RemovalLabel(HistoryEditResult.Unchanged)); // gone already
        Assert.Equal("Not removed: the history could not be saved. Try again",
            HistoryFormat.RemovalLabel(HistoryEditResult.NotSaved));
    }
}
