using System;
using System.Collections.Generic;

namespace OkPlayer.Core;

/// <summary>How the playlist behaves at its ends.</summary>
public enum RepeatMode
{
    Off, // stop at the last item
    One, // replay the current item on auto-advance
    All, // wrap around (last → first, first → last)
}

/// <summary>Where newly queued media lands relative to the current item.</summary>
public enum QueueInsertMode
{
    Append,
    PlayNext,
}

/// <summary>
/// A per-window playlist: the folder's files in natural order, a cursor, and the play modes (repeat,
/// shuffle). Navigation reads the neighbour in the active <em>play order</em> (shuffled or natural), wrapping
/// when Repeat=All; auto-advance additionally honours Repeat=One by replaying the current file. The cursor
/// moves only through SetCurrent, so a caller can peek-then-open without ever desyncing. Pure/testable.
/// </summary>
public sealed class Playlist
{
    private readonly List<string> _items;  // files, natural-sorted (stable identity order)
    private List<int> _order;              // playback order: indices into _items (identity unless shuffled)
    private readonly Random _rng;
    private readonly IEqualityComparer<string> _paths = MediaPathComparer.Instance;
    private bool _shuffle;
    private int _steppedTo = -1; // where auto-advance goes over entries that cannot open

    /// <summary>Build a playlist from a set of paths, cursor on <paramref name="current"/>. <paramref name="sort"/>
    /// natural-sorts the items (the folder case); pass false to keep the given order (an .m3u's order matters).</summary>
    public Playlist(IEnumerable<string> items, string current, bool sort = true) : this(items, current, new Random(), sort) { }

    // Seam for deterministic shuffle tests, and for counting how often paths are compared.
    internal Playlist(IEnumerable<string> items, string current, Random rng, bool sort = true,
        IEqualityComparer<string>? paths = null)
    {
        _paths = paths ?? _paths;
        _items = new List<string>(items);
        if (sort)
            _items.Sort(NaturalComparer.Instance);
        _rng = rng;
        CurrentIndex = IndexOf(current);
        Origin = QueueOrigin.Among(_items);
        _order = new List<int>();
        RebuildOrder();
    }

    // A list as it was left; see Restore.
    private Playlist(List<string> items, int index, IReadOnlyList<int> shuffledOrder)
    {
        _items = items;
        _rng = new Random();
        CurrentIndex = index;
        Origin = QueueOrigin.Among(items);
        _shuffle = shuffledOrder.Count > 0;
        _order = new List<int>();
        if (_shuffle)
            _order.AddRange(shuffledOrder);
        else
            RebuildOrder();
    }

    /// <summary>A list as an earlier start left it: the same entry even among duplicates, and the same play order
    /// instead of a new shuffle.</summary>
    /// <param name="shuffledOrder">What <see cref="ShuffledOrder"/> was.</param>
    public static Playlist Restore(
        IEnumerable<string> items, int index, IReadOnlyList<int> shuffledOrder, RepeatMode repeat) =>
        new(new List<string>(items), index, shuffledOrder) { Repeat = repeat };

    /// <summary>The indices of <see cref="Items"/> in the order they play in when shuffled, otherwise empty.</summary>
    public IReadOnlyList<int> ShuffledOrder => _shuffle ? _order : Array.Empty<int>();

    public IReadOnlyList<string> Items => _items;
    public int Count => _items.Count;
    public int CurrentIndex { get; private set; } // index into _items, or -1
    public RepeatMode Repeat
    {
        get => _repeat;
        set
        {
            if (_repeat == value)
                return;
            Follower?.Repeats(value);
            _repeat = value;
        }
    }

    private RepeatMode _repeat = RepeatMode.Off;

    /// <summary>Is told whatever is done to the list, before it is. Not what plays.</summary>
    internal QueueChanges? Follower { get; set; }

    /// <summary>What the list was made of. Until somebody who knows says so, only whether one folder has all of
    /// it.</summary>
    public QueueOrigin Origin { get; set; }

    /// <summary>Shuffle the play order (current file stays first); turning it off restores natural order.</summary>
    public bool Shuffle
    {
        get => _shuffle;
        set
        {
            if (_shuffle == value)
                return;
            Follower?.Shuffles(value);
            _shuffle = value;
            RebuildOrder();
        }
    }

    public string? Current => CurrentIndex >= 0 && CurrentIndex < _items.Count ? _items[CurrentIndex] : null;

    /// <summary>The next path in play order without moving the cursor (wraps when Repeat=All), or null at the
    /// end. Repeat=One does not affect manual next — see <see cref="AutoAdvanceTarget"/>.</summary>
    public string? PeekNext => PeekNextIndex is int index ? _items[index] : null;
    public string? PeekPrev => Neighbour(-1) is int index ? _items[index] : null;
    internal int? PeekNextIndex => Neighbour(+1);
    public bool HasNext => PeekNext is not null;
    public bool HasPrev => PeekPrev is not null;

