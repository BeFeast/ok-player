using OkPlayer.Core;

namespace OkPlayer.Tests;

internal static class QueueChangesForTests
{
    public static bool TookOut(this QueueChanges since, Playlist kept)
    {
        since.Onto(kept, out bool tookOut);
        return tookOut;
    }

    public static Playlist? Onto(this QueueChanges since, Playlist kept) => since.Onto(kept, out _);
}

/// <summary>A queue as it was before a private session, and what the viewer does to the one that plays on.</summary>
public sealed class QueueChangesTests
{
    private readonly Playlist _live, _kept;

    public QueueChangesTests() => (_live, _kept) = (Queue(), Queue());

    private static Playlist Queue() => new(["v", "a", "b", "c"], "v", sort: false);

    private QueueChanges Since() => new(_live, row => row);

    private static string Show(Playlist? queue) => queue is null ? "" : string.Join(' ', queue.Items);

    /// <summary>The names in the order they play in.</summary>
    private static string Played(Playlist queue) => string.Join(' ', queue.ShuffledOrder.Select(index => queue.Items[index]));

    [Fact]
    public void Without_a_change_there_is_nothing_to_bring_over()
    {
        _live.QueueInsert("v", ["secret"], QueueInsertMode.PlayNext);
        var since = Since();
        _live.SetCurrent("a"); // it only plays on
        Assert.Null(since.Onto(_kept));
    }

    [Fact]
    public void An_entry_comes_behind_the_one_it_stands_behind_and_never_with_one_of_the_session()
    {
        _live.QueueInsert("v", ["secret"], QueueInsertMode.PlayNext);
        var since = Since();
        _live.SetCurrent("a");
        _live.QueueInsert("a", ["next"], QueueInsertMode.PlayNext);
        _live.QueueInsert("a", ["last"], QueueInsertMode.Append);
        _live.SetCurrent("secret");
        _live.QueueInsert("secret", ["first"], QueueInsertMode.PlayNext);
        Playlist changed = since.Onto(_kept)!;
        Assert.Equal("v first a next b c last", Show(changed));
        Assert.Equal("v", changed.Current);
        Assert.Equal("v a b c", Show(_kept));
    }

    [Fact]
    public void What_is_taken_out_after_the_session_goes_and_what_the_session_took_out_stays()
    {
        _live.RemoveMedia("a");
        var since = Since();
        _live.SetCurrent("b");
        Assert.True(_live.RemoveMedia("c"));
        Assert.False(since.TookOut(_kept));
        Assert.Equal("v a b", Show(since.Onto(_kept)));
        Assert.True(_live.RemoveMedia("v")); // the one it waits at
        Assert.True(since.TookOut(_kept));
    }

    [Fact]
    public void What_the_session_took_out_is_there_although_the_queue_waits_at_it()
    {
        _live.SetCurrent("a");
        _live.RemoveMedia("v");
        var since = Since();
        _live.QueueInsert("a", ["last"], QueueInsertMode.Append);
        Assert.False(since.TookOut(_kept));
        Assert.Equal("v a b c last", Show(since.Onto(_kept)));
    }

    /// <summary>The session took it out, and the viewer chooses it to play next.</summary>
    [Fact]
    public void An_entry_that_is_put_in_again_comes_to_its_new_place()
    {
        _live.RemoveMedia("c");
        var since = Since();
        _live.QueueInsert("v", ["c"], QueueInsertMode.PlayNext);
        Assert.Equal("v c a b", Show(since.Onto(_kept)));
    }

