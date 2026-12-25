using System;

namespace OkPlayer.Core;

/// <summary>What fills the player window.</summary>
public enum PlayerPage { Home, History, Loading, Video }

/// <summary>Which page the window shows. Home and History can be opened over loaded media, which plays on;
/// <see cref="CanReturn"/> then offers the way back. Knows nothing of the engine, so no step here can pause,
/// seek or close anything.</summary>
public sealed class HomeNavigation
{
    private const double ControlBarInset = 80;
    private const double BarsBottom = 50; // from the edge of the window up to the bars, as in the view
    private const double PanelGap = 8;
    private const double BarsGap = 14; // from the footer to the bars, and a little air above them

    /// <summary>What the page leaves free at its end for the bars that lead back to media.</summary>
    /// <param name="barsHeight">Of all that are shown, with the room between them. Large text and a narrow window make
    /// them higher.</param>
    public static double InsetFor(double barsHeight) => barsHeight > 0 ? barsHeight + BarsGap : 0;

    /// <summary>What the panel with Up Next leaves free below itself: the control bar of the video, or on Home and in
    /// History the bars that lead back, whose buttons it would cover in a narrow window.</summary>
    public static double PanelInsetFor(double barsHeight) =>
        barsHeight > 0 ? Math.Max(ControlBarInset, BarsBottom + barsHeight + PanelGap) : ControlBarInset;

    /// <summary>History, rather than Home, is the page beside the video.</summary>
    public bool HistoryOpen { get; private set; }

    /// <summary>The user went to Home or History while media was loaded.</summary>
    public bool Away { get; private set; }

    public PlayerPage Page(bool hasMedia, bool loading)
    {
        if ((hasMedia || loading) && !Away)
            return hasMedia ? PlayerPage.Video : PlayerPage.Loading;
        return HistoryOpen ? PlayerPage.History : PlayerPage.Home;
    }

    /// <summary>Whether to offer the way back: there is media, and it is not what the window shows.</summary>
    public bool CanReturn(bool hasMedia, bool loading) => Away && (hasMedia || loading);

    /// <param name="active">Media is loaded or loading.</param>
    public void ShowHome(bool active)
    {
        HistoryOpen = false;
        Away = active;
    }

    /// <param name="active">Media is loaded or loading.</param>
    public void ShowHistory(bool active)
    {
        HistoryOpen = true;
        Away = active;
    }

    /// <summary>Back from History to Home; loaded media stays in the background.</summary>
    public void CloseHistory() => HistoryOpen = false;

    public void ReturnToVideo()
    {
        HistoryOpen = false;
        Away = false;
    }

    /// <summary>Media is being opened. Something the user chose takes over the window;
    /// <paramref name="keepPage"/> is for the next item of the playlist, which must not pull them off Home.</summary>
    public void Opening(bool keepPage) => Away &= keepPage;

    /// <summary>The media is ready. Unless the user is away, it replaces History, so closing it leads Home.</summary>
    public void Loaded() => HistoryOpen &= Away;

    /// <summary>The media was closed or failed to load.</summary>
    /// <param name="nextComes">The queue goes on by itself in a moment (<see cref="OpenTracker.NextIsRead"/>), and must not pull
    /// the user off this page then either.</param>
    public void Closed(bool nextComes = false) => Away &= nextComes;
}
