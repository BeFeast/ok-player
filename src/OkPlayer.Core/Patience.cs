using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Threading;

namespace OkPlayer.Core;

/// <summary>Runs file system calls that may never return. A call that stays silent too long is abandoned on its
/// own thread, and its place is not asked again until that call comes back, so a dead server costs one wait and
/// one thread.</summary>
internal sealed class Patience
{
    /// <summary>Shared by all scans of the app: a thread stuck in one drop is remembered in the next.</summary>
    public static readonly Patience Shared = new();

    private readonly Dictionary<string, int> _silent = new(StringComparer.OrdinalIgnoreCase);

    private sealed class Call { public bool Returned, Abandoned; }

    /// <summary>True while a call to <paramref name="place"/> is still stuck.</summary>
    public bool IsSilent(string place)
    {
        lock (_silent) return _silent.ContainsKey(place);
    }

    /// <summary>Run <paramref name="work"/> on its own thread and hand over what it emits on this one. False when
    /// nothing came for <paramref name="limit"/>. The work is told to stop when emit returns false.</summary>
    public bool Run<T>(string place, Action<Func<T, bool>> work, Action<T> take, TimeSpan limit, CancellationToken cancel) =>
        RunAll([(place, work)], 1, take, limit, cancel);

    /// <summary>The same for several places at once, at most <paramref name="threads"/> at a time. The limit counts
    /// from the last answer of any of them.</summary>
    public bool RunAll<T>(IReadOnlyList<(string Place, Action<Func<T, bool>> Work)> jobs, int threads, Action<T> take,
        TimeSpan limit, CancellationToken cancel)
    {
        cancel.ThrowIfCancellationRequested();
        if (jobs.Count == 0)
            return true;
        var results = new BlockingCollection<(bool Last, T Value)>();
        var calls = new Call?[jobs.Count];
        bool stopped = false; // guarded by _silent, as are the calls
        int next = -1, open = jobs.Count;

        void Work()
        {
            int index;
            while ((index = Interlocked.Increment(ref next)) < jobs.Count)
            {
                var (place, work) = jobs[index];
                var call = new Call();
                lock (_silent)
                {
                    if (stopped) return;
                    calls[index] = call;
                }
                try
                {
                    work(value =>
                    {
                        if (Volatile.Read(ref stopped)) return false;
                        results.Add((false, value));
                        return true;
                    });
                }
                catch (Exception) { /* the work reports its own faults; one that slips through must not end the app */ }
                finally
                {
                    lock (_silent)
                    {
                        call.Returned = true;
                        if (call.Abandoned && --_silent[place] == 0)
                            _silent.Remove(place);
                    }
                    results.Add((true, default!));
                }
            }
        }

        for (int i = 0; i < Math.Min(threads, jobs.Count); i++)
            new Thread(Work) { IsBackground = true, Name = "Folder scan" }.Start();

        try
        {
            while (open > 0)
            {
                if (!results.TryTake(out var result, (int)limit.TotalMilliseconds, cancel))
                    return false;
                if (result.Last) open--;
                else take(result.Value);
            }
            return true;
        }
        finally
        {
            if (open > 0)
                lock (_silent)
                {
                    Volatile.Write(ref stopped, true);
                    // A cancelled call was not given its time, so it says nothing about its place.
                    for (int i = 0; i < calls.Length && !cancel.IsCancellationRequested; i++)
                        if (calls[i] is { Returned: false } call)
                        {
                            call.Abandoned = true;
                            _silent[jobs[i].Place] = _silent.GetValueOrDefault(jobs[i].Place) + 1;
                        }
                }
        }
    }
}
