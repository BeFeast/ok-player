using System.Collections.Specialized;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The rows of Up Next, and how much of a long list a change touches.</summary>
public class UpNextRowsTests
{
    private const int Long = 10_000;

    private readonly QueueSearch _search = new((text, path) => path.Contains(text)) { Rest = TimeSpan.Zero };
    private readonly HashSet<string> _watched = [];
    private readonly UpNextRows _rows;
    private readonly List<NotifyCollectionChangedAction> _collection = [];
    private int _changedRows;

    public UpNextRowsTests()
    {
        _rows = new UpNextRows(_search, path => path == "stream://1/file" ? "A film" : null, _watched.Contains);
        _rows.CollectionChanged += (_, change) => _collection.Add(change.Action);
    }

    private static Playlist List(params string[] items) => new(items, items[0], sort: false);

    private static Playlist LongList() => List([.. Enumerable.Range(0, Long).Select(i => $"/music/{i:00000}.flac")]);

    /// <summary>Show the list, and count from now on what the next changes touch.</summary>
    private void Watch(Playlist list)
    {
        _rows.Show(list);
        foreach (var row in _rows)
            row.PropertyChanged += (_, _) => _changedRows++;
        _collection.Clear();
    }

    /// <summary>What the rows say must be what a list built from nothing would say.</summary>
    private void AssertLikeNew(Playlist list)
    {
        var fresh = new UpNextRows(_search, _ => null, _watched.Contains);
        fresh.Show(list);
        static object Said(UpNextRow r) => (r.Index, r.Title, r.Hint, r.IsCurrent, r.HasNextBadge, r.HasCheck, r.HasCircle,
            r.CanMoveUp, r.CanMoveDown, r.CanPlayNext, r.CanRemove);
        Assert.Equal(fresh.Select(Said), _rows.Select(Said));
    }

    [Fact]
    public void A_row_says_what_can_be_done_with_its_entry()
    {
        var list = List("/m/a.flac", "/m/b.flac", "/m/c.flac", "/m/d.flac");
        list.SetCurrent("/m/b.flac");
        _watched.UnionWith(["/m/a.flac", "/m/b.flac"]);
        _rows.Show(list);

        Assert.Equal(["a", "b", "c", "d"], _rows.Select(r => r.Title));
        Assert.Equal("/m/a.flac", _rows[0].Hint);
        Assert.Equal([false, true, false, false], _rows.Select(r => r.IsCurrent));
        Assert.Equal([false, false, true, false], _rows.Select(r => r.HasNextBadge));
        Assert.Equal([true, false, false, false], _rows.Select(r => r.HasCheck)); // the playing mark goes first
        Assert.Equal([false, false, true, true], _rows.Select(r => r.HasCircle));
        Assert.Equal([0.55, 1, 1, 1], _rows.Select(r => r.Opacity));
        Assert.Equal([false, true, true, true], _rows.Select(r => r.CanMoveUp));
        Assert.Equal([true, true, true, false], _rows.Select(r => r.CanMoveDown));
        Assert.Equal([true, false, false, true], _rows.Select(r => r.CanPlayNext));
        Assert.Equal([true, false, true, true], _rows.Select(r => r.CanRemove));
    }

    [Fact]
    public void An_entry_that_only_has_a_label_keeps_its_address_in_the_tooltip()
    {
        string? title = null;
        var rows = new UpNextRows(_search, path => path == "https://v/1" ? title : null, _ => false,
            path => path.StartsWith("https://") ? "A video" : null);
        var list = List("https://v/1", "https://v/2", "/m/b.flac");
        rows.Show(list);
        Assert.Equal([("A video", "https://v/1"), ("A video", "https://v/2"), ("b", "/m/b.flac")], rows.Select(r => (r.Title, r.Hint)));
        Assert.Equal("A video", rows.TitleOf("https://v/2"));

        title = "Winter tide"; // it is known by now
        rows.Show(list);
        Assert.Equal(("Winter tide", "Winter tide"), (rows[0].Title, rows[0].Hint));
    }