    /// <summary>What to play when the current file ends: the same file when Repeat=One, otherwise PeekNext.</summary>
    public string? AutoAdvanceTarget => Repeat == RepeatMode.One ? Current : PeekNext;

    /// <summary><see cref="AutoAdvanceTarget"/>, going over entries that cannot open. When a repeated list has no other, the
    /// current one plays again.</summary>
    public string? AutoAdvanceOver(Func<string, bool> cannotOpen)
    {
        _steppedTo = -1;
        int from = _order.IndexOf(CurrentIndex);
        if (Repeat == RepeatMode.One || from < 0)
            return AutoAdvanceTarget;
        for (int step = 1; step <= _order.Count; step++)
        {
            bool wraps = from + step >= _order.Count;
            if (wraps && Repeat != RepeatMode.All)
                return null;
            int index = _order[(from + step) % _order.Count];
            if (index != CurrentIndex && cannotOpen(_items[index]))
                continue;
            if (!wraps)
                _steppedTo = index;
            return _items[index];
        }
        return null;
    }

    /// <summary>Advance the cursor to the next item and return it (null at the end). Equivalent to opening PeekNext.</summary>
    public string? Next() { var n = PeekNext; if (n is not null) SetCurrent(n); return n; }
    public string? Prev() { var p = PeekPrev; if (p is not null) SetCurrent(p); return p; }

    /// <summary>Add media to the queue, either at the end or immediately after the current item. Existing
    /// entries selected for Play Next move to that slot; Append skips entries that are already queued.</summary>
    public int? QueueInsert(string current, IEnumerable<string> additions, QueueInsertMode mode)
    {
        // Both lists can hold thousands of files, so they are compared through sets.
        var selected = new List<string>();
        var known = new HashSet<string>(_paths);
        foreach (string addition in additions)
            if (!string.IsNullOrWhiteSpace(addition) && !SamePath(addition, current) && known.Add(addition))
                selected.Add(addition);
        if (selected.Count == 0)
            return null;

        bool hadCurrent = IndexOf(current) >= 0;
        if (!hadCurrent)
        {
            _items.Insert(0, current);
            OfFolder = false;
        }
        List<int>? order = null;

        if (mode == QueueInsertMode.Append)
        {
            selected.RemoveAll(new HashSet<string>(_items, _paths).Contains);
            if (selected.Count == 0)
                return null;
            Follower?.PutsIn(selected, next: false, IndexOf(current));
            if (_shuffle && hadCurrent)
            {
                // Behind the rest, so that what has played does not come again, and shuffled among themselves.
                int[] added = [.. System.Linq.Enumerable.Range(_items.Count, selected.Count)];
                _rng.Shuffle(added);
                order = [.. _order, .. added];
            }
            _items.AddRange(selected);
            Origin = Origin.With(selected, current);
            OfFolder = false;
        }
        else
        {
            var queued = new HashSet<string>(_items, _paths);
            List<string> added = selected.FindAll(path => !queued.Contains(path));
            Origin = Origin.With(added, current);
            OfFolder &= added.Count == 0;
            Follower?.PutsIn(selected, next: true, IndexOf(current));
            if (_shuffle && hadCurrent)
                order = OrderWithNext(IndexOf(current), known, selected.Count);
            _items.RemoveAll(known.Contains);
            int currentIndex = IndexOf(current);
            _items.InsertRange(Math.Max(0, currentIndex) + 1, selected);
        }

        CurrentIndex = IndexOf(current);
        if (order is null)
            RebuildOrder();
        else
            _order = order;
        return selected.Count;
    }

    /// <summary>The shuffled order once <paramref name="count"/> entries stand after the current one: they play next,
    /// and the rest goes on as it was shuffled. As <c>shuffled_after_insert</c> of the shared core.</summary>
    /// <param name="current">The index of the current entry now, before the change.</param>
    /// <param name="moved">The entries that leave their places.</param>
    private List<int> OrderWithNext(int current, HashSet<string> moved, int count)
    {
        var places = new int[_items.Count]; // where each entry goes, or -1
        int place = 0;
        for (int i = 0; i < _items.Count; i++)
            places[i] = moved.Contains(_items[i]) ? -1 : i > current ? count + place++ : place++;
        var order = new List<int>(place + count);
        foreach (int i in _order)
        {
            if (places[i] < 0)
                continue;
            order.Add(places[i]);
            for (int added = 1; i == current && added <= count; added++)
                order.Add(places[i] + added);
        }
        return order;
    }

