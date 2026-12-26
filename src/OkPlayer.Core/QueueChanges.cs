using System;
using System.Collections.Generic;
using System.Linq;

namespace OkPlayer.Core;

/// <summary>What the viewer does to a queue from now on. A private session leaves two of it: the one that plays on, with what
/// the session did to it, and the one from before, which comes back. What the viewer does after the session is done to both: the
/// steps are remembered as they are taken, and taken again in the second one. So nothing that the session did gets there, not
/// its order either. A file of the session comes over when the viewer puts it into the queue once more. When they take out what
/// the second one waits at, they have let it go, also when they put that in again.</summary>
internal sealed class QueueChanges
{
    private readonly Playlist _live;
    private readonly Func<string, string> _rowOf;
    private readonly List<Action<Copy>> _steps = [];
    private readonly List<PutIn> _putIn = [];

    /// <param name="live">The queue that plays on. It tells only the last one that follows it.</param>
    /// <param name="rowOf">What an entry is called in both. A title of a Jellyfin account changes its location.</param>
    public QueueChanges(Playlist live, Func<string, string> rowOf)
    {
        (_live, _rowOf) = (live, rowOf);
        live.Follower = this;
    }

    /// <summary>Remember no more.</summary>
    public void Stop()
    {
        if (_live.Follower == this)
            _live.Follower = null;
    }

    /// <summary>A file or title that the viewer puts into the queue.</summary>
    /// <param name="places">Where the queue has it already.</param>
    /// <param name="others">How many of the same name it has besides.</param>
    private sealed class PutIn(string path, string row, List<Place> places, int others)
    {
        /// <summary>What it is called now.</summary>
        public string Path { get; set; } = path;
        public string Row => row;
        public List<Place> Places => places;
        public int Others => others;
    }

    /// <summary>An entry, and how many of the same name stand before it.</summary>
    private readonly record struct Place(string Row, int Nth);

    /// <summary>Whether the viewer has taken out what the queue from before the session waits at. When it stood there more
    /// than once, all of them.</summary>
    public bool TookOut(Playlist kept) => Replay(kept).Gone;

    /// <summary>The queue from before the session with these changes. Not after <see cref="TookOut"/>.</summary>
    /// <returns>Null when nothing was changed.</returns>
    public Playlist? Onto(Playlist kept) => _steps.Count == 0 ? null : Replay(kept).Result(kept);

    private Copy Replay(Playlist kept)
    {
        var copy = new Copy(kept, _rowOf);
        foreach (var step in _steps)
            step(copy);
        return copy;
    }

    // ---- told by the queue, before it changes ----

    /// <param name="next">Right after the entry at <paramref name="current"/>, else at the end.</param>
    internal void PutsIn(IReadOnlyList<string> paths, bool next, int current)
    {
        List<Place> places = Places(_live.Items);
        var at = paths.Select(path => new List<int>()).ToArray();
        var number = new Dictionary<string, int>(MediaPathComparer.Instance);
        for (int i = 0; i < paths.Count; i++)
            number[paths[i]] = i;
        for (int index = 0; index < places.Count; index++)
            if (number.TryGetValue(_live.Items[index], out int i))
                at[i].Add(index);
        PutIn[] put = [.. paths.Select((path, i) =>
        {
            string row = _rowOf(path);
            return new PutIn(path, row, [.. at[i].Select(index => places[index])],
                places.Count(place => Same(place.Row, row)) - at[i].Count);
        })];
        _putIn.AddRange(put);
        if (!next)
        {
            _steps.Add(copy => copy.Append(put));
            return;
        }
        var gone = at.SelectMany(indices => indices).ToHashSet();
        List<Place> before = [];
        for (int index = current; index >= 0; index--)
            if (!gone.Contains(index))
                before.Add(places[index]);
        _steps.Add(copy => copy.PutNext(put, before));
    }

    /// <summary>It goes to the end, to play once more.</summary>
    internal void PlaysAgain(int index)
    {
        Place again = Places(_live.Items)[index];
        var put = new PutIn(_live.Items[index], again.Row, [again], 0);
        _putIn.Add(put);
        _steps.Add(copy => copy.Append([put]));
    }