    [Fact]
    public void An_entry_with_a_title_of_its_own_does_not_show_its_address()
    {
        _rows.Show(List("stream://1/file", "/m/b.flac"));
        Assert.Equal(("A film", "A film"), (_rows[0].Title, _rows[0].Hint));
        Assert.Equal("A film", _rows.TitleOf("stream://1/file"));
        Assert.Equal("b", _rows.TitleOf("/m/b.flac"));
    }

    [Fact]
    public void The_next_song_of_a_long_list_changes_a_handful_of_rows()
    {
        var list = LongList();
        list.SetCurrent(list.Items[5000]);
        Watch(list);

        for (int song = 1; song <= 3; song++)
        {
            _watched.Add(list.Current!);
            list.Next();
            Assert.False(_rows.Show(list));
        }

        Assert.Empty(_collection);
        Assert.InRange(_changedRows, 3, 12);
        AssertLikeNew(list);
    }

    [Fact]
    public void Moving_an_entry_changes_the_rows_between_and_keeps_the_places()
    {
        var list = LongList();
        Watch(list);
        UpNextRow[] places = [.. _rows];

        Assert.True(list.Reorder(700, 699));
        Assert.False(_rows.Show(list));

        Assert.Equal(2, _changedRows);
        Assert.Empty(_collection);
        Assert.Equal(places, _rows);
        Assert.Equal(["00700", "00699"], _rows.Skip(699).Take(2).Select(r => r.Title));
        AssertLikeNew(list);
    }

    [Fact]
    public void Adding_and_removing_an_entry_touch_only_the_end_of_the_collection()
    {
        var list = LongList();
        Watch(list);
        list.Remove(10);
        _rows.Show(list);
        Assert.Equal([NotifyCollectionChangedAction.Remove], _collection);
        AssertLikeNew(list);

        list.QueueInsert(list.Current!, ["/other/x.flac"], QueueInsertMode.PlayNext);
        _rows.Show(list);
        Assert.Equal([NotifyCollectionChangedAction.Remove, NotifyCollectionChangedAction.Add], _collection);
        Assert.True(_rows[1].HasNextBadge);
        AssertLikeNew(list);
    }

    [Fact]
    public async Task A_new_long_list_and_a_search_in_it_are_one_change_for_the_view()
    {
        var list = LongList();
        Assert.True(_rows.Show(list));
        Assert.Equal([NotifyCollectionChangedAction.Reset], _collection);
        Assert.Equal(Long, _rows.Count);
        Assert.False(_rows.Show(list));

        _collection.Clear();
        Assert.True(await _search.Type("0099"));
        Assert.True(_rows.Show(list)); // read from the top
        Assert.False(_rows.SearchCleared);
        Assert.Equal([NotifyCollectionChangedAction.Reset], _collection);
        Assert.Equal(list.Items.Count(path => path.Contains("0099")), _rows.Count);
        Assert.False(_rows[0].CanMoveUp);
        Assert.False(_rows[^1].CanMoveDown);
        AssertLikeNew(list);

        Assert.Equal(0, _rows.RowOf(_rows[0].Index));
        Assert.Equal(_rows.Count - 1, _rows.RowOf(_rows[^1].Index));
        Assert.Equal(-1, _rows.RowOf(1)); // hidden

        _rows.Show(null);
        Assert.Empty(_rows);
        Assert.True(_rows.SearchCleared);
    }

    [Fact]
    public void Shuffle_marks_the_entry_that_really_comes_next()
    {
        var list = LongList();
        Watch(list);
        list.Shuffle = true;
        _rows.Show(list);
        Assert.Equal(list.PeekNext, Assert.Single(_rows, r => r.HasNextBadge).Hint);
        list.Shuffle = false;
        list.Repeat = RepeatMode.All;
        list.SetCurrent(list.Items[^1]);
        _rows.Show(list);
        Assert.True(_rows[0].HasNextBadge);
    }
}