    /// <summary>Only what the viewer moves themselves changes its place, and nothing that the session has moved.</summary>
    [Fact]
    public void A_move_of_the_viewer_counts_and_none_of_the_session_goes_along()
    {
        _live.QueueInsert("v", ["secret"], QueueInsertMode.Append);
        _live.Reorder(1, 3); // v b c a secret
        var since = Since();
        _live.QueueInsert("v", ["last"], QueueInsertMode.Append);
        Assert.Equal("v a b c last", Show(since.Onto(_kept)));
        _live.Reorder(4, 1); // v secret b c a last
        Assert.Equal("v a b c last", Show(since.Onto(_kept)));
        _live.Reorder(5, 2); // v secret last b c a
        Assert.Equal("v last a b c", Show(since.Onto(_kept)));
        _live.QueueInsert("v", ["c"], QueueInsertMode.PlayNext); // v c secret last b a
        Assert.Equal("v c last a b", Show(since.Onto(_kept)));
    }

    /// <summary>The session has moved d, and the viewer has not.</summary>
    [Fact]
    public void What_only_the_session_moved_stays_in_its_place()
    {
        Playlist Three() => Playlist.Restore(["d", "a", "b"], 2, [], RepeatMode.Off);
        var (kept, live) = (Three(), Three());
        live.QueueInsert("b", ["d"], QueueInsertMode.PlayNext);
        var since = new QueueChanges(live, row => row);
        live.QueueInsert("b", ["a"], QueueInsertMode.PlayNext);
        Assert.Equal("d b a", Show(since.Onto(kept)));
    }

    [Fact]
    public void The_play_modes_come_over_when_they_were_changed_after_the_session()
    {
        (_kept.Repeat, _live.Repeat, _live.Shuffle) = (RepeatMode.All, RepeatMode.One, true);
        var since = Since();
        _live.QueueInsert("v", ["last"], QueueInsertMode.Append);
        Playlist changed = since.Onto(_kept)!;
        Assert.Equal((RepeatMode.All, false), (changed.Repeat, changed.Shuffle));

        (_live.Repeat, _live.Shuffle) = (RepeatMode.Off, false);
        changed = since.Onto(_kept)!;
        Assert.Equal((RepeatMode.Off, false), (changed.Repeat, changed.Shuffle));
    }

    [Fact]
    public void A_shuffled_queue_keeps_its_play_order_and_plays_what_was_added_in_its_place()
    {
        var kept = Playlist.Restore(["v", "a", "b", "c"], 0, [0, 3, 1, 2], RepeatMode.Off);
        var live = Playlist.Restore(["v", "a", "b", "c"], 0, [0, 3, 1, 2], RepeatMode.Off);
        live.QueueInsert("v", ["secret"], QueueInsertMode.PlayNext);
        var since = new QueueChanges(live, row => row);
        live.QueueInsert("v", ["next"], QueueInsertMode.PlayNext);
        live.QueueInsert("v", ["last"], QueueInsertMode.Append);
        Playlist changed = since.Onto(kept)!;
        Assert.Equal("v next a b c last", Show(changed));
        Assert.Equal("v next c a b last", Played(changed));
        Assert.Equal("next", changed.PeekNext);
    }

    /// <summary>The queue has gone on when it is shuffled, or when the viewer jumps in it. What waits plays first, and everything
    /// else is still to come.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void Everything_plays_after_what_waits_when_the_other_queue_was_shuffled_elsewhere(bool shuffledBefore)
    {
        string[] items = [.. Enumerable.Range(0, 12).Select(number => $"{number}")];
        for (int turn = 0; turn < 20; turn++) // the order is a matter of chance
        {
            var (kept, live) = (new Playlist(items, "0", sort: false), new Playlist(items, "0", sort: false));
            kept.Shuffle = live.Shuffle = shuffledBefore;
            var since = new QueueChanges(live, row => row);
            live.SetCurrent("7");
            live.Shuffle = true;
            live.QueueInsert("7", ["last"], QueueInsertMode.Append);
            Playlist changed = since.Onto(kept)!;
            string[] played = Played(changed).Split(' ');
            Assert.Equal("0", changed.Current);
            Assert.Equal("0", played[0]);
            Assert.Equal(items.Append("last").Order(), played.Order());
            Assert.Equal(13, played.Distinct().Count());
        }
    }

