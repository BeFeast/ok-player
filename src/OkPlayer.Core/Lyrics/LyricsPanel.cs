namespace OkPlayer.Core.Lyrics;

/// <summary>What the viewer has open: the lyrics panel, and Stage over it. Both stay open from song to song; a song
/// without lines in time shows the panel, and Stage is back with the next one that has them.</summary>
public sealed class LyricsPanel
{
    private bool _stage;

    public bool IsOpen { get; private set; }

    public void Open() => IsOpen = true;

    public void Close() => IsOpen = _stage = false;

    /// <summary>Stage follows the song, so it needs lines with times.</summary>
    public static bool CanStage(LyricsView view) => view.State == LyricsState.Synced;

    public bool ShowsStage(LyricsView view) => IsOpen && _stage && CanStage(view);

    public void OpenStage() => _stage = IsOpen;

    /// <summary>Esc: from Stage to the panel, from the panel back to the player.</summary>
    /// <returns>False when nothing was open.</returns>
    public bool StepBack(LyricsView view)
    {
        if (!IsOpen)
            return false;
        if (ShowsStage(view))
            _stage = false;
        else
            Close();
        return true;
    }
}
