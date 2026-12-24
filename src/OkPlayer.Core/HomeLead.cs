using System;
using System.Collections.Generic;
using System.Globalization;
using System.Linq;
using OkPlayer.App.Services;

namespace OkPlayer.Core;

/// <summary>What the button of the large Home card does.</summary>
public enum HomeAction
{
    /// <summary>Open the item from its start.</summary>
    Play,
    /// <summary>Open the item where it was left.</summary>
    Resume,
    /// <summary>The item is loaded in this window: show it, without opening it again.</summary>
    ReturnToVideo,
}

/// <summary>The one item Home leads with: the latest one that can be opened, whatever its source, and whether
/// or not there is a position to resume (Player III; okp-linux-gtk, home_view.rs).</summary>
/// <param name="Path">The history key: a file path or a URL.</param>
/// <param name="Action">What the button does.</param>
/// <param name="Eyebrow">The line above the title.</param>
/// <param name="Button">The label of the button.</param>
/// <param name="State">"23m left", "Finished", or empty.</param>
public sealed record HomeLead(string Path, HomeAction Action, string Eyebrow, string Button, string State)
{
    public bool ShowsProgress => Action == HomeAction.Resume;

    /// <summary>Newest first by the moment an item was last opened. The stamps are compared as times, because
    /// other shells may write another precision or time zone than this one. One that can't be read goes last.</summary>
    public static IReadOnlyList<(string Path, FileRecord Record)> ByRecency(
        IEnumerable<(string Path, FileRecord Record)> entries)
        => entries.OrderByDescending(entry => OpenedAt(entry.Record)).ToList();

    /// <summary>Whether opening an item goes back to <paramref name="position"/>: past the opening part
    /// (<see cref="RecentsShelf.OpeningEnd"/>) and more than 30 seconds before the end. The player applies
    /// the same rule, so a card never promises another start.</summary>
    public static bool IsResumable(string path, double position, double duration)
        => double.IsFinite(position) && double.IsFinite(duration)
            && position > RecentsShelf.OpeningEnd(path, duration) && position < duration - 30;

    /// <param name="path">The latest item.</param>
    /// <param name="record">Its history.</param>
    /// <param name="timeLeft">Its remaining time, as the cards show it.</param>
    /// <param name="resumeEnabled">Settings, Playback: resume from the last position.</param>
    /// <param name="activePath">What is loaded in this window, or null.</param>
    public static HomeLead For(string path, FileRecord record, string timeLeft, bool resumeEnabled, string? activePath)
    {
        bool audio = MediaFormats.IsAudio(path);
        if (IsSameMedia(path, activePath))
            return new HomeLead(path, HomeAction.ReturnToVideo, "Now playing", ReturnLabel(path), string.Empty);
        if (resumeEnabled && !record.Finished && IsResumable(path, record.Position, record.Duration))
            return new HomeLead(path, HomeAction.Resume, audio ? "Continue listening" : "Continue watching", "Resume", timeLeft);
        return new HomeLead(path, HomeAction.Play, "Recently played", "Play", record.Finished ? "Finished" : string.Empty);
    }

    /// <summary>What the way back to the loaded media is called.</summary>
    public static string ReturnLabel(string? activePath)
        => activePath is not null && MediaFormats.IsAudio(activePath) ? "Open Now Playing" : "Return to video";

    /// <summary>Whether two history keys name the same media. Windows paths ignore case, addresses don't.</summary>
    public static bool IsSameMedia(string path, string? other)
        => string.Equals(path, other, path.Contains("://", StringComparison.Ordinal)
            ? StringComparison.Ordinal : StringComparison.OrdinalIgnoreCase);

    /// <summary>Whether Home may make a picture for an item now. While media is loaded only that film gets one,
    /// from the engine that has it open already; for any other item a second one would have to decode.</summary>
    /// <param name="loadedPath">What is loaded in this window, or null.</param>
    public static bool CanMakePicture(string path, string? loadedPath)
        => loadedPath is null || (IsSameMedia(path, loadedPath) && !MediaFormats.IsAudio(path));

    private static DateTimeOffset OpenedAt(FileRecord record)
        => DateTimeOffset.TryParse(record.LastOpenedUtc, CultureInfo.InvariantCulture,
            DateTimeStyles.AssumeUniversal, out var opened) ? opened : DateTimeOffset.MinValue;
}
