namespace OkPlayer.Core.InFocus;

/// <summary>What asking for the In Focus panel does.</summary>
public enum InFocusToggle { Close, Open, NoFilm, NotVideo, NotOnVideoPage, MiniPlayer }

public static class InFocusToggles
{
    /// <summary>An open panel always closes. It opens only over a film the window shows, and not in the mini
    /// player, which it would cover.</summary>
    /// <param name="open">The panel is open.</param>
    /// <param name="hasMedia">Media is loaded, on whatever page the window shows.</param>
    /// <param name="audio">The loaded media is audio.</param>
    public static InFocusToggle Decide(bool open, bool hasMedia, bool audio, PlayerPage page, bool miniPlayer)
        => open ? InFocusToggle.Close
            : !hasMedia ? InFocusToggle.NoFilm
            : audio ? InFocusToggle.NotVideo
            : page != PlayerPage.Video ? InFocusToggle.NotOnVideoPage
            : miniPlayer ? InFocusToggle.MiniPlayer
            : InFocusToggle.Open;
}
