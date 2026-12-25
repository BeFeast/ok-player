using System.Collections.Generic;
using System.Linq;
using OkPlayer.Core;
using Xunit;

namespace OkPlayer.Tests;

public class NaturalComparerTests
{
    [Theory]
    [InlineData("ep2", "ep10", -1)]    // numeric, not lexical
    [InlineData("ep10", "ep2", 1)]
    [InlineData("a.mkv", "a2.mkv", -1)] // '.' (0x2E) before a digit run
    [InlineData("Show", "show", 0)]     // case-insensitive
    [InlineData("ep2", "ep02", -1)]     // equal value → fewer leading zeros first
    [InlineData("file", "file", 0)]
    public void Compare_OrdersNaturally(string a, string b, int expectedSign)
    {
        int actual = NaturalComparer.Instance.Compare(a, b);
        Assert.Equal(expectedSign, System.Math.Sign(actual));
    }

    [Fact]
    public void Sort_PutsEpisodesInHumanOrder()
    {
        var files = new List<string> { "ep10.mkv", "ep2.mkv", "ep1.mkv", "ep20.mkv", "ep3.mkv" };
        files.Sort(NaturalComparer.Instance);
        Assert.Equal(new[] { "ep1.mkv", "ep2.mkv", "ep3.mkv", "ep10.mkv", "ep20.mkv" }, files);
    }
}

public class PlaylistTests
{
    private static readonly string[] Folder =
    {
        @"C:\v\ep10.mkv", @"C:\v\ep1.mkv", @"C:\v\ep2.mkv", // intentionally unsorted input
    };

    [Fact]
    public void Construct_SortsAndLandsOnCurrent()
    {
        var p = new Playlist(Folder, @"C:\v\ep2.mkv");
        Assert.Equal(3, p.Count);
        Assert.Equal(new[] { @"C:\v\ep1.mkv", @"C:\v\ep2.mkv", @"C:\v\ep10.mkv" }, p.Items.ToArray());
        Assert.Equal(1, p.CurrentIndex);
        Assert.Equal(@"C:\v\ep2.mkv", p.Current);
    }

    [Fact]
    public void Restore_KeepsTheOccurrenceAndTheShuffledOrder()
    {
        var p = Playlist.Restore(["a", "b", "a", "c"], 2, [1, 2, 3, 0], RepeatMode.All);

        Assert.Equal(2, p.CurrentIndex);
        Assert.True(p.Shuffle);
        Assert.Equal([1, 2, 3, 0], p.ShuffledOrder);
        Assert.Equal(RepeatMode.All, p.Repeat);
        Assert.Equal(("b", "c"), (p.PeekPrev, p.PeekNext));
    }

    [Fact]
    public void Restore_WithoutAnOrderPlaysAsListed()
    {
        var p = Playlist.Restore(["c", "a", "b"], 1, [], RepeatMode.Off);

        Assert.False(p.Shuffle);
        Assert.Empty(p.ShuffledOrder);
        Assert.Equal(["c", "a", "b"], p.Items);
        Assert.Equal(("c", "b"), (p.PeekPrev, p.PeekNext));
    }

    [Fact]
    public void NextPrev_WalkTheList()
    {
        var p = new Playlist(Folder, @"C:\v\ep1.mkv");
        Assert.True(p.HasNext);
        Assert.False(p.HasPrev);
        Assert.Equal(@"C:\v\ep2.mkv", p.Next());
        Assert.Equal(@"C:\v\ep10.mkv", p.Next());
        Assert.False(p.HasNext);
        Assert.Null(p.Next());                 // at the end
        Assert.Equal(@"C:\v\ep2.mkv", p.Prev());
        Assert.Equal(@"C:\v\ep1.mkv", p.Prev());
        Assert.Null(p.Prev());                 // at the start
    }

    [Fact]
    public void CurrentNotInFolder_HasNoNeighbours()
    {
        var p = new Playlist(Folder, @"C:\other\x.mkv");
        Assert.Equal(-1, p.CurrentIndex);
        Assert.False(p.HasNext);
        Assert.False(p.HasPrev);
        Assert.Null(p.Current);
    }

