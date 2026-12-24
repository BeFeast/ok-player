using System.Collections.Generic;
using System.Linq;
using OkPlayer.App.Services;

namespace OkPlayer.Core;

/// <summary>What an item of the menu of a Home card does.</summary>
public enum HomeMenuAction
{
    /// <summary>What a click on the card does: play it, resume it, or go back to it when it is open already.</summary>
    Open,
    PlayFromStart,
    /// <summary>See <see cref="NextInsertion"/>.</summary>
    PlayNext,
    SaveVideo,
    ShowInHistory,
    Remove,
}

/// <param name="BeginsGroup">A separator goes above it.</param>
public sealed record HomeMenuItem(HomeMenuAction Action, string Text, bool BeginsGroup = false);

/// <summary>The menu of a card on Home: the large one, those under "Recent" and the rows of "+N more".</summary>
public static class HomeMenu
{
    /// <param name="path">The history key of the card: a file path or a URL.</param>
    /// <param name="record">Its history.</param>
    /// <param name="resumeEnabled">Settings, Playback: resume from the last position.</param>
    /// <param name="activePath">What is loaded in this window, or null.</param>
    /// <param name="parked">What waits while the other lane plays, or null.</param>
    public static IReadOnlyList<HomeMenuItem> For(
        string path, FileRecord record, bool resumeEnabled, string? activePath, ParkedLane? parked)
    {
        HomeLead lead = HomeLead.For(path, record, string.Empty, resumeEnabled, activePath);
        string open = lead.Action != HomeAction.ReturnToVideo && parked is not null && HomeLead.IsSameMedia(path, parked.Source)
            ? MediaLanes.ReturnLabel(parked.Lane) : lead.Button;
        var items = new List<HomeMenuItem>
        {
            new(HomeMenuAction.Open, open),
            new(HomeMenuAction.PlayFromStart, "Play from start"),
            new(HomeMenuAction.PlayNext, "Play Next"),
        };
        bool online = VideoSave.IsWebAddress(path);
        if (online)
            items.Add(new(HomeMenuAction.SaveVideo, "Save Video\u2026", BeginsGroup: true));
        items.Add(new(HomeMenuAction.ShowInHistory, "Show in History", BeginsGroup: !online));
        items.Add(new(HomeMenuAction.Remove, "Remove from history", BeginsGroup: true));
        return items;
    }

    /// <summary>The card that gets the focus after one was removed: the next one, which takes its place, or the one
    /// before it when it was the last.</summary>
    /// <param name="before">The cards as they were, in their order.</param>
    /// <param name="after">The cards as they are now.</param>
    /// <returns>Null when no card is left.</returns>
    public static string? NeighbourOf(string removed, IReadOnlyList<string> before, IReadOnlyList<string> after)
    {
        int at = 0;
        while (at < before.Count && !HomeLead.IsSameMedia(before[at], removed))
            at++;
        return before.Skip(at + 1).Concat(before.Take(at).Reverse())
            .FirstOrDefault(path => after.Contains(path, MediaPathComparer.Instance)) ?? after.FirstOrDefault();
    }
}
