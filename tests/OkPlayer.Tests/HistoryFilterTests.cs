using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>What History lists for a filter and a search, and what it says when that is nothing.</summary>
public sealed class HistoryFilterTests
{
    private const string Film = @"D:\Films\Classics\Restored\1954\seven.mkv";
    private const string Song = @"D:\Sound\Night Harbour\Evening Transit\01 - Signals.FLAC";
    private const string NasSong = @"\\nas\sound\Tides\low.mp3";
    private const string Clip = "https://www.youtube.com/watch?v=abcdefghijk";
    private const string Gone = @"D:\Films\gone.mp4";

    private static HistoryEntry Entry(string path, string title, bool finished = false, bool missing = false)
        => new(path, title, HistoryFormat.FolderLabel(path), finished, missing);

    private static readonly HistoryEntry[] Entries =
    {
        Entry(Film, "Seven", finished: true),
        Entry(Song, "Signals"),
        Entry(NasSong, "Low", finished: true),
        Entry(Clip, "How tides work"),
        Entry(Gone, "Gone", missing: true),
    };

    private static string[] Listed(HistoryFilter filter, string query = "")
    {
        var selection = new HistorySelection { Filter = filter, Query = query };
        return Entries.Where(selection.Shows).Select(entry => entry.Path).ToArray();
    }

    [Fact]
    public void All_ListsEverything() => Assert.Equal(new[] { Film, Song, NasSong, Clip, Gone }, Listed(HistoryFilter.All));

    [Fact]
    public void Videos_AreAllThatIsNotSound_WithYouTube() =>
        Assert.Equal(new[] { Film, Clip, Gone }, Listed(HistoryFilter.Videos));

    [Fact]
    public void YouTube_ListsOnlyItsVideos() => Assert.Equal(new[] { Clip }, Listed(HistoryFilter.YouTube));

    [Fact]
    public void Audio_GoesByTheExtension_AlsoOnANetworkDrive() =>
        Assert.Equal(new[] { Song, NasSong }, Listed(HistoryFilter.Audio));

    [Fact]
    public void Finished_ListsVideoAndSoundPlayedToTheEnd() =>
        Assert.Equal(new[] { Film, NasSong }, Listed(HistoryFilter.Finished));

    [Fact]
    public void Missing_ListsOnlyFilesThatAreGone() => Assert.Equal(new[] { Gone }, Listed(HistoryFilter.Missing));

    [Theory]
    [InlineData("sEVEN", Film)]                    // the title
    [InlineData("restored › 1954", Film)]          // the place the row shows
    [InlineData(@"d:\films\classics", Film)]       // a folder the row does not show
    [InlineData("  classics ", Film)]
    [InlineData(".flac", Song)]                    // the name of the file, not the title
    [InlineData("watch?v=abcdefghijk", Clip)]      // the address
    public void Search_FindsByTitlePlacePathAndAddress(string query, string expected) =>
        Assert.Equal(new[] { expected }, Listed(HistoryFilter.All, query));

    [Fact]
    public void SearchAndFilter_WorkTogether()
    {
        Assert.Equal(new[] { NasSong, Clip }, Listed(HistoryFilter.All, "tides"));
        Assert.Equal(new[] { NasSong }, Listed(HistoryFilter.Audio, "tides"));
        Assert.Equal(new[] { Clip }, Listed(HistoryFilter.YouTube, "tides"));
        Assert.Empty(Listed(HistoryFilter.Missing, "tides"));
    }

    [Fact]
    public void Nothing_SaysWhatIsEmpty_AndOffersToDropJustThat()
    {
        static HistoryNothing Say(HistoryFilter filter, string query, int total = 5, bool had = true) =>
            new HistorySelection { Filter = filter, Query = query }.Nothing(total, had);

        HistoryNothing filterOnly = Say(HistoryFilter.Audio, " ");
        Assert.Equal(("No audio", false, true), (filterOnly.Title, filterOnly.OffersClearSearch, filterOnly.OffersShowAll));

        HistoryNothing searchOnly = Say(HistoryFilter.All, " tides ");
        Assert.Equal((true, false), (searchOnly.OffersClearSearch, searchOnly.OffersShowAll));
        Assert.Contains("\u201Ctides\u201D", searchOnly.Body);

        HistoryNothing both = Say(HistoryFilter.Audio, "tides");
        Assert.Equal((true, true), (both.OffersClearSearch, both.OffersShowAll));
        Assert.Contains("Audio", both.Body);
        Assert.Contains("\u201Ctides\u201D", both.Body);

        HistoryNothing cleared = Say(HistoryFilter.Audio, "tides", total: 0);
        Assert.Equal(("History cleared", false, false), (cleared.Title, cleared.OffersClearSearch, cleared.OffersShowAll));
        Assert.Equal("Nothing here yet", Say(HistoryFilter.All, "", total: 0, had: false).Title);
    }

    [Fact]
    public void EachFilterThatListsNothing_HasItsOwnWords()
    {
        var titles = new[] { HistoryFilter.Videos, HistoryFilter.YouTube, HistoryFilter.Audio, HistoryFilter.Finished }
            .Select(filter => new HistorySelection { Filter = filter }.Nothing(1, true).Title).ToList();
        Assert.Equal(titles.Count, titles.Distinct().Count());
    }

    [Theory]
    [InlineData(HistoryFilter.Audio, 4, 0, HistoryFilter.Audio)]      // the last song was removed: still Audio
    [InlineData(HistoryFilter.Finished, 4, 2, HistoryFilter.Finished)]
    [InlineData(HistoryFilter.Missing, 4, 1, HistoryFilter.Missing)]
    [InlineData(HistoryFilter.Missing, 4, 0, HistoryFilter.All)]      // the last one was found
    [InlineData(HistoryFilter.Videos, 0, 0, HistoryFilter.All)]       // no filters are shown
    public void AChangedHistory_KeepsTheFilter_WhileItIsOffered(HistoryFilter filter, int total, int missing, HistoryFilter expected)
    {
        var selection = new HistorySelection { Filter = filter, Query = "tides" };
        selection.Settle(total, missing);
        Assert.Equal((expected, "tides"), (selection.Filter, selection.Query));
    }

    [Fact]
    public void Reset_ListsAnEntryThatFilterAndSearchHid()
    {
        var selection = new HistorySelection { Filter = HistoryFilter.Audio, Query = "tides" };
        Assert.False(selection.Shows(Entries[0]));
        selection.Reset();
        Assert.All(Entries, entry => Assert.True(selection.Shows(entry)));
    }
}