    [Fact]
    public void Shuffle_that_is_turned_on_after_the_session_is_on_in_both()
    {
        var since = Since();
        _live.Shuffle = true;
        Playlist changed = since.Onto(_kept)!;
        Assert.True(changed.Shuffle);
        string[] played = Played(changed).Split(' ');
        Assert.Equal(("v", 4), (played[0], played.Distinct().Count()));
        Assert.Equal("v a b c", Show(changed));
    }

    [Fact]
    public void Two_entries_of_one_name_are_two()
    {
        var kept = new Playlist(["v", "a", "a"], "v", sort: false);
        var live = new Playlist(["v", "a", "a"], "v", sort: false);
        var since = new QueueChanges(live, row => row);
        Assert.True(live.Remove(2));
        live.QueueInsert("v", ["b"], QueueInsertMode.Append);
        Assert.Equal("v a b", Show(since.Onto(kept)));
    }

    /// <summary>The session took out what waits, and the viewer moves the entry before it.</summary>
    [Theory]
    [InlineData(true, "v a x b")]
    [InlineData(false, "v a b x")]
    public void What_waits_stays_before_what_was_still_to_come_after_it(bool playsNext, string expected)
    {
        var (kept, live) = (new Playlist(["x", "v", "a", "b"], "v", sort: false), new Playlist(["x", "v", "a", "b"], "v", sort: false));
        live.SetCurrent("a");
        live.RemoveMedia("v");
        var since = new QueueChanges(live, row => row);
        if (playsNext)
            live.QueueInsert("a", ["x"], QueueInsertMode.PlayNext);
        else
            Assert.True(live.Reorder(0, 2));
        Playlist changed = since.Onto(kept)!;
        Assert.Equal((expected, "v"), (Show(changed), changed.Current));
    }

    /// <summary>Only an M3U file gives a queue the same video twice.</summary>
    [Theory]
    [InlineData("v v a", 1, 0, "v a")]
    [InlineData("v v a", 0, 1, "v a")]
    [InlineData("v a b v", 0, 0, "v a b")]
    [InlineData("v a b v", 0, 3, "v a b")]
    [InlineData("v a b v", 3, 0, "a b v")]
    [InlineData("v a b v", 3, 3, "v a b")]
    public void Of_two_entries_of_what_waits_the_other_one_keeps_the_queue(string items, int waits, int removed, string expected)
    {
        Playlist Two(int current) => Playlist.Restore(items.Split(' '), current, [], RepeatMode.Off);
        foreach (bool shuffled in new[] { false, true })
        {
            var (kept, live) = (Two(waits), Two(items.IndexOf('a') / 2));
            var since = new QueueChanges(live, row => row);
            live.Shuffle = shuffled;
            Assert.True(live.Remove(removed));
            Assert.False(since.TookOut(kept));
            Playlist changed = since.Onto(kept)!;
            Assert.Equal((expected, "v"), (Show(changed), changed.Current));
            if (shuffled)
                Assert.Equal(changed.CurrentIndex, changed.ShuffledOrder[0]);
            Assert.True(live.RemoveMedia("v"));
            Assert.True(since.TookOut(kept));
        }
    }

    /// <summary>"Play Next" after the session, on a file that the session has put into the queue.</summary>
    [Theory]
    [InlineData(QueueInsertMode.PlayNext, false, "v secret a b c")]
    [InlineData(QueueInsertMode.PlayNext, true, "v secret a b c")]
    [InlineData(QueueInsertMode.Append, true, "v a b c secret")]
    public void A_file_of_the_session_that_the_viewer_chooses_after_it_is_theirs(QueueInsertMode mode, bool removes, string expected)
    {
        _live.QueueInsert("v", ["secret", "other"], QueueInsertMode.PlayNext); // it is next already
        var since = Since();
        if (removes)
            Assert.True(_live.RemoveMedia("secret"));
        _live.QueueInsert("v", ["secret"], mode);
        Playlist changed = since.Onto(_kept)!;
        Assert.Equal(expected, Show(changed));
    }