    /// <summary>Move an entry that has played to the end, so that it plays once more.</summary>
    /// <returns>False, and nothing changed, when it is not here, plays now or is still to come.</returns>
    public bool PlayAgainAtEnd(string path)
    {
        int now = _order.IndexOf(CurrentIndex), from = -1;
        for (int place = 0; now >= 0 && place < _order.Count; place++)
        {
            if (!SamePath(_items[_order[place]], path))
                continue;
            if (place >= now)
                return false;
            from = _order[place];
        }
        if (from < 0)
            return false;
        Follower?.PlaysAgain(from);
        _items.Add(_items[from]);
        _items.RemoveAt(from);
        _order.Remove(from);
        for (int place = 0; place < _order.Count; place++)
            if (_order[place] > from)
                _order[place]--;
        _order.Add(_items.Count - 1);
        if (CurrentIndex > from)
            CurrentIndex--;
        _steppedTo = -1;
        return true;
    }

    public bool Contains(string path) => IndexOf(path) >= 0;

    /// <summary>Move the item at <paramref name="from"/> so it sits at <paramref name="to"/> after removal,
    /// keeping the cursor on the same item.</summary>
    public bool Reorder(int from, int to) => Reorder(from, to, next: false);

    private bool Reorder(int from, int to, bool next)
    {
        if (from < 0 || from >= _items.Count || from == to)
            return false;

        int target = Math.Clamp(to, 0, _items.Count - 1);
        Follower?.Moves(from, target, next);
        string item = _items[from];
        _items.RemoveAt(from);
        _items.Insert(target, item);
        if (CurrentIndex == from)
            CurrentIndex = target;
        else
        {
            if (CurrentIndex > from) CurrentIndex--;
            if (CurrentIndex >= target) CurrentIndex++;
        }
        RebuildOrder();
        return true;
    }

    /// <summary>Move an existing queued item directly after the current one.</summary>
    public bool PlayNext(int index)
    {
        if (CurrentIndex < 0 || index < 0 || index >= _items.Count ||
            index == CurrentIndex || index == CurrentIndex + 1)
            return false;
        int target = index < CurrentIndex ? CurrentIndex : CurrentIndex + 1;
        return Reorder(index, target, next: true);
    }

    /// <summary>Remove a queued item. The playing item and the last remaining item are protected.</summary>
    public bool Remove(int index)
    {
        if (_items.Count <= 1 || index < 0 || index >= _items.Count || index == CurrentIndex)
            return false;
        Follower?.TakesOut(index);
        _items.RemoveAt(index);
        if (CurrentIndex > index)
            CurrentIndex--;
        RebuildOrder();
        return true;
    }

    /// <summary>Remove every entry of a file that is gone, except the playing one and the last remaining one.</summary>
    public bool RemoveMedia(string path)
    {
        bool removed = false;
        for (int index = _items.Count - 1; index >= 0; index--)
            removed |= SamePath(_items[index], path) && Remove(index);
        return removed;
    }

    /// <summary>What plays when the current entry and all of <paramref name="gone"/> open no more: the next one that is not of
    /// them. Null when there is none.</summary>
    public string? NextWithout(IReadOnlySet<string> gone)
    {
        int from = _order.IndexOf(CurrentIndex);
        for (int step = 1; from >= 0 && step < _order.Count; step++)
        {
            if (from + step >= _order.Count && Repeat != RepeatMode.All)
                return null;
            int index = _order[(from + step) % _order.Count];
            if (gone.Contains(_items[index]))
                continue;
            _steppedTo = index;
            return _items[index];
        }
        return null;
    }

    /// <summary>Take these out, also the current one: then the next entry that is left is current, or the last one before it when
    /// none follows. The others keep their places in the play order, so what has played does not come again.</summary>
    /// <returns>Whether the queue can go on with the entry that is current now, which had not had its turn.</returns>
    public bool Withdraw(IReadOnlySet<string> gone)
    {
        Follower?.Withdraws(gone);
        int now = _order.IndexOf(CurrentIndex), current = CurrentIndex;
        bool follows = false;
        if (now >= 0 && gone.Contains(_items[current]))
        {
            List<int> before = _order[..now].FindAll(Stays), after = _order[(now + 1)..].FindAll(Stays);
            follows = after.Count > 0 || (before.Count > 0 && Repeat == RepeatMode.All);
            current = after.Count > 0 ? after[0] : before.Count == 0 ? -1 : follows ? before[0] : before[^1];
        }
        var places = new int[_items.Count]; // where each entry goes
        for (int i = 0, place = 0; i < places.Length; i++)
            places[i] = Stays(i) ? place++ : -1;
        _order = _order.FindAll(Stays).ConvertAll(i => places[i]);
        _items.RemoveAll(gone.Contains);
        CurrentIndex = current < 0 ? -1 : places[current];
        _steppedTo = -1;
        return follows;

        bool Stays(int index) => !gone.Contains(_items[index]);
    }