    [Fact]
    public void SetCurrent_RepointsWhenPresent_IgnoresCase()
    {
        var p = new Playlist(Folder, @"C:\v\ep1.mkv");
        Assert.True(p.SetCurrent(@"C:\V\EP10.MKV")); // case-insensitive path match
        Assert.Equal(@"C:\v\ep10.mkv", p.Current);
        Assert.False(p.SetCurrent(@"C:\v\missing.mkv"));
        Assert.Equal(@"C:\v\ep10.mkv", p.Current); // unchanged on miss
    }

    [Fact]
    public void Peek_ReturnsNeighboursWithoutMovingCursor()
    {
        var p = new Playlist(Folder, @"C:\v\ep1.mkv");
        Assert.Equal(@"C:\v\ep2.mkv", p.PeekNext);
        Assert.Null(p.PeekPrev);          // at the start
        Assert.Equal(0, p.CurrentIndex);  // peeking did not move the cursor
        p.SetCurrent(@"C:\v\ep10.mkv");    // last item
        Assert.Null(p.PeekNext);
        Assert.Equal(@"C:\v\ep2.mkv", p.PeekPrev);
        Assert.Equal(2, p.CurrentIndex);
    }

    [Fact]
    public void RepeatOff_StopsAtEnd()
    {
        var p = new Playlist(Folder, @"C:\v\ep10.mkv"); // last item, Repeat.Off (default)
        Assert.Null(p.PeekNext);
        Assert.Null(p.AutoAdvanceTarget);
    }

    [Fact]
    public void RepeatAll_WrapsAtBothEnds()
    {
        var last = new Playlist(Folder, @"C:\v\ep10.mkv") { Repeat = RepeatMode.All };
        Assert.Equal(@"C:\v\ep1.mkv", last.PeekNext);   // end → first
        var first = new Playlist(Folder, @"C:\v\ep1.mkv") { Repeat = RepeatMode.All };
        Assert.Equal(@"C:\v\ep10.mkv", first.PeekPrev); // start → last
    }

    [Fact]
    public void RepeatOne_ReplaysOnAutoAdvance_ButManualNextStillMoves()
    {
        var p = new Playlist(Folder, @"C:\v\ep2.mkv") { Repeat = RepeatMode.One };
        Assert.Equal(@"C:\v\ep2.mkv", p.AutoAdvanceTarget); // EOF replays the current file
        Assert.Equal(@"C:\v\ep10.mkv", p.PeekNext);         // a manual hop still advances
    }

    [Fact]
    public void AutoAdvance_GoesOverWhatCannotOpen_AndEndsWhenNothingElseCan()
    {
        Playlist At(string current, RepeatMode repeat) => new(["a", "x", "y", "b"], current, sort: false) { Repeat = repeat };
        bool Gone(string item) => item is "x" or "y";

        Assert.Equal("b", At("a", RepeatMode.Off).AutoAdvanceOver(Gone));
        Assert.Equal("x", At("a", RepeatMode.Off).PeekNext); // the viewer may still ask for it
        Assert.Null(At("b", RepeatMode.Off).AutoAdvanceOver(Gone));
        Assert.Null(At("a", RepeatMode.Off).AutoAdvanceOver(_ => true));
        Assert.Equal("a", At("b", RepeatMode.All).AutoAdvanceOver(Gone));
        Assert.Equal("a", At("a", RepeatMode.All).AutoAdvanceOver(_ => true));
        Assert.Equal("x", At("x", RepeatMode.One).AutoAdvanceOver(Gone));
    }

    [Fact]
    public void AutoAdvance_KeepsTheShuffledOrder_WhenItGoesOverSomething()
    {
        string[] items = [.. Enumerable.Range(0, 40).Select(i => $"{i}")];
        int[] order = [.. Enumerable.Range(0, 40).Reverse()];
        var p = Playlist.Restore(items, 39, order, RepeatMode.Off);
        string next = p.AutoAdvanceOver(item => item is "38" or "37")!;
        Assert.Equal("36", next);
        Assert.True(p.SetCurrent(next));
        Assert.Equal(order, p.ShuffledOrder); // else what has played would play again
    }

