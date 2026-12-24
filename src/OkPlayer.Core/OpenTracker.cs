using System.Threading;

namespace OkPlayer.Core;

/// <summary>Tracks which open request the player is serving. Not thread-safe: the shell uses it on its UI
/// thread only.</summary>
public sealed class OpenTracker
{
    private CancellationTokenSource? _lookup;

    /// <summary>Changes whenever background work for the current media goes stale.</summary>
    public int Generation { get; private set; }

    /// <summary>The engine was told to stop and has been given nothing to load since. Until it has, a file
    /// event still in the queue belongs to the previous file and must not touch the state of this open.</summary>
    public bool EngineIsWaiting { get; private set; }

    /// <summary>The number of the newest open. An event of the engine takes it along when it is raised, on any thread.
    /// When the UI thread gets to an event with an older number, it belongs to media that was replaced.</summary>
    public int Current => Volatile.Read(ref _current);

    private int _current;

    /// <summary>An open begins. Call it before the engine is told, so that no event of the new media has the old
    /// number.</summary>
    public void Begin() => Interlocked.Increment(ref _current);

    public bool LookupInFlight => _lookup is not null;

    /// <summary>Make background passes for the current media stale. It does not end a lookup: a folder scan
    /// starts here too, and the folder may turn out to hold no media.</summary>
    public int NextGeneration() => ++Generation;

    /// <summary>A new open was accepted. <paramref name="engineIsWaiting"/> is true when its stream has to be
    /// looked up first.</summary>
    public void Accept(bool engineIsWaiting) => EngineIsWaiting = engineIsWaiting;

    /// <summary>The engine is about to receive the stream that was looked up.</summary>
    public void SourceFound() => EngineIsWaiting = false;

    /// <summary>Start a lookup, replacing the one in flight. The caller disposes the result.</summary>
    public CancellationTokenSource BeginLookup()
    {
        CancelLookup();
        return _lookup = new CancellationTokenSource();
    }

    /// <summary>Whether the player still waits for this lookup.</summary>
    public bool IsCurrent(CancellationTokenSource lookup) => ReferenceEquals(_lookup, lookup);

    /// <summary>The lookup has answered; a later one is left alone.</summary>
    public void EndLookup(CancellationTokenSource lookup)
    {
        if (IsCurrent(lookup))
            _lookup = null;
    }

    public void CancelLookup()
    {
        CancellationTokenSource? lookup = _lookup;
        _lookup = null;
        lookup?.Cancel();
    }
}
