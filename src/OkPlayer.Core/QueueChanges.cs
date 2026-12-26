using System;
using System.Collections.Generic;
using System.Linq;

namespace OkPlayer.Core;

/// <summary>What the viewer does to a queue from now on. A private session leaves two of it: the one that plays on, with what
/// the session did to it, and the one from before, which comes back. What is changed after the session belongs to both, and
/// what the session did stays out of the second. A file of the session that the viewer puts into the queue once more after it
/// is their choice of then.</summary>
/// <param name="live">The queue that plays on. Only the last one that follows a queue learns what is put into it.</param>
/// <param name="rowOf">What an entry is called in both. A title of a Jellyfin account changes its location.</param>
internal sealed class QueueChanges(Playlist live, Func<string, string> rowOf)
{
    /// <summary>An entry, and which one it is among those of the same name.</summary>
    private readonly record struct Entry(string Row, int Nth);

    private sealed class SameEntry : IEqualityComparer<Entry>
    {
        public static readonly SameEntry Instance = new();

        public bool Equals(Entry x, Entry y) => x.Nth == y.Nth && MediaPathComparer.Instance.Equals(x.Row, y.Row);

        public int GetHashCode(Entry entry) => HashCode.Combine(MediaPathComparer.Instance.GetHashCode(entry.Row), entry.Nth);
    }

    private readonly List<Entry> _items = Entries(live, rowOf);
    private readonly int[] _order = [.. live.ShuffledOrder];
    private readonly bool _shuffle = live.Shuffle;
    private readonly RepeatMode _repeat = live.Repeat;
    private readonly List<(string Path, bool Next)> _inserted = live.Inserted = [];

    /// <summary>Whether the viewer has taken out what the queue from before the session waits at. When it stands there more
    /// than once, all of them.</summary>
    public bool TookOut(Playlist kept)
    {
        if (kept.Current is not { } waits)
            return false;
        string row = rowOf(waits);
        return Count(_items, row) > 0 && Count(Entries(live, rowOf), row) == 0;
    }

    private static int Count(List<Entry> entries, string row) =>
        entries.Count(entry => MediaPathComparer.Instance.Equals(entry.Row, row));

    /// <summary>The queue from before the session with these changes. Not after <see cref="TookOut"/>.</summary>
    /// <returns>Null when nothing was changed.</returns>
    public Playlist? Onto(Playlist kept)
    {
        List<Entry> now = Entries(live, rowOf), before = Entries(kept, rowOf);
        bool shuffles = live.Shuffle != _shuffle, sameItems = now.SequenceEqual(_items, SameEntry.Instance);
        if (sameItems && !shuffles && live.Repeat == _repeat && _inserted.Count == 0)
            return null;

        Entry? current = kept.CurrentIndex >= 0 ? before[kept.CurrentIndex] : null;
        List<Entry> items = Follow(before, _items, now, out bool moved);
        if (current is { } waits)
        {
            int left = Count(now, waits.Row);
            bool fewer = left < Count(_items, waits.Row);
            if (fewer && waits.Nth > left)
                current = waits with { Nth = left }; // another one of the same name stands for it
            // It has no place of its own in the other queue, and must not go along with the entry before it: what was still to
            // come after it still is.
            if (fewer || (moved && !now.Contains(waits, SameEntry.Instance)))
                PutBeforeTheRest(items, current.Value, before.Skip(kept.CurrentIndex + 1));
        }
        var places = new Dictionary<Entry, int>(SameEntry.Instance);
        for (int i = 0; i < items.Count; i++)
            places[items[i]] = i;
        bool shuffle = shuffles ? live.Shuffle : kept.Shuffle;
        int[] order = [];
        if (shuffle)
        {
            List<Entry> played = Follow(InOrder(before, kept.ShuffledOrder), InOrder(_items, _order),
                InOrder(now, live.ShuffledOrder), out bool theirs);
            // The other queue has gone on, and its order begins elsewhere. All of it is still to come here, as after
            // Playlist.RebuildOrder.
            if ((shuffles || theirs) && current is { } first)
            {
                played.RemoveAll(entry => SameEntry.Instance.Equals(entry, first));
                played.Insert(0, first);
            }
            order = [.. played.Select(entry => places[entry])];
        }

        var names = new Dictionary<Entry, string>(SameEntry.Instance);
        for (int i = 0; i < now.Count; i++)
            names[now[i]] = live.Items[i];
        for (int i = 0; i < before.Count; i++)
            names[before[i]] = kept.Items[i];
        Playlist changed = Playlist.Restore(
            items.Select(entry => names[entry]), current is { } here ? places[here] : -1, order,
            live.Repeat != _repeat ? live.Repeat : kept.Repeat);
        // The origin says what may be offered with the queue, so an entry more counts.
        var had = before.ToHashSet(SameEntry.Instance);
        List<string> added = [.. items.Where(entry => !had.Contains(entry)).Select(entry => names[entry])];
        changed.Origin = added.Count > 0 && kept.Current is { } at ? kept.Origin.With(added, at) : kept.Origin;
        changed.OfFolder = kept.OfFolder && sameItems && added.Count == 0;
        return changed;
    }