    [Fact]
    public void Withdraw_WhileShuffled_KeepsTheOrder_SoWhatHasPlayedDoesNotComeAgain()
    {
        for (int seed = 0; seed < 20; seed++)
        {
            var p = new Playlist(["1", "2", "3", "4", "5", "6"], "1", new System.Random(seed), sort: false) { Shuffle = true };
            p.Next();
            p.Next();
            string[] order = [.. p.ShuffledOrder.Select(i => p.Items[i])];
            Assert.True(p.Withdraw(new HashSet<string> { order[0], order[2], order[3] }));
            Assert.Equal([order[1], order[4], order[5]], p.ShuffledOrder.Select(i => p.Items[i]));
            Assert.Equal(p.Items.Order(), p.Items); // the list itself too
            Assert.Equal(order[4], p.Current);
            Assert.Equal(order[5], p.Next());
            Assert.Null(p.PeekNext);
        }
    }

    [Theory]
    [InlineData("b", "a,b", RepeatMode.Off, true, "c")]
    [InlineData("b", "a,d", RepeatMode.Off, false, "b")] // it plays on
    [InlineData("d", "c,d", RepeatMode.Off, false, "b")] // nothing follows
    [InlineData("d", "c,d", RepeatMode.All, true, "a")]
    [InlineData("b", "a,b,c,d", RepeatMode.All, false, null)]
    public void Withdraw_GoesToTheNextEntryThatIsLeft(string plays, string gone, RepeatMode repeat, bool follows, string? current)
    {
        var p = new Playlist(["a", "b", "c", "d"], plays, sort: false) { Repeat = repeat };
        HashSet<string> set = [.. gone.Split(',')];
        Assert.Equal(follows, p.Withdraw(set));
        Assert.Equal(current, p.Current);
        Assert.Equal(new[] { "a", "b", "c", "d" }.Where(item => !set.Contains(item)), p.Items);
    }

    [Fact]
    public void Shuffle_VisitsEveryFileOnce_StartingFromCurrent()
    {
        var p = new Playlist(["1", "2", "3", "4", "5", "6"], "4", new System.Random(3)) { Shuffle = true };
        var seen = new List<string> { p.Current! };
        while (p.Next() is { } next) seen.Add(next); // Repeat.Off: only what comes after the playing file
        Assert.Equal("4", seen[0]);                      // the playing file stays first
        Assert.Equal(p.Items, seen.Order());             // a full permutation, no repeats
        Assert.NotEqual(["4", "1", "2", "3", "5", "6"], seen); // and not the order of the list

        p.Repeat = RepeatMode.All;
        string[] again = [.. p.Items.Select(_ => p.Next()!)];
        Assert.Equal("4", again[0]);
        Assert.Equal(p.Items, again.Order()); // each once more
    }

    [Fact]
    public void ShuffleOff_RestoresNaturalOrder()
    {
        var p = new Playlist(["1", "2", "3", "4", "5", "6"], "1", new System.Random(3)) { Shuffle = true };
        Assert.NotEqual("2", p.PeekNext);
        p.Shuffle = false;
        var after = new List<string>();
        while (p.Next() is { } next) after.Add(next);
        Assert.Equal(["2", "3", "4", "5", "6"], after);
    }

    [Fact]
    public void Shuffle_DirectJump_StrandsNoFileUnderRepeatOff()
    {
        var folder = new[] { @"C:\v\1.mkv", @"C:\v\2.mkv", @"C:\v\3.mkv", @"C:\v\4.mkv", @"C:\v\5.mkv", @"C:\v\6.mkv" };
        var p = new Playlist(folder, @"C:\v\1.mkv", new System.Random(3)) { Shuffle = true };
        p.SetCurrent(@"C:\v\6.mkv"); // a direct jump (clicking an Up-Next row), not a sequential step
        var seen = new HashSet<string> { p.Current! };
        while (p.Next() is string n) seen.Add(n); // Repeat.Off — walk to the end of the cycle
        Assert.Equal(folder.Length, seen.Count); // the jump re-shuffled, so nothing is stranded this cycle
    }