    /// <summary>The server does not give these any more.</summary>
    internal void Withdraws(IReadOnlySet<string> gone)
    {
        List<Place> places = Places(_live.Items);
        places = [.. places.Where((_, index) => gone.Contains(_live.Items[index]))];
        if (places.Count > 0)
            _steps.Add(copy => copy.Withdraw(places));
    }

    internal void TakesOut(int index)
    {
        List<Place> places = Places(_live.Items);
        Place gone = places[index];
        int left = places.Count(place => Same(place.Row, gone.Row)) - 1;
        _steps.Add(copy => copy.TakeOut(gone, left));
    }

    /// <summary>Only the entry that plays is left.</summary>
    internal void Clears()
    {
        List<Place> places = Places(_live.Items);
        int current = _live.CurrentIndex;
        for (int index = places.Count - 1; index >= 0; index--)
        {
            Place gone = places[index];
            if (index == current)
                continue;
            int left = places.Take(index).Count(place => Same(place.Row, gone.Row))
                + (current > index && Same(places[current].Row, gone.Row) ? 1 : 0);
            _steps.Add(copy => copy.TakeOut(gone, left));
        }
    }

    /// <param name="to">Where it is once it was taken from its place.</param>
    /// <param name="next">It is to play next.</param>
    internal void Moves(int from, int to, bool next)
    {
        Place moved = Places(_live.Items)[from];
        List<string> others = [.. _live.Items];
        others.RemoveAt(from);
        List<Place> places = Places(others), before = places[..to], after = places[to..];
        before.Reverse();
        _steps.Add(copy => copy.Move(moved, before, after, next));
    }

    internal void Shuffles(bool on) => _steps.Add(copy => copy.SetShuffle(on));

    internal void Repeats(RepeatMode repeat) => _steps.Add(copy => copy.Repeat = repeat);

    internal void Renames(string from, string to)
    {
        foreach (PutIn put in _putIn.Where(put => Same(put.Path, from)))
            put.Path = to;
    }

    private static bool Same(string one, string other) => MediaPathComparer.Instance.Equals(one, other);

    private List<Place> Places(IEnumerable<string> items)
    {
        var seen = new Dictionary<string, int>(MediaPathComparer.Instance);
        return [.. items.Select(item =>
        {
            string row = _rowOf(item);
            int nth = seen.GetValueOrDefault(row);
            seen[row] = nth + 1;
            return new Place(row, nth);
        })];
    }

    /// <summary>The queue from before the session while the steps are taken again.</summary>
    private sealed class Copy
    {
        /// <param name="put">Null when it was there before the session.</param>
        private sealed class Entry(string row, string name, PutIn? put = null)
        {
            public string Row => row;
            public string Name => put?.Path ?? name;
            public bool Added => put is not null;
        }

        private readonly List<Entry> _items, _played; // the second in the order they play in when shuffled
        private Entry? _waits;
        private bool _shuffle;

        public Copy(Playlist kept, Func<string, string> rowOf)
        {
            _items = [.. kept.Items.Select(item => new Entry(rowOf(item), item))];
            _shuffle = kept.Shuffle;
            _played = _shuffle ? [.. kept.ShuffledOrder.Select(index => _items[index])] : [.. _items];
            _waits = kept.CurrentIndex >= 0 ? _items[kept.CurrentIndex] : null;
            Repeat = kept.Repeat;
        }

        public RepeatMode Repeat { get; set; }

        /// <summary>What waits was taken out.</summary>
        public bool Gone { get; private set; }

        public Playlist Result(Playlist kept)
        {
            var places = new Dictionary<Entry, int>();
            foreach (Entry entry in _items)
                places[entry] = places.Count;
            Playlist changed = Playlist.Restore(
                _items.Select(entry => entry.Name), _waits is null ? -1 : places[_waits],
                _shuffle ? [.. _played.Select(entry => places[entry])] : [], Repeat);
            // The origin says what may be offered with the queue, so an entry more counts.
            List<string> added = [.. _items.Where(entry => entry.Added).Select(entry => entry.Name)];
            changed.Origin = kept.Current is { } current ? kept.Origin.With(added, current) : kept.Origin;
            return changed;
        }

        private List<Entry> Named(string row) => _items.FindAll(entry => Same(entry.Row, row));

        private Entry? Find(Place place) =>
            Named(place.Row) is { Count: > 0 } named ? named[Math.Min(place.Nth, named.Count - 1)] : null;

        private Entry? FirstOf(List<Place> places) => places.Select(Find).FirstOrDefault(entry => entry is not null);

