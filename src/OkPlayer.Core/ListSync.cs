using System.Collections.ObjectModel;

namespace OkPlayer.Core;

/// <summary>Brings the rows a list shows in line with new data. Rows that stay keep their object, and with it the
/// focus, the scroll position and the picture.</summary>
public static class ListSync
{
    /// <param name="key">Names a row; each at most once in <paramref name="wanted"/>.</param>
    /// <param name="update">Gives a row that stays its new data.</param>
    public static void Apply<TRow, TItem>(ObservableCollection<TRow> rows, IReadOnlyList<TItem> wanted,
        Func<TRow, string> rowKey, Func<TItem, string> key, Func<TItem, TRow> create, Action<TRow, TItem> update)
    {
        var keys = wanted.Select(key).ToHashSet();
        for (int i = rows.Count - 1; i >= 0; i--)
            if (!keys.Contains(rowKey(rows[i])))
                rows.RemoveAt(i);
        var known = rows.Select(rowKey).ToHashSet();
        for (int i = 0; i < wanted.Count; i++)
        {
            int at = known.Contains(key(wanted[i])) ? i : rows.Count; // a new row is not looked for in a long list
            while (at < rows.Count && rowKey(rows[at]) != key(wanted[i]))
                at++;
            if (at == rows.Count)
            {
                rows.Insert(i, create(wanted[i]));
                continue;
            }
            if (at != i)
                rows.Move(at, i);
            update(rows[i], wanted[i]);
        }
    }
}