    [Fact]
    public void QueueAppend_AddsOnlyNewItemsAtEnd()
    {
        var p = new Playlist(new[] { @"C:\v\current.mkv", @"C:\v\queued.mkv" }, @"C:\v\current.mkv", sort: false);

        int? added = p.QueueInsert(@"C:\v\current.mkv", new[]
        {
            @"C:\v\current.mkv", @"C:\V\QUEUED.MKV", @"C:\v\new.mp4", @"C:\v\new.mp4",
        }, QueueInsertMode.Append);

        Assert.Equal(1, added);
        Assert.Equal(new[] { @"C:\v\current.mkv", @"C:\v\queued.mkv", @"C:\v\new.mp4" }, p.Items);
        Assert.Equal(0, p.CurrentIndex);
    }

    [Fact]
    public void AppendWhileShuffled_KeepsTheOrder_SoWhatHasPlayedDoesNotComeAgain()
    {
        for (int seed = 0; seed < 20; seed++)
        {
            var p = new Playlist(["1", "2", "3", "4", "5", "6"], "1", new System.Random(seed), sort: false) { Shuffle = true };
            p.Next();
            string second = p.Next()!;
            int[] order = [.. p.ShuffledOrder];
            Assert.Equal(1, p.QueueInsert(second, ["new"], QueueInsertMode.Append));
            Assert.Equal([.. order, 6], p.ShuffledOrder);
            Assert.Equal(second, p.Current);

            // One that has played goes behind it, and the rest of the order stays.
            Assert.False(p.PlayAgainAtEnd(p.PeekNext!));
            Assert.True(p.PlayAgainAtEnd("1"));
            string[] ahead = [.. order.Skip(3).Select(i => $"{i + 1}"), "new", "1"];
            Assert.Equal(second, p.Current);
            foreach (string next in ahead)
                Assert.Equal(next, p.Next());
            Assert.Null(p.Next());
        }
    }

    [Fact]
    public void AppendOfSeveralWhileShuffled_ShufflesThemBehindTheRest()
    {
        var p = new Playlist(["a", "b", "c"], "a", new System.Random(3), sort: false) { Shuffle = true };
        int[] order = [.. p.ShuffledOrder];

        Assert.Equal(30, p.QueueInsert("a", Enumerable.Range(0, 30).Select(track => $"{track}.flac"), QueueInsertMode.Append));

        Assert.Equal(order, p.ShuffledOrder.Take(3));
        int[] added = [.. p.ShuffledOrder.Skip(3)];
        Assert.Equal(Enumerable.Range(3, 30), added.Order());
        Assert.NotEqual(added.Order(), added);
    }

    [Fact]
    public void QueuePlayNext_MovesExistingItemsAndPreservesSelectionOrder()
    {
        var p = new Playlist(new[]
        {
            @"C:\v\previous.mkv", @"C:\v\current.mkv", @"C:\v\later.mkv", @"C:\v\final.mkv",
        }, @"C:\v\current.mkv", sort: false);

        int? added = p.QueueInsert(@"C:\v\current.mkv",
            new[] { @"C:\v\later.mkv", @"C:\v\new.mp4" }, QueueInsertMode.PlayNext);

        Assert.Equal(2, added);
        Assert.Equal(new[]
        {
            @"C:\v\previous.mkv", @"C:\v\current.mkv", @"C:\v\later.mkv", @"C:\v\new.mp4", @"C:\v\final.mkv",
        }, p.Items);
        Assert.Equal(1, p.CurrentIndex);
    }

    /// <summary>Compares paths as the playlist does, until that is more work than allowed.</summary>
    private sealed class Counted(int allowed) : IEqualityComparer<string>
    {
        private int _work;

        private void Count() => Assert.True(++_work <= allowed, $"more than {allowed} looks at a path");

        public bool Equals(string? a, string? b)
        {
            Count();
            return System.StringComparer.OrdinalIgnoreCase.Equals(a, b);
        }

        public int GetHashCode(string path)
        {
            Count();
            return System.StringComparer.OrdinalIgnoreCase.GetHashCode(path);
        }
    }

