namespace OkPlayer.Core.Jellyfin;

/// <summary>What the player does when the server refuses songs of the queue in front.</summary>
public enum AfterRefusal
{
    /// <summary>What is open goes on.</summary>
    Stays,

    /// <summary>The song that was open is one of them. Open the next entry.</summary>
    GoesOn,

    /// <summary>The same, but the queue stops there: show it, and open nothing.</summary>
    Waits,

    /// <summary>Nothing is left of the queue.</summary>
    Closes,
}

/// <summary>The server refuses a library, or a folder of one: its songs leave the queue, and nothing else does.</summary>
public static class RefusedSongs
{
    /// <summary>Take them out of the queue in front.</summary>
    /// <param name="open">What was opened last.</param>
    /// <param name="plays">It is loaded or loading, and not paused. Else it does not start another one.</param>
    /// <returns>With the entry to open or to show.</returns>
    public static (AfterRefusal Then, string? Row) TakeOut(
        Playlist? queue, IReadOnlySet<string> gone, string? open, bool plays, bool autoAdvance)
    {
        bool follows = queue?.Withdraw(gone) == true;
        if (open is null || !gone.Contains(open))
            return (AfterRefusal.Stays, null);
        if (queue?.Current is not { } next)
            return (AfterRefusal.Closes, null);
        return (follows && plays && autoAdvance ? AfterRefusal.GoesOn : AfterRefusal.Waits, next);
    }
}
