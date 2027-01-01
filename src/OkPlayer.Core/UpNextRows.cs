using System;
using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.ComponentModel;
using System.IO;

namespace OkPlayer.Core;

/// <summary>What one place in Up Next shows.</summary>
/// <param name="Index">The entry's index in the playlist.</param>
/// <param name="Hint">What the tooltip says: the path or address, or the title of an entry that has neither to show.</param>
/// <param name="IsNext">Played after the current one, in play order.</param>
/// <param name="IsWatched">Seen before.</param>
public sealed record UpNextEntry(
    int Index, string Title, string Hint, bool IsCurrent = false, bool IsNext = false, bool IsWatched = false,
    bool CanMoveUp = false, bool CanMoveDown = false, bool CanPlayNext = false, bool CanRemove = false);

/// <summary>A place in Up Next. It stays where it is and shows another entry when the queue changes, so a long list
/// need not be built again for the next song.</summary>
public sealed class UpNextRow : INotifyPropertyChanged
{
    private static readonly PropertyChangedEventArgs Everything = new(string.Empty);
    private UpNextEntry _entry;

    internal UpNextRow(UpNextEntry entry) => _entry = entry;

    /// <summary>The row shows something else now. Raised for all properties at once.</summary>
    public event PropertyChangedEventHandler? PropertyChanged;

    public int Index => _entry.Index;
    public string Title => _entry.Title;
    public string Hint => _entry.Hint;
    public bool CanMoveUp => _entry.CanMoveUp;
    public bool CanMoveDown => _entry.CanMoveDown;
    public bool CanPlayNext => _entry.CanPlayNext;
    public bool CanRemove => _entry.CanRemove;

    public bool IsCurrent => _entry.IsCurrent;
    public bool HasNextBadge => _entry.IsNext && !_entry.IsCurrent;
    // The mark in front, one of three: playing (IsCurrent), a check, or an empty circle.
    public bool HasCheck => _entry.IsWatched && !_entry.IsCurrent;
    public bool HasCircle => !_entry.IsWatched && !_entry.IsCurrent;
    public double Opacity => HasCheck ? 0.55 : 1.0;

    internal bool Show(UpNextEntry entry)
    {
        if (_entry == entry)
            return false;
        _entry = entry;
        PropertyChanged?.Invoke(this, Everything);
        return true;
    }
}

/// <summary>The rows of Up Next: the entries of the playlist the search shows, in order. Used from one thread.</summary>
/// <param name="titleOf">The title of an entry whose address does not name it, or null.</param>
/// <param name="isWatched">Whether an entry was seen before.</param>
/// <param name="labelOf">Words for the row of an entry without a title, in place of a piece of its address. The tooltip
/// still has the address: many rows may have the same words.</param>
public sealed class UpNextRows(QueueSearch search, Func<string, string?> titleOf, Func<string, bool> isWatched,
    Func<string, string?>? labelOf = null)
    : ObservableCollection<UpNextRow>
{
    /// <summary>From this many new or surplus rows on, the view hears of one change instead of each.</summary>
    internal const int Bulk = 32;

    private Playlist? _list;
    private string _text = string.Empty;

    /// <summary>The last <see cref="Show"/> ended the search, because it was for another list or there is nothing to
    /// search.</summary>
    public bool SearchCleared { get; private set; }

    /// <summary>What an entry is called.</summary>
    public string TitleOf(string path) => titleOf(path) ?? NameOf(path);

    private string NameOf(string path) => labelOf?.Invoke(path) ?? Path.GetFileNameWithoutExtension(path);

    /// <summary>Show the list as it is now. Call it after every change of the list, its cursor or the search.</summary>
    /// <returns>True when the rows are of another list or another search, which is read from the top.</returns>
    public bool Show(Playlist? list) => Show(list, list?.PeekNextIndex);

    /// <summary>Show the queue with the transport's exact next playable occurrence.</summary>
    public bool Show(Playlist? list, int? nextIndex)
    {
        SearchCleared = search.Show(list);
        bool other = !ReferenceEquals(list, _list) || search.Text != _text;
        (_list, _text) = (list, search.Text);

        int count = search.Rows.Count, kept = Math.Min(count, Count);
        int current = list?.CurrentIndex ?? -1;
        for (int row = 0; row < kept; row++)
            Items[row].Show(Entry(row));

        if (Math.Abs(count - Count) < Bulk)
        {
            while (Count > count)
                RemoveAt(Count - 1);
            for (int row = kept; row < count; row++)
                Add(new UpNextRow(Entry(row)));
        }
        else
        {
            var rows = (List<UpNextRow>)Items;
            rows.RemoveRange(kept, rows.Count - kept);
            for (int row = kept; row < count; row++)
                rows.Add(new UpNextRow(Entry(row)));
            OnPropertyChanged(new PropertyChangedEventArgs(nameof(Count)));
            OnPropertyChanged(new PropertyChangedEventArgs("Item[]"));
            OnCollectionChanged(new NotifyCollectionChangedEventArgs(NotifyCollectionChangedAction.Reset));
        }
        return other;

        UpNextEntry Entry(int row)
        {
            int index = search.Rows[row];
            string path = list!.Items[index];
            string? title = titleOf(path);
            return new UpNextEntry(
                index, title ?? NameOf(path), title ?? path,
                IsCurrent: index == current,
                IsNext: index == nextIndex,
                IsWatched: isWatched(path),
                CanMoveUp: row > 0,
                CanMoveDown: row < count - 1,
                CanPlayNext: current >= 0 && index != current && index != current + 1,
                CanRemove: list.Count > 1 && index != current);
        }
    }

    /// <summary>The row that shows this entry of the playlist, or -1 when the search hides it.</summary>
    public int RowOf(int index)
    {
        for (int row = 0; row < Count; row++)
            if (this[row].Index == index)
                return row;
        return -1;
    }
}
