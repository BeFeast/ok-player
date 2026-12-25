using System;
using System.Collections.Generic;
using System.Linq;

namespace OkPlayer.Core;

/// <summary>What the viewer does to a queue from now on. A private session leaves two of it: the one that plays on, with what
/// the session did to it, and the one from before, which comes back. What is changed after the session belongs to both, and
/// what the session did stays out of the second.</summary>
/// <param name="live">The queue that plays on.</param>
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

    /// <summary>The queue from before the session with these changes.</summary>
    /// <returns>Null when nothing was changed.</returns>
    public Playlist? Onto(Playlist kept)
    {
        List<Entry> now = Entries(live, rowOf), before = Entries(kept, rowOf);
        bool shuffles = live.Shuffle != _shuffle, sameItems = now.SequenceEqual(_items, SameEntry.Instance);
        if (sameItems && !shuffles && live.Repeat == _repeat)
            return null;

        // It comes back with the entry it waits at, also when that was taken out of the other one.
        Entry? current = kept.CurrentIndex >= 0 ? before[kept.CurrentIndex] : null;
        List<Entry> items = Follow(before, _items, now, current);
        var places = new Dictionary<Entry, int>(SameEntry.Instance);
        for (int i = 0; i < items.Count; i++)
            places[items[i]] = i;
        bool shuffle = shuffles ? live.Shuffle : kept.Shuffle;
        int[] order = [];
        if (shuffle)
        {
            List<Entry> played = Follow(
                InOrder(before, kept.ShuffledOrder), InOrder(_items, _order), InOrder(now, live.ShuffledOrder), current);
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
        changed.OfFolder = kept.OfFolder && sameItems;
        return changed;
    }

    /// <param name="kept">Before the session.</param>
    /// <param name="after">At its end.</param>
    /// <param name="stays">Is not taken out.</param>
    private static List<Entry> Follow(List<Entry> kept, List<Entry> after, List<Entry> now, Entry? stays)
    {
        HashSet<Entry> before = kept.ToHashSet(SameEntry.Instance), then = after.ToHashSet(SameEntry.Instance),
            today = now.ToHashSet(SameEntry.Instance);
        bool Session(Entry entry) => then.Contains(entry) && !before.Contains(entry);
        bool Removed(Entry entry) =>
            then.Contains(entry) && !today.Contains(entry) && !(stays is { } one && SameEntry.Instance.Equals(entry, one));

        // The viewer has moved something since: then their order counts, otherwise the one from before the session.
        bool moved = !after.Where(today.Contains).SequenceEqual(now.Where(then.Contains), SameEntry.Instance);
        List<Entry> old = kept.FindAll(entry => !Removed(entry));
        return moved ? Merge(now.FindAll(entry => !Session(entry)), old, _ => false) : Merge(old, now, Session);
    }

    /// <summary>The first list, and what only the second one has: behind the entry that is before it there, or at the end
    /// when nothing that was there already comes after it.</summary>
    /// <param name="leftOut">Belongs to neither.</param>
    private static List<Entry> Merge(List<Entry> list, List<Entry> other, Func<Entry, bool> leftOut)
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
