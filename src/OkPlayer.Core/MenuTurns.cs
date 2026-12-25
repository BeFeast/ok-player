using System;

namespace OkPlayer.Core;

/// <summary>Whose turn it is with one context menu that is filled anew each time. WinUI calls a menu closed as soon as
/// it is told to hide, and raises its Closed event only later. A menu filled in between would lose its items to that
/// event, and what is chosen in it would run for the entry before (#1609).</summary>
public sealed class MenuTurns
{
    private bool _awaited; // it was on the screen, so a Closed event is to come
    private Action? _closed, _next;

    /// <summary>Somebody wants the menu, and it has to close first.</summary>
    public bool Waiting => _next is not null;

    /// <param name="again">Asks once more, when the menu before is gone. Only the latest is kept.</param>
    /// <param name="closed">Runs once, when this one is gone.</param>
    /// <returns>True when the menu can be filled and shown now. Else it has to be hidden.</returns>
    public bool Begin(Action again, Action? closed)
    {
        if (_awaited)
        {
            _next = again;
            return false;
        }
        _closed = closed;
        return true;
    }

    /// <summary>It is on the screen, or on its way there.</summary>
    public void Shown() => _awaited = true;

    /// <summary>The Closed event.</summary>
    /// <param name="clear">Takes the items away. They hold what they act on.</param>
    public void Closed(Action clear)
    {
        _awaited = false;
        clear();
        Action? closed = _closed, next = _next;
        _closed = _next = null;
        closed?.Invoke();
        next?.Invoke();
    }
}
