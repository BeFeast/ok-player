using System;
using System.Collections.Generic;
using System.Threading;

namespace OkPlayer.Core;

/// <summary>A playlist file that is being read, and how the player came to it.</summary>
public sealed class ListOpen
{
    internal ListOpen(bool movesOn, bool keepsPage, int choice, int step) =>
        (MovesOn, KeepsPage, Choice, Step) = (movesOn, keepsPage, choice, step);

    internal bool MovesOn { get; }
    internal bool KeepsPage { get; }
    internal int Choice { get; }
    internal int Step { get; }
}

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
    public void Begin()
    {
        Interlocked.Increment(ref _current);
        if (!_again)
            _step++;
        _lists.Clear(); // the spinner belongs to this open
    }

    public bool LookupInFlight => _lookup is not null;

    /// <summary>Make background passes for the current media stale. Only for what really replaces or closes it: something
    /// that still has to be read may come to nothing, and then what plays goes on with all it has.</summary>
    public int NextGeneration() => ++Generation;

    /// <summary>The number of the newest thing somebody chose to open or close. What has to be read first takes it along,
    /// and opens only while it is still the newest: the latest choice wins. The next item of a queue does not
    /// count.</summary>
    public int Choice { get; private set; }

    /// <summary>Somebody chose something. It ends neither a lookup nor anything else of the current media: a folder may
    /// turn out to hold no media, and a playlist may not be readable.</summary>
    public int Choose() => ++Choice;

    private readonly List<ListOpen> _lists = []; // behind the loading spinner
    private bool _loadsFile;                     // a file was loading before the first of them, and still is
    private int _step;                           // changes when something else opens
    private bool _again;                         // what opens is what was open
    private ListOpen? _listOfQueue;              // the last one a queue came to

    /// <summary>A playlist file is being read behind the loading spinner. Its first entry opens with
    /// <see cref="OpenFrom"/>, as the file itself would have.</summary>
    /// <param name="loading">The spinner was there already.</param>
    public ListOpen BeginList(bool loading)
    {
        if (_lists.Count == 0)
            _loadsFile = loading && !EngineIsWaiting; // else a lookup that has just ended had it
        var list = new ListOpen(MovesOn, KeepsPage, Choice, _step);
        if (list.KeepsPage)
        {
            _lists.RemoveAll(other => other == _listOfQueue);
            _listOfQueue = list;
        }
        _lists.Add(list);
        return list;
    }

    /// <summary>Whether this list still opens: nobody has chosen anything since. One that a queue came to by itself also gives
    /// way to whatever the queue has opened or come to since.</summary>
    public bool IsWanted(ListOpen list) =>
        list.Choice == Choice && (!list.KeepsPage || (list == _listOfQueue && list.Step == _step));

    /// <summary>The queue has come to a list that is being read, and goes on with it.</summary>
    public bool NextIsRead => _listOfQueue is { } list && IsWanted(list);

    /// <summary>The file that was loading has loaded or failed, or was closed.</summary>
    public void LoadEnded() => _loadsFile = false;

    /// <summary>An item has ended, and the queue opens the next one without anybody asking for it.</summary>
    public bool MovesOn { get; private set; }

    /// <summary>The queue opens one of its entries, and not the viewer: someone who is on Home or in History stays there, and it
    /// is no <see cref="Choose"/>, so what they have chosen and still has to be read opens after it.</summary>
    public bool KeepsPage { get; private set; }

    /// <summary>Open something.</summary>
    /// <param name="movesOn">What <see cref="MovesOn"/> is meanwhile.</param>
    public void Open(bool movesOn, Action open) => Open(movesOn, KeepsPage, _again, open);

    /// <summary>Open something.</summary>
    /// <param name="keepsPage">What <see cref="KeepsPage"/> is meanwhile.</param>
    public void OpenOnPage(bool keepsPage, Action open) => Open(MovesOn, keepsPage, _again, open);

    /// <summary>Open what is open, or was a moment ago, once more. The viewer did not ask for it now, so whoever is on Home or in
    /// History stays there, and it is no step of the queue: a list that the queue has come to still opens after it.</summary>
    public void OpenAgain(Action open) => Open(movesOn: false, keepsPage: true, again: true, open);

    /// <summary>Open the first entry of a list that has been read.</summary>
    public void OpenFrom(ListOpen list, Action open) => Open(list.MovesOn, list.KeepsPage, again: false, open);

    private void Open(bool movesOn, bool keepsPage, bool again, Action open)
    {
        var before = (MovesOn, KeepsPage, _again);
        (MovesOn, KeepsPage, _again) = (movesOn, keepsPage, again);
        try { open(); }
        finally { (MovesOn, KeepsPage, _again) = before; }
    }

    /// <summary>Nobody waits for the playlist file any more, or it cannot be opened.</summary>
    /// <param name="list">Null for every one that is being read.</param>
    /// <returns>Null when the spinner is not its: something was opened since, another list is still being read, or there was no
    /// playlist file. Otherwise whether a file is still loading, which keeps the spinner.</returns>
    public bool? EndList(ListOpen? list = null)
    {
        if (list is null || list == _listOfQueue)
            _listOfQueue = null;
        if (list is null ? _lists.Count == 0 : !_lists.Remove(list) || _lists.Count > 0)
            return null;
        _lists.Clear();
        return _loadsFile;
    }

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
