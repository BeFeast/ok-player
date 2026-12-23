using OkPlayer.Core;

namespace OkPlayer.Tests;

public class QueueSearchTests
{
    private static Playlist List(params string[] items) => new(items, items[0], sort: false);

    private static QueueSearch Search(int restMs = 1) =>
        new((text, path) => path.Contains(text)) { Rest = TimeSpan.FromMilliseconds(restMs) };

    [Fact]
    public async Task TheRowsAreTheMatchingEntries()
    {
        var search = Search();
        var list = List("a1", "b", "a2");
        search.Show(list);
        Assert.Equal(new[] { 0, 1, 2 }, search.Rows);

        Assert.True(await search.Type("a"));
        Assert.False(search.Show(list));

        Assert.Equal(new[] { 0, 2 }, search.Rows);
    }

    [Fact]
    public async Task AnotherList_ClearsTheSearch_AlsoOneStillBeingTyped()
    {
        var search = Search(restMs: 100);
        search.Show(List("a", "b"));
        await search.Type("a");
        Task<bool> typing = search.Type("ab");

        Assert.True(search.Show(List("x", "y"))); // as when a playlist file is opened

        Assert.Equal("", search.Text);
        Assert.Equal(new[] { 0, 1 }, search.Rows);
        Assert.False(await typing);
        Assert.Equal("", search.Text);
    }

    [Fact]
    public async Task Typing_CountsOnceItRests_AndClearingAtOnce()
    {
        var search = Search(restMs: 300);
        search.Show(List("abc", "b"));

        Task<bool>[] letters = [search.Type("a"), search.Type("ab"), search.Type("abc")];

        Assert.Equal(new[] { false, false, true }, await Task.WhenAll(letters));
        Assert.Equal("abc", search.Text);
        Assert.False(await search.Type("abc"));
        Task<bool> clear = search.Type("");
        Assert.True(clear.IsCompletedSuccessfully && await clear);
    }

    [Fact]
    public async Task MovingInAFilteredList_SwapsTheRowsThatAreShown()
    {
        var search = Search();
        var list = List("x0", "a1", "x2", "x3", "a4", "x5");
        search.Show(list);
        await search.Type("a");
        search.Show(list);

        Assert.Null(search.Beside(1, -1)); // hidden rows around them are no place to go
        Assert.Null(search.Beside(4, +1));
        Assert.True(list.Reorder(1, search.Beside(1, +1)!.Value));
        Assert.Equal(new[] { "x0", "x2", "x3", "a4", "a1", "x5" }, list.Items);
        search.Show(list);
        Assert.Equal(new[] { "a4", "a1" }, search.Rows.Select(i => list.Items[i]));

        Assert.True(list.Reorder(4, search.Beside(4, -1)!.Value));
        search.Show(list);
        Assert.Equal(new[] { "a1", "a4" }, search.Rows.Select(i => list.Items[i]));
    }
}
