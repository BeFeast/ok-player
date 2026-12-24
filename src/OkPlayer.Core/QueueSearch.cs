using System;
using System.Collections.Generic;
using System.Threading.Tasks;

namespace OkPlayer.Core;

/// <summary>The search over Up Next: which entries of the playlist are shown, and what is next to what among them.
/// Used from one thread.</summary>
/// <param name="matches">Whether an entry (second) matches the text (first).</param>
public sealed class QueueSearch(Func<string, string, bool> matches)
{
    private Playlist? _list;
    private List<int> _rows = [];
    private int _typed;

    /// <summary>How long the typing must rest. Showing a long list is slow, so not every letter does it.</summary>
    internal TimeSpan Rest { get; init; } = TimeSpan.FromMilliseconds(200);

    /// <summary>The text the rows are chosen by.</summary>
    public string Text { get; private set; } = string.Empty;

    /// <summary>The indexes in the playlist of the entries to show.</summary>
    public IReadOnlyList<int> Rows => _rows;

    /// <summary>Choose the rows of <paramref name="list"/>. True when the search was cleared, because it was for
    /// another list or there is nothing to search.</summary>
    public bool Show(Playlist? list)
    {
        bool cleared = !ReferenceEquals(list, _list) || list is not { Count: > 1 };
        _list = list;
        if (cleared)
        {
            _typed++;
            Text = string.Empty;
        }
        _rows = [];
        for (int i = 0; i < (list?.Count ?? 0); i++)
            if (Text.Length == 0 || matches(Text, list!.Items[i]))
                _rows.Add(i);
        return cleared;
    }

    /// <summary>The user changed the text. True when it now counts and the rows must be shown again; false when
    /// more was typed meanwhile. An emptied search counts at once.</summary>
    public async Task<bool> Type(string text)
    {
        int typed = ++_typed;
        if (text.Length > 0)
            await Task.Delay(Rest);
        if (typed != _typed || text == Text)
            return false;
        Text = text;
        return true;
    }

    /// <summary>The playlist index of the shown row above (-1) or below (+1) another one, or null at the end.</summary>
    public int? Beside(int index, int step)
    {
        int row = _rows.BinarySearch(index); // they are in order
        return row >= 0 && row + step >= 0 && row + step < _rows.Count ? _rows[row + step] : null;
    }
}