    [Theory]
    [InlineData(QueueInsertMode.Append)]
    [InlineData(QueueInsertMode.PlayNext)]
    public void QueueInsert_LooksAtEachPathAFewTimes_HoweverLongTheLists(QueueInsertMode mode)
    {
        const int count = 20_000;
        string[] queued = [.. Enumerable.Range(0, count).Select(i => $@"C:\music\{i:00000}.flac")];
        string[] added = [.. Enumerable.Range(count / 2, count).Select(i => $@"C:\MUSIC\{i:00000}.flac")]; // half are queued
        var p = new Playlist(queued, queued[0], new System.Random(1), sort: false, new Counted(12 * count));

        Assert.Equal(mode == QueueInsertMode.Append ? count / 2 : count, p.QueueInsert(queued[0], added, mode));

        string[] expected = mode == QueueInsertMode.Append
            ? [.. queued, .. added[(count / 2)..]]
            : [queued[0], .. added, .. queued[1..(count / 2)]];
        Assert.Equal(expected, p.Items);
        Assert.Equal(0, p.CurrentIndex);
    }

    [Theory]
    [InlineData(QueueInsertMode.Append)]
    [InlineData(QueueInsertMode.PlayNext)]
    public void QueueInsert_KeepsVideosApartThatDifferOnlyByCase_ButNotFiles(QueueInsertMode mode)
    {
        const string small = "https://www.youtube.com/watch?v=abcdefghijk", large = "https://www.youtube.com/watch?v=ABCDEFGHIJK";
        var p = new Playlist(new[] { small }, small, sort: false);

        Assert.Equal(2, p.QueueInsert(small, new[] { large, @"C:\v\a.mkv", @"c:\V\A.mkv", small }, mode));

        Assert.Equal(new[] { small, large, @"C:\v\a.mkv" }, p.Items);
    }

    [Fact]
    public void QueueInsert_GrowsSingleUrlQueueAroundCurrent()
    {
        const string stream = "https://example.test/live.m3u8";
        var p = new Playlist(new[] { stream }, stream, sort: false);

        Assert.Equal(1, p.QueueInsert(stream, new[] { @"C:\v\next.mkv" }, QueueInsertMode.PlayNext));
        Assert.Equal(new[] { stream, @"C:\v\next.mkv" }, p.Items);
        Assert.Equal(stream, p.Current);
    }

    [Fact]
    public void Reorder_PlayNext_RemoveAndClearKeepCursorOnPlayingItem()
    {
        var p = new Playlist(new[] { "a", "b", "c", "d" }, "b", sort: false);

        Assert.True(p.Reorder(3, 0));
        Assert.Equal(new[] { "d", "a", "b", "c" }, p.Items);
        Assert.Equal("b", p.Current);
        Assert.True(p.PlayNext(0));
        Assert.Equal(new[] { "a", "b", "d", "c" }, p.Items);
        Assert.False(p.Remove(p.CurrentIndex));
        Assert.True(p.Remove(0));
        Assert.Equal("b", p.Current);
        Assert.True(p.ClearQueue());
        Assert.Equal(new[] { "b" }, p.Items);
        Assert.Equal(0, p.CurrentIndex);
        Assert.False(p.ClearQueue());
    }

    [Theory]
    [InlineData(0, 2, false, 1)]
    [InlineData(0, 2, true, 2)]
    [InlineData(3, 1, false, 1)]
    [InlineData(3, 1, true, 2)]
    [InlineData(2, 2, false, null)]
    [InlineData(1, 2, false, null)]
    public void DropTargetIndex_MapsInsertionLineToReorderDestination(int source, int row, bool after, int? expected)
    {
        Assert.Equal(expected, Playlist.DropTargetIndex(source, row, after));
    }

    [Fact]
    public void Rename_KeepsThePlaceInTheListAndInTheShuffledOrder()
    {
        var pl = new Playlist(new[] { "a", "b", "c", "d" }, "a", new Random(1), sort: false) { Shuffle = true };
        string next = pl.PeekNext!;

        Assert.True(pl.Rename(next, "new"));
        Assert.Equal("new", pl.PeekNext);
        Assert.Equal("a", pl.Current);
        Assert.Equal(new[] { "a", "b", "c", "d" }.Select(p => p == next ? "new" : p), pl.Items);
        Assert.False(pl.Rename(next, "other"));
        Assert.True(pl.Rename("a", "a2"));
        Assert.Equal("a2", pl.Current);
    }
}
