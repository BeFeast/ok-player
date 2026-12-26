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
    private readonly IEqualityComparer<string> _paths;
    private readonly Random _random;

    /// <param name="live">The queue that plays on. It tells only the last one that follows it.</param>
    /// <param name="rowOf">What an entry is called in both. A title of a Jellyfin account changes its location.</param>
    /// <param name="paths">For tests, which count how often names are compared.</param>
    /// <param name="random">For tests, which want the same shuffle again.</param>
    public QueueChanges(Playlist live, Func<string, string> rowOf, IEqualityComparer<string>? paths = null, Random? random = null)
    {
        (_live, _rowOf, _paths, _random) = (live, rowOf, paths ?? MediaPathComparer.Instance, random ?? Random.Shared);
        live.Follower = this;
    }

    /// <summary>The queue that plays on.</summary>
    public Playlist Live => _live;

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

    /// <summary>The queue from before the session with these changes.</summary>
    /// <param name="tookOut">The viewer has taken out what it waits at. When that stood there more than once, all of
    /// them.</param>
    /// <returns>Null when nothing was changed, or with <paramref name="tookOut"/>.</returns>
    public Playlist? Onto(Playlist kept, out bool tookOut)
    {
        tookOut = false;
        if (_steps.Count == 0)
            return null;
        var copy = new Copy(kept, _rowOf, _paths, _random);
        foreach (var step in _steps)
            step(copy);
        tookOut = copy.Gone;
        return tookOut ? null : copy.Result(kept);
    }

    // ---- told by the queue, before it changes ----

    /// <param name="next">Right after the entry at <paramref name="current"/>, else at the end.</param>
    internal void PutsIn(IReadOnlyList<string> paths, bool next, int current)
    {
        List<Place> places = Places(_live.Items);
        var at = paths.Select(path => new List<int>()).ToArray();
        var number = new Dictionary<string, int>(_paths);
        for (int i = 0; i < paths.Count; i++)
            number[paths[i]] = i;
        for (int index = 0; index < places.Count; index++)
            if (number.TryGetValue(_live.Items[index], out int i))
                at[i].Add(index);
        Dictionary<string, int> many = Many(places);
        PutIn[] put = [.. paths.Select((path, i) =>
        {
            string row = _rowOf(path);
            return new PutIn(path, row, [.. at[i].Select(index => places[index])], many.GetValueOrDefault(row) - at[i].Count);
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
        int left = Many(places)[gone.Row] - 1;
        _steps.Add(copy => copy.TakeOut(gone, left));
    }

    /// <summary>Only the entry that plays is left.</summary>
    internal void Clears()
    {
        List<Place> places = Places(_live.Items);
        Place plays = places[_live.CurrentIndex];
        Dictionary<string, int> many = Many(places);
        _steps.Add(copy => copy.Clear(many, plays));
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

    private bool Same(string one, string other) => _paths.Equals(one, other);

    /// <summary>How many entries have each name.</summary>
    private Dictionary<string, int> Many(List<Place> places)
    {
        var many = new Dictionary<string, int>(_paths);
        foreach (Place place in places)
            many[place.Row] = place.Nth + 1; // they are counted from the first
        return many;
    }

    private List<Place> Places(IEnumerable<string> items)
    {
        var seen = new Dictionary<string, int>(_paths);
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
        private readonly IEqualityComparer<string> _paths;
        private readonly Random _random;
        private Entry? _waits;
        private bool _shuffle;

        public Copy(Playlist kept, Func<string, string> rowOf, IEqualityComparer<string> paths, Random random)
        {
            (_paths, _random) = (paths, random);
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

        /// <summary>The entries by their names, as they are now. Once for a step: a queue can have thousands.</summary>
        private Dictionary<string, List<Entry>> ByRow()
        {
            var rows = new Dictionary<string, List<Entry>>(_paths);
            foreach (Entry entry in _items)
            {
                if (!rows.TryGetValue(entry.Row, out var named))
                    rows[entry.Row] = named = [];
                named.Add(entry);
            }
            return rows;
        }

        private static Entry? Find(Dictionary<string, List<Entry>> rows, Place place) =>
            rows.TryGetValue(place.Row, out var named) ? named[Math.Min(place.Nth, named.Count - 1)] : null;

        private static Entry? FirstOf(Dictionary<string, List<Entry>> rows, List<Place> places, Func<Entry, bool> but) =>
            places.Select(place => Find(rows, place)).FirstOrDefault(entry => entry is not null && !but(entry));

        private void Remove(IReadOnlySet<Entry> entries)
        {
            _items.RemoveAll(entries.Contains);
            _played.RemoveAll(entries.Contains);
        }

        /// <summary>The entries that are put in. The session may have taken one out that is still here.</summary>
        private static List<Entry> Of(Dictionary<string, List<Entry>> rows, PutIn put)
        {
            if (put.Places.Select(place => Find(rows, place)).OfType<Entry>().Distinct().ToList() is { Count: > 0 } there)
                return there;
            return [put.Places.Count == 0 && rows.TryGetValue(put.Row, out var named) && named.Count > put.Others
                ? named[put.Others] : new Entry(put.Row, put.Path, put)];
        }

        public void Append(PutIn[] files)
        {
            var rows = ByRow();
            // What waits stays where it is: the rest is still to come after it.
            List<Entry> put = [.. files.Select(file => Of(rows, file)[^1]).Where(entry => entry != _waits).Distinct()];
            Remove(put.ToHashSet());
            _items.AddRange(put);
            _played.AddRange(put);
        }

        /// <param name="before">What they stand behind, the nearest first. The session may have put it there.</param>
        public void PutNext(PutIn[] files, List<Place> before)
        {
            var rows = ByRow();
            List<List<Entry>> found = [.. files.Select(file => Of(rows, file)).Where(entries => _waits is null || !entries.Contains(_waits))];
            HashSet<Entry> all = [.. found.SelectMany(entries => entries)];
            Entry? behind = FirstOf(rows, before, all.Contains);
            Remove(all);
            foreach (List<Entry> list in new[] { _items, _played })
                list.InsertRange(Behind(list, behind) + 1, found.Select(entries => entries[0]).Distinct());
        }

        /// <summary>Where to put what is to play next: never before what waits.</summary>
        private int Behind(List<Entry> list, Entry? entry) =>
            Math.Max(entry is null ? -1 : list.IndexOf(entry), _waits is null ? -1 : list.IndexOf(_waits));

        public void Withdraw(List<Place> places)
        {
            var rows = ByRow();
            HashSet<Entry> gone = [.. places.Select(place => Find(rows, place)).OfType<Entry>()];
            if (_waits is not null && gone.Contains(_waits)) // as in the queue itself
                _waits = _played.Skip(_played.IndexOf(_waits)).FirstOrDefault(entry => !gone.Contains(entry))
                    ?? _played.LastOrDefault(entry => !gone.Contains(entry));
            Remove(gone);
        }

        /// <param name="left">How many of its name the other queue still has.</param>
        public void TakeOut(Place gone, int left)
        {
            if (!ByRow().TryGetValue(gone.Row, out var named))
                return;
            if (left == 0)
            {
                Gone |= _waits is not null && named.Contains(_waits);
                Remove(named.ToHashSet());
            }
            else if (named.Count > left) // else the session has put it there once more
            {
                TakeOut(named, Math.Min(gone.Nth, named.Count - 1));
            }
        }

        private void TakeOut(List<Entry> named, int nth)
        {
            Entry entry = named[nth];
            if (entry == _waits)
            {
                Entry other = nth > 0 ? named[nth - 1] : named[1];
                foreach (List<Entry> list in new[] { _items, _played })
                    if (list.IndexOf(other) > list.IndexOf(entry))
                    {
                        list.Remove(other); // it stands for it now, and the rest is still to come
                        list.Insert(list.IndexOf(entry), other);
                    }
                _waits = other;
            }
            named.RemoveAt(nth);
            Remove(new HashSet<Entry> { entry });
        }

        /// <param name="many">What the other queue had, and how many of each.</param>
        /// <param name="plays">The one that is left there.</param>
        public void Clear(Dictionary<string, int> many, Place plays)
        {
            var rows = ByRow();
            HashSet<Entry> gone = [];
            foreach (string row in many.Keys)
                if (rows.TryGetValue(row, out var named) && !_paths.Equals(row, plays.Row))
                    gone.UnionWith(named);
            Gone |= _waits is not null && gone.Contains(_waits);
            Remove(gone);
            if (!rows.TryGetValue(plays.Row, out var same))
                return;
            for (int nth = many[plays.Row] - 1; nth >= 0; nth--)
                if (nth != plays.Nth && nth < same.Count && same.Count > 1)
                    TakeOut(same, nth);
        }

        public void Move(Place moved, List<Place> before, List<Place> after, bool next)
        {
            var rows = ByRow();
            if (Find(rows, moved) is not { } entry)
                return; // of the session
            rows[moved.Row].Remove(entry);
            if (rows[moved.Row].Count == 0)
                rows.Remove(moved.Row);
            int from = _items.IndexOf(entry), to = from;
            _items.RemoveAt(from);
            Entry? behind = FirstOf(rows, before, _ => false);
            if (behind is not null)
                to = _items.IndexOf(behind) + 1;
            else if (FirstOf(rows, after, _ => false) is { } follows)
                to = _items.IndexOf(follows);
            if (next && entry != _waits)
                to = Math.Max(to, _waits is null ? 0 : _items.IndexOf(_waits) + 1);
            _items.Insert(to, entry);
            if (!next || entry == _waits)
                return;
            _played.Remove(entry);
            _played.Insert(Behind(_played, behind) + 1, entry);
        }

        public void SetShuffle(bool on)
        {
            _shuffle = on;
            if (!on)
                return;
            Entry[] order = [.. _items.Where(entry => entry != _waits)];
            _random.Shuffle(order);
            _played.Clear();
            if (_waits is not null)
                _played.Add(_waits);
            _played.AddRange(order);
        }
    }
}