    /// <summary>The player has made it of the folder of the file that was opened, and nothing was put into it since. Opening
    /// one of its files would make the same again.</summary>
    public bool OfFolder { get; set; }

    /// <summary>Give an entry another address. It stays where it is, in the play order too. False when it is not in
    /// the list.</summary>
    public bool Rename(string from, string to)
    {
        int index = IndexOf(from);
        if (index < 0)
            return false;
        _items[index] = to;
        Follower?.Renames(from, to);
        return true;
    }

    /// <summary>Remove every queued item except the playing item.</summary>
    public bool ClearQueue()
    {
        if (_items.Count <= 1 || CurrentIndex < 0 || CurrentIndex >= _items.Count)
            return false;
        Follower?.Clears();
        string current = _items[CurrentIndex];
        _items.Clear();
        _items.Add(current);
        CurrentIndex = 0;
        RebuildOrder();
        return true;
    }

    /// <summary>Map a drop before/after a visible row to the destination index expected by <see cref="Reorder"/>.</summary>
    public static int? DropTargetIndex(int sourceIndex, int rowIndex, bool dropAfter)
    {
        if (sourceIndex < 0 || rowIndex < 0 || sourceIndex == rowIndex)
            return null;
        int target = (dropAfter, sourceIndex < rowIndex) switch
        {
            (false, true) => rowIndex - 1,
            (false, false) => rowIndex,
            (true, true) => rowIndex,
            (true, false) => rowIndex + 1,
        };
        return target == sourceIndex ? null : target;
    }

    /// <summary>Re-point the cursor at <paramref name="path"/> if present (case-insensitive). A sequential
    /// step keeps the order; jumping elsewhere while shuffled re-shuffles the remaining order (new current
    /// first) so a click never skips the files between, and a forward wrap reshuffles the next cycle.</summary>
    public bool SetCurrent(string path, int? stepIndex = null, int direction = 0)
    {
        int index = stepIndex.GetValueOrDefault(-1);
        bool stepped = index >= 0 && index < Count && SamePath(path, _items[index]);
        int i = stepped ? index : IndexOf(path), steppedTo = _steppedTo;
        _steppedTo = -1;
        if (i < 0 || i == CurrentIndex)
            return i >= 0; // not found → false; already current → no-op
        if (_shuffle && CurrentIndex >= 0)
        {
            int oldPos = _order.IndexOf(CurrentIndex);
            bool sequential = stepped || i == steppedTo || oldPos >= 0 &&
                ((oldPos + 1 < _order.Count && _order[oldPos + 1] == i) ||
                 (oldPos - 1 >= 0 && _order[oldPos - 1] == i));
            bool wrapsForward = stepped && direction > 0 && Repeat == RepeatMode.All &&
                oldPos > 0 && _order.LastIndexOf(i, oldPos - 1) >= 0;
            CurrentIndex = i;
            if (!sequential || wrapsForward)
                RebuildOrder();
        }
        else
        {
            CurrentIndex = i;
        }
        return true;
    }

    private int? Neighbour(int step)
    {
        if (CurrentIndex < 0 || _order.Count == 0)
            return null;
        int pos = _order.IndexOf(CurrentIndex) + step;
        if (pos < 0 || pos >= _order.Count)
        {
            if (Repeat != RepeatMode.All)
                return null;
            pos = (pos + _order.Count) % _order.Count; // wrap
        }
        return _order[pos];
    }

    /// <summary>Play as this one does: repeated, shuffled, and in the same order when it has the same entries. Nobody is
    /// told, because the viewer has not done it.</summary>
    /// <param name="other">Its entries are those of this list, or there are fewer or more of them.</param>
    internal void PlayLike(RepeatMode repeat, bool shuffle, Playlist? other)
    {
        (_repeat, _shuffle, _steppedTo) = (repeat, shuffle, -1);
        if (shuffle && other is { _shuffle: true } && other.Count == Count)
            _order = [.. other._order];
        else
            RebuildOrder();
    }

    private void RebuildOrder()
    {
        _order = new List<int>(_items.Count);
        for (int i = 0; i < _items.Count; i++)
            _order.Add(i);
        if (!_shuffle)
            return;
        for (int i = _order.Count - 1; i > 0; i--) // Fisher–Yates
        {
            int j = _rng.Next(i + 1);
            (_order[i], _order[j]) = (_order[j], _order[i]);
        }
        if (CurrentIndex >= 0) // keep the playing file at the front so it isn't skipped
        {
            _order.Remove(CurrentIndex);
            _order.Insert(0, CurrentIndex);
        }
    }

    private int IndexOf(string path) => _items.FindIndex(p => SamePath(p, path));

    private bool SamePath(string left, string right) => _paths.Equals(left, right);
}