        private void Remove(Entry entry)
        {
            _items.Remove(entry);
            _played.Remove(entry);
        }

        private bool Waits(string row) => _waits is not null && Same(_waits.Row, row);

        /// <summary>The entries that are put in. The session may have taken one out that is still here.</summary>
        private List<Entry> Of(PutIn put)
        {
            if (put.Places.Select(Find).OfType<Entry>().Distinct().ToList() is { Count: > 0 } there)
                return there;
            return [Named(put.Row) is { } named && put.Places.Count == 0 && named.Count > put.Others
                ? named[put.Others] : new Entry(put.Row, put.Path, put)];
        }

        public void Append(PutIn[] files)
        {
            foreach (Entry entry in files.Select(put => Of(put)[^1]).ToList())
            {
                if (entry == _waits)
                    continue; // it stays where it is: the rest is still to come after it
                Remove(entry);
                _items.Add(entry);
                _played.Add(entry);
            }
        }

        /// <param name="before">What they stand behind, the nearest first. The session may have put it there.</param>
        public void PutNext(PutIn[] files, List<Place> before)
        {
            List<List<Entry>> found = [.. files.Select(Of).Where(entries => _waits is null || !entries.Contains(_waits))];
            HashSet<Entry> all = [.. found.SelectMany(entries => entries)];
            Entry? behind = before.Select(Find).FirstOrDefault(entry => entry is not null && !all.Contains(entry));
            foreach (Entry entry in all)
                Remove(entry);
            foreach (List<Entry> list in new[] { _items, _played })
                list.InsertRange(Behind(list, behind) + 1, found.Select(entries => entries[0]).Distinct());
        }

        /// <summary>Where to put what is to play next: never before what waits.</summary>
        private int Behind(List<Entry> list, Entry? entry) =>
            Math.Max(entry is null ? -1 : list.IndexOf(entry), _waits is null ? -1 : list.IndexOf(_waits));

        public void Withdraw(List<Place> places)
        {
            HashSet<Entry> gone = [.. places.Select(Find).OfType<Entry>()];
            if (_waits is not null && gone.Contains(_waits)) // as in the queue itself
                _waits = _played.Skip(_played.IndexOf(_waits)).FirstOrDefault(entry => !gone.Contains(entry))
                    ?? _played.LastOrDefault(entry => !gone.Contains(entry));
            foreach (Entry entry in gone)
                Remove(entry);
        }

        public void TakeOut(Place gone, int left)
        {
            List<Entry> named = Named(gone.Row);
            if (left == 0)
            {
                Gone |= Waits(gone.Row);
                named.ForEach(Remove);
                return;
            }
            if (named.Count <= left || Find(gone) is not { } entry)
                return; // the session has put it there once more
            if (entry == _waits)
            {
                int at = named.IndexOf(entry);
                Entry other = at > 0 ? named[at - 1] : named[1];
                foreach (List<Entry> list in new[] { _items, _played })
                    if (list.IndexOf(other) > list.IndexOf(entry))
                    {
                        list.Remove(other); // it stands for it now, and the rest is still to come
                        list.Insert(list.IndexOf(entry), other);
                    }
                _waits = other;
            }
            Remove(entry);
        }

        public void Move(Place moved, List<Place> before, List<Place> after, bool next)
        {
            if (Find(moved) is not { } entry)
                return; // of the session
            int from = _items.IndexOf(entry), to = from;
            _items.RemoveAt(from);
            if (FirstOf(before) is { } behind)
                to = _items.IndexOf(behind) + 1;
            else if (FirstOf(after) is { } follows)
                to = _items.IndexOf(follows);
            if (next && entry != _waits)
                to = Math.Max(to, _waits is null ? 0 : _items.IndexOf(_waits) + 1);
            _items.Insert(to, entry);
            if (!next || entry == _waits)
                return;
            _played.Remove(entry);
            _played.Insert(Behind(_played, FirstOf(before)) + 1, entry);
        }

        public void SetShuffle(bool on)
        {
            _shuffle = on;
            if (!on)
                return;
            Entry[] order = [.. _items.Where(entry => entry != _waits)];
            Random.Shared.Shuffle(order);
            _played.Clear();
            if (_waits is not null)
                _played.Add(_waits);
            _played.AddRange(order);
        }
    }
}