    /// <summary>Put what waits in front of the first entry that came after it.</summary>
    private static void PutBeforeTheRest(List<Entry> items, Entry waits, IEnumerable<Entry> after)
    {
        var rest = after.ToHashSet(SameEntry.Instance);
        rest.Remove(waits);
        int from = items.FindIndex(entry => SameEntry.Instance.Equals(entry, waits)), to = items.FindIndex(rest.Contains);
        if (to < 0)
            return;
        items.RemoveAt(from);
        items.Insert(from < to ? to - 1 : to, waits);
    }

    /// <param name="kept">Before the session.</param>
    /// <param name="after">At its end.</param>
    /// <param name="theirs">The viewer has moved something since: then their order counts, otherwise the one from before the
    /// session.</param>
    private List<Entry> Follow(List<Entry> kept, List<Entry> after, List<Entry> now, out bool theirs)
    {
        HashSet<Entry> before = kept.ToHashSet(SameEntry.Instance), then = after.ToHashSet(SameEntry.Instance),
            today = now.ToHashSet(SameEntry.Instance);
        HashSet<string> chosen = Rows(_inserted.Select(put => put.Path)),
            next = Rows(_inserted.Where(put => put.Next).Select(put => put.Path));
        bool Session(Entry entry) => then.Contains(entry) && !before.Contains(entry) && !chosen.Contains(entry.Row);
        bool PlaysNext(Entry entry) => next.Contains(entry.Row);
        // Taken out since, or taken out in the session and put in again since, perhaps elsewhere.
        bool Leaves(Entry entry) => then.Contains(entry) != today.Contains(entry);

        theirs = !after.Where(today.Contains).SequenceEqual(now.Where(then.Contains), SameEntry.Instance);
        List<Entry> old = kept.FindAll(entry => !Leaves(entry));
        return theirs ? Merge(now.FindAll(entry => !Session(entry)), old, _ => false, PlaysNext)
            : Merge(old, now, Session, PlaysNext);
    }

    private HashSet<string> Rows(IEnumerable<string> paths) => paths.Select(rowOf).ToHashSet(MediaPathComparer.Instance);

    /// <summary>The first list, and what only the second one has: behind the entry that is before it there, or at the end
    /// when nothing that was there already comes after it and it was not put there to play next.</summary>
    /// <param name="leftOut">Belongs to neither.</param>
    private static List<Entry> Merge(
        List<Entry> list, List<Entry> other, Func<Entry, bool> leftOut, Func<Entry, bool> playsNext)
    {
        HashSet<Entry> had = list.ToHashSet(SameEntry.Instance);
        var following = new Dictionary<Entry, List<Entry>>(SameEntry.Instance);
        List<Entry> first = [], behind = first, run = [];
        foreach (Entry entry in other)
        {
            bool here = had.Contains(entry);
            if (!here && !leftOut(entry))
            {
                run.Add(entry);
                continue;
            }
            behind.AddRange(run);
            run.Clear();
            if (here)
                following[entry] = behind = [];
        }
        List<Entry> soon = [.. run.TakeWhile(playsNext)];
        behind.AddRange(soon);
        run.RemoveRange(0, soon.Count);
        return [.. first, .. list.SelectMany(entry =>
            following.TryGetValue(entry, out var more) ? more.Prepend(entry) : [entry]), .. run];
    }

    private static List<Entry> InOrder(List<Entry> items, IReadOnlyList<int> order) =>
        order.Count == items.Count ? [.. order.Select(index => items[index])] : items;

    private static List<Entry> Entries(Playlist queue, Func<string, string> rowOf)
    {
        var seen = new Dictionary<string, int>(MediaPathComparer.Instance);
        return [.. queue.Items.Select(item =>
        {
            string row = rowOf(item);
            seen[row] = seen.GetValueOrDefault(row) + 1;
            return new Entry(row, seen[row]);
        })];
    }
}