    /// <summary>The queue has only files of one folder, and says so over its entries.</summary>
    [Fact]
    public void A_file_of_the_session_changes_the_origin_only_when_the_viewer_chooses_it()
    {
        string[] items = ["/films/v.mkv", "/films/a.mkv"];
        var (kept, live) = (new Playlist(items, items[0], sort: false), new Playlist(items, items[0], sort: false));
        live.QueueInsert(items[0], ["/other/secret.mkv"], QueueInsertMode.Append);
        var since = new QueueChanges(live, row => row);
        live.QueueInsert(items[0], ["/films/after.mkv"], QueueInsertMode.Append);
        live.Reorder(2, 1); // the one of the session
        Assert.Equal((3, QueueOrigin.Folder), (since.Onto(kept)!.Count, since.Onto(kept)!.Origin));
        live.QueueInsert(items[0], ["/other/secret.mkv"], QueueInsertMode.PlayNext);
        Assert.Equal((4, QueueOrigin.Mixed), (since.Onto(kept)!.Count, since.Onto(kept)!.Origin));
    }

    /// <summary>"Play Next" of the session's own file, which plays alone.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void What_is_to_play_next_never_comes_before_what_waits(bool shuffled)
    {
        Playlist Queue(params string[] items) =>
            Playlist.Restore(items, Array.IndexOf(items, "v"), shuffled ? [.. Enumerable.Range(0, items.Length)] : [], RepeatMode.Off);
        var (kept, live) = (Queue("v", "a", "b", "c"), Queue("v", "a", "b", "c"));
        live.QueueInsert("v", ["s"], QueueInsertMode.PlayNext);
        live.SetCurrent("s");
        live.ClearQueue();
        var since = new QueueChanges(live, row => row);
        live.QueueInsert("s", ["n"], QueueInsertMode.PlayNext);
        Playlist changed = since.Onto(kept)!;
        Assert.Equal(("v n a b c", "v", "n"), (Show(changed), changed.Current, changed.PeekNext));

        // The session went back to an entry before it. The row in Up Next has the command too.
        foreach (bool row in new[] { false, true })
        {
            (kept, live) = (Queue("x", "v", "a", "n"), Queue("x", "v", "a", "n"));
            live.SetCurrent("x");
            since = new QueueChanges(live, item => item);
            if (row)
                Assert.True(live.PlayNext(3));
            else
                live.QueueInsert("x", ["n"], QueueInsertMode.PlayNext);
            changed = since.Onto(kept)!;
            Assert.Equal(("x v n a", "v", "n"), (Show(changed), changed.Current, changed.PeekNext));
        }
    }

    /// <summary>Shuffle was on before the session, and the viewer takes out the last row, which is the one that waits.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // the session has turned it off
    public void Everything_plays_after_the_other_entry_that_stands_for_what_waits(bool off)
    {
        Playlist Two() => Playlist.Restore(["v", "a", "b", "v"], 3, [3, 2, 1, 0], RepeatMode.Off);
        for (int turn = 0; turn < 10; turn++) // the live order is a matter of chance
        {
            var (kept, live) = (Two(), Two());
            live.SetCurrent("b");
            if (off)
                live.Shuffle = false;
            var since = new QueueChanges(live, row => row);
            Assert.True(live.Remove(3));
            Assert.Equal("v b a", Played(since.Onto(kept)!));
        }
    }

