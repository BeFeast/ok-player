using System.Collections.ObjectModel;
using System.Collections.Specialized;
using OkPlayer.Core;

namespace OkPlayer.Tests;

public sealed class ListSyncTests
{
    private sealed class Row(string key)
    {
        public string Key => key;
        public int Data;
    }

    private static void Apply(ObservableCollection<Row> rows, params (string Key, int Data)[] wanted) =>
        ListSync.Apply(rows, wanted, row => row.Key, item => item.Key,
            item => new Row(item.Key) { Data = item.Data }, (row, item) => row.Data = item.Data);

    [Theory]
    [InlineData("abc", "abc", 0)]
    [InlineData("abc", "ac", 1)]    // one video was hidden
    [InlineData("abc", "abcde", 2)] // more were loaded
    [InlineData("abc", "cab", 1)]
    [InlineData("abc", "xbz", 4)]
    [InlineData("abc", "", 3)]
    [InlineData("", "ab", 2)]
    public void Only_what_differs_is_touched(string before, string after, int changes)
    {
        var rows = new ObservableCollection<Row>(before.Select(c => new Row($"{c}")));
        var old = rows.ToDictionary(row => row.Key);
        int seen = 0;
        rows.CollectionChanged += (_, e) =>
        {
            Assert.NotEqual(NotifyCollectionChangedAction.Reset, e.Action);
            seen++;
        };

        Apply(rows, [.. after.Select((c, i) => ($"{c}", i + 1))]);

        Assert.Equal(after, string.Concat(rows.Select(row => row.Key)));
        Assert.Equal(Enumerable.Range(1, after.Length), rows.Select(row => row.Data));
        Assert.All(rows.Where(row => old.ContainsKey(row.Key)), row => Assert.Same(old[row.Key], row));
        Assert.Equal(changes, seen);
    }
}
