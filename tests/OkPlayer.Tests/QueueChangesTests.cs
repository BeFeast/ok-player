using OkPlayer.Core;

namespace OkPlayer.Tests;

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

    [Fact]
    public void An_order_of_the_viewer_counts_and_one_of_the_session_does_not()
    {
        _live.QueueInsert("v", ["secret"], QueueInsertMode.Append);
        _live.Reorder(1, 3); // v b c a secret
        var since = Since();
        _live.QueueInsert("v", ["last"], QueueInsertMode.Append);
        Assert.Equal("v a b c last", Show(since.Onto(_kept)));
        _live.Reorder(3, 1); // v a b c secret last
        _live.Reorder(3, 1); // v c a b secret last
        Assert.Equal("v c a b last", Show(since.Onto(_kept)));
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
        Assert.Equal(Played(_live), Played(changed));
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