    /// <summary>"Add to Up Next" of the YouTube window, for a video of the session that has played.</summary>
    [Fact]
    public void A_video_of_the_session_that_is_added_once_more_counts_as_chosen()
    {
        const string Video = "https://www.youtube.com/watch?v=SameVideo01";
        _live.QueueInsert("v", [Video], QueueInsertMode.PlayNext);
        _live.SetCurrent("a");
        var since = Since();
        var lanes = new MediaLanes();
        var added = NextInsertion.Insert(lanes, _live, "a", Video, "A video", QueueInsertMode.Append);
        Assert.Equal(NextInsertionOutcome.Queued, added.Outcome);
        Assert.Equal($"v a b c {Video}", Show(since.Onto(_kept)));
    }

    /// <summary>The session has cleared the queue, also of what waits.</summary>
    [Theory]
    [InlineData(QueueInsertMode.Append)]
    [InlineData(QueueInsertMode.PlayNext)]
    public void What_waits_stays_first_when_the_viewer_adds_it_once_more(QueueInsertMode mode)
    {
        _live.QueueInsert("v", ["s"], QueueInsertMode.PlayNext);
        _live.SetCurrent("s");
        _live.ClearQueue();
        var since = Since();
        _live.QueueInsert("s", ["v"], mode);
        Assert.False(since.TookOut(_kept));
        Assert.Equal("v a b c", Show(since.Onto(_kept)));
    }

    [Fact]
    public void What_the_viewer_puts_in_and_takes_out_again_does_not_come_back()
    {
        _live.ClearQueue();
        var since = Since();
        foreach (string file in new[] { "c", "new" }) // one that the session took out, and one that was never there
        {
            _live.QueueInsert("v", [file], QueueInsertMode.PlayNext);
            Assert.True(_live.RemoveMedia(file));
        }
        Assert.Equal("v a b", Show(since.Onto(_kept)));
    }

    private sealed class Counted : IEqualityComparer<string>
    {
        public int Looks { get; private set; }

        public bool Equals(string? one, string? other)
        {
            Looks++;
            return MediaPathComparer.Instance.Equals(one, other);
        }

        public int GetHashCode(string path)
        {
            Looks++;
            return MediaPathComparer.Instance.GetHashCode(path);
        }
    }

    /// <summary>The window stands still meanwhile, and a queue can have ten thousand entries.</summary>
    [Fact]
    public void Each_name_is_looked_at_a_few_times_however_long_the_queue_is()
    {
        const int Count = 10_000, Added = 2_000;
        string[] items = [.. Enumerable.Range(0, Count).Select(i => $"/films/{i}.mkv")];
        string[] added = [.. Enumerable.Range(0, Added).Select(i => $"/other/{i}.mkv")];
        var (kept, live, looks) = (new Playlist(items, items[0], sort: false), new Playlist(items, items[0], sort: false), new Counted());
        var since = new QueueChanges(live, row => row, looks);
        live.QueueInsert(items[0], added, QueueInsertMode.Append);
        live.QueueInsert(items[0], added[..100], QueueInsertMode.PlayNext);
        live.QueueInsert(items[0], added[100..200], QueueInsertMode.PlayNext);
        Assert.Equal(live.Items, since.Onto(kept)!.Items);
        live.ClearQueue();
        Assert.Equal([items[0]], since.Onto(kept)!.Items);
        Assert.InRange(looks.Looks, Count, 100 * (Count + Added));
    }

    /// <summary>The viewer has let that queue go.</summary>
    [Fact]
    public void What_waits_is_gone_once_the_viewer_took_it_out_also_when_they_add_it_again()
    {
        _live.SetCurrent("a");
        var since = Since();
        Assert.True(_live.RemoveMedia("v"));
        _live.QueueInsert("a", ["v"], QueueInsertMode.PlayNext);
        Assert.True(since.TookOut(_kept));
    }

    /// <summary>What plays stands in the queue twice, and the viewer clears the rest. The session has taken out what waits,
    /// which stands between the two.</summary>
    [Theory]
    [InlineData(1, "v a", null)]
    [InlineData(0, "a v", "a")]
    public void Of_two_entries_of_what_plays_the_one_that_plays_is_left(int plays, string expected, string? before)
    {
        Playlist kept = Playlist.Restore(["a", "v", "a", "b"], 1, [], RepeatMode.Off);
        Playlist live = Playlist.Restore(["a", "a", "b"], plays, [], RepeatMode.Off);
        var since = new QueueChanges(live, row => row);
        Assert.True(live.ClearQueue());
        Playlist changed = since.Onto(kept)!;
        Assert.Equal((expected, "v", before), (Show(changed), changed.Current, changed.PeekPrev));
    }

    /// <summary>The session took out one of two, and the viewer the other one.</summary>
    [Fact]
    public void Both_entries_of_a_name_go_when_the_viewer_takes_out_the_last_one()
    {
        Playlist Two() => Playlist.Restore(["b", "b", "a"], 2, [], RepeatMode.Off);
        var (kept, live) = (Two(), Two());
        live.Remove(1);
        var since = new QueueChanges(live, row => row);
        Assert.True(live.ClearQueue());
        Assert.Equal("a", Show(since.Onto(kept)));
    }

    /// <summary>A title of the session is chosen after it, and then the account gives it another location.</summary>
    [Fact]
    public void What_was_chosen_after_the_session_may_change_its_location()
    {
        var names = new Dictionary<string, string> { ["location-1"] = "title" };
        _live.QueueInsert("v", ["location-1"], QueueInsertMode.Append);
        var since = new QueueChanges(_live, row => names.GetValueOrDefault(row, row));
        _live.QueueInsert("v", ["location-1"], QueueInsertMode.PlayNext);
        names.Remove("location-1");
        names["location-2"] = "title";
        _live.Rename("location-1", "location-2");
        Assert.Equal("v location-2 a b c", Show(since.Onto(_kept)));
    }

    [Fact]
    public void A_file_of_the_session_that_the_viewer_only_moves_stays_out()
    {
        _live.QueueInsert("v", ["secret"], QueueInsertMode.PlayNext);
        var since = Since();
        _live.Reorder(1, 3);
        _live.QueueInsert("v", ["last"], QueueInsertMode.Append);
        Assert.Equal("v a b c last", Show(since.Onto(_kept)));
    }

    [Fact]
    public void What_is_to_play_next_does_so_although_the_session_has_cleared_the_queue()
    {
        _live.ClearQueue();
        var since = Since();
        _live.QueueInsert("v", ["next"], QueueInsertMode.PlayNext);
        _live.QueueInsert("v", ["last"], QueueInsertMode.Append);
        Assert.Equal("v next a b c last", Show(since.Onto(_kept)));
        _live.QueueInsert("v", ["b"], QueueInsertMode.PlayNext); // one that the session took out
        Assert.Equal("v b next a c last", Show(since.Onto(_kept)));
    }

    /// <summary>A title stands in the queue twice, and each has a location of its own.</summary>
    [Fact]
    public void Two_entries_of_one_title_keep_their_two_locations()
    {
        string[] items = ["v", "first", "second"];
        var (kept, live) = (new Playlist(items, "v", sort: false), new Playlist(items, "v", sort: false));
        var since = new QueueChanges(live, item => item == "v" || item == "last" ? item : "a title");
        live.QueueInsert("v", ["last"], QueueInsertMode.Append);
        Assert.Equal("v first second last", Show(since.Onto(kept)));
    }

    [Fact]
    public void An_entry_with_another_location_is_the_same_one()
    {
        var names = new Dictionary<string, string> { ["location-1"] = "a", ["location-2"] = "a" };
        _live.Rename("a", "location-1");
        var since = new QueueChanges(_live, row => names.GetValueOrDefault(row, row));
        _live.Rename("location-1", "location-2");
        Assert.Null(since.Onto(_kept));
        _live.QueueInsert("v", ["last"], QueueInsertMode.Append);
        Assert.Equal("v a b c last", Show(since.Onto(_kept)));
    }
}
