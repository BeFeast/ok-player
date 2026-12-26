using System;
using System.Globalization;
using System.Linq;
using OkPlayer.Core;

namespace OkPlayer.App.Services;

/// <summary>Which day-group a history row falls into. Rows are bucketed by how long ago the file was
/// last opened, then shown under a header (<see cref="HistoryFormat.BucketHeader"/>).</summary>
public enum HistoryBucket { Today, Yesterday, EarlierThisWeek, Earlier }

/// <summary>The watch-state a history row renders: a finished chip, a "time left" countdown, or a
/// "barely started" hint for files only a few minutes in.</summary>
public enum HistoryStateKind { Finished, Progress, Barely }

/// <summary>Derived row state: the kind, the watched fraction (0..1, for the thumbnail fill) and the
/// human label shown on the right (e.g. "Finished", "23m left", "2m in · 4%").</summary>
public readonly record struct HistoryRowState(HistoryStateKind Kind, double Percent, string Label);

/// <summary>Pure presentation helpers for the History list: day-bucketing, the relative "when" label,
/// the resume-state label, and a short folder breadcrumb. No engine or UI dependency, so it is unit
/// tested headlessly. Mirrors the Claude Design spec (design/OK-Player-History.dc.html — deriveState,
/// the bucket table and the master "when" strings) exactly.</summary>
public static class HistoryFormat
{
    /// <summary>How long history is kept, for "Everything you've opened · …" and "End of history · …". The words of
    /// the shared core (<c>retention_summary</c>).</summary>
    /// <param name="days">The setting; 0 keeps everything.</param>
    public static string RetentionLabel(int days) => days <= 0 ? "kept forever" : $"keeping last {days} day{(days == 1 ? "" : "s")}";

    /// <summary>What Settings says after the viewer chose how long history is kept.</summary>
    /// <param name="saved">The choice was written down. Nothing was removed otherwise.</param>
    /// <param name="days">What is kept now, as the settings file has it.</param>
    public static string RetentionChangeLabel(bool saved, int days, int pruned) =>
        !saved ? "Not saved: the settings file can't be written right now. Nothing was removed"
        : days <= 0 ? "History kept forever"
        : pruned > 0 ? $"Removed {pruned} older item{(pruned == 1 ? "" : "s")}"
        : "Retention updated";

    /// <summary>What the viewer is told after "Remove from history", on Home and in History.</summary>
    public static string RemovalLabel(HistoryEditResult result) => result == HistoryEditResult.NotSaved
        ? "Not removed: the history could not be saved. Try again" : "Removed from history";

    /// <summary>What the viewer is told after "Remove" for all missing files. When none of them went, they need not be back:
    /// their drive may have been taken away while the question was open.</summary>
    public static string MissingRemovedLabel(HistoryEditResult result) => result switch
    {
        HistoryEditResult.Done => "Missing files removed from history",
        HistoryEditResult.NoAnswer => "Nothing removed: the disk did not answer in time",
        HistoryEditResult.NotSaved => "Nothing removed: the history could not be saved",
        _ => "Nothing removed: the files may still be there",
    };

    /// <summary>Whether what plays is written down, for the foot of Home and History.</summary>
    public static string RecordingLabel(bool isPrivate) => isPrivate ? "Private mode" : "Recording history";

    /// <summary>Why a bookmark or a chapter was not added, in the words of the shared core.</summary>
    /// <param name="fromPrivate"><see cref="HistoryService.IsFromPrivate"/>: the session itself may be over.</param>
    /// <param name="mark">"bookmark" or "chapter".</param>
    /// <returns>Null when there is no such reason, as for a stream or for a mark that is there already.</returns>
    public static string? NotAddedLabel(bool isPrivate, bool removed, bool fromPrivate, string mark) =>
        isPrivate ? $"Private session — {mark} not saved"
        : removed ? $"Removed from history — reopen the file to save {mark}s"
        : fromPrivate ? $"Open since the private session — reopen the file to save {mark}s"
        : null;

    /// <summary>The same for a new name that was not taken.</summary>
    public static string? NotRenamedLabel(bool isPrivate, bool removed, bool fromPrivate, string mark) =>
        isPrivate ? $"Private session — {mark} not renamed"
        : removed ? $"Removed from history — reopen the file to rename {mark}s"
        : fromPrivate ? $"Open since the private session — reopen the file to rename {mark}s"
        : null;

    /// <summary>Bucket a file by its last-opened day relative to <paramref name="nowLocal"/>:
    /// same day → Today, one day back → Yesterday, 2–6 days → EarlierThisWeek (a rolling week, not the
    /// calendar week), 7+ → Earlier. A future timestamp (clock skew) folds into Today.</summary>
    public static HistoryBucket BucketFor(DateTime lastOpenedLocal, DateTime nowLocal)
    {
        int days = (nowLocal.Date - lastOpenedLocal.Date).Days;
        if (days <= 0) return HistoryBucket.Today;
        if (days == 1) return HistoryBucket.Yesterday;
        if (days <= 6) return HistoryBucket.EarlierThisWeek;
        return HistoryBucket.Earlier;
    }

    /// <summary>The upper-case group header for a bucket (matches the design's bucket table).</summary>
    public static string BucketHeader(HistoryBucket bucket) => bucket switch
    {
        HistoryBucket.Today => "TODAY",
        HistoryBucket.Yesterday => "YESTERDAY",
        HistoryBucket.EarlierThisWeek => "EARLIER THIS WEEK",
        _ => "EARLIER",
    };

    /// <summary>The right-column timestamp label: "Today 21:14", "Yest. 16:40", a weekday + time
    /// ("Tue 21:48") within the week, else a day + month ("12 Jun"). 24-hour clock and invariant
    /// weekday/month names so the English UI never localizes to "вт"/"июн".</summary>
    public static string WhenLabel(DateTime lastOpenedLocal, DateTime nowLocal)
    {
        return BucketFor(lastOpenedLocal, nowLocal) switch
        {
            HistoryBucket.Today => "Today " + lastOpenedLocal.ToString("HH:mm", CultureInfo.InvariantCulture),
            HistoryBucket.Yesterday => "Yest. " + lastOpenedLocal.ToString("HH:mm", CultureInfo.InvariantCulture),
            HistoryBucket.EarlierThisWeek => lastOpenedLocal.ToString("ddd HH:mm", CultureInfo.InvariantCulture),
            _ => lastOpenedLocal.ToString("d MMM", CultureInfo.InvariantCulture),
        };
    }

    /// <summary>Resume state for a row. Finished files show a chip; files still in the opening part
    /// (<see cref="OkPlayer.Core.RecentsShelf.OpeningEnd"/>), which open from the start, show a
    /// "barely started" hint ("3m in · 4%"); everything else shows time remaining ("23m left").
    /// Minutes are clamped to ≥ 1 so a just-started or nearly-done file never reads "0m".</summary>
    public static HistoryRowState DeriveState(string path, double position, double duration, bool finished)
    {
        if (finished)
            return new HistoryRowState(HistoryStateKind.Finished, 0, "");
        bool known = OkPlayer.Core.RecentsShelf.IsDurationKnown(duration);
        double pct = known ? position / duration : 0;
        if (!known || position <= OkPlayer.Core.RecentsShelf.OpeningEnd(path, duration))
        {
            int minIn = Math.Max(1, (int)Math.Round(position / 60));
            return new HistoryRowState(HistoryStateKind.Barely, pct, $"{minIn}m in · {(int)Math.Round(pct * 100)}%");
        }
        return new HistoryRowState(HistoryStateKind.Progress, pct, $"{MinutesLeft(duration - position)}m left");
    }

    /// <summary>Whether a card of the grid has the dark badge over its picture. Without a length there is no time to tell,
    /// only that the file was finished or is not there.</summary>
    public static bool HasCardBadge(HistoryStateKind kind, double? duration, bool available) =>
        !available || kind == HistoryStateKind.Finished || OkPlayer.Core.RecentsShelf.IsDurationKnown(duration);

    /// <summary>The same for a card of Home, with the hours by themselves: "1h 52m left". Home and History round alike, so
    /// one film never has two times.</summary>
    public static string TimeLeft(double seconds)
    {
        int minutes = MinutesLeft(seconds);
        return minutes >= 60 ? $"{minutes / 60}h {minutes % 60}m left" : $"{minutes}m left";
    }

    private static int MinutesLeft(double seconds) => Math.Max(1, (int)Math.Ceiling(seconds / 60));

    /// <summary>A short location breadcrumb for the row's secondary line: the last two folder segments
    /// of the file's directory joined with " › " (e.g. "Severance › Season 02"). Bare drive roots
    /// ("D:") are dropped from the breadcrumb but kept as a fallback when nothing else remains.
    /// Splits on both separators explicitly — OK Player is Windows-only (paths use '\'), but the
    /// engine-agnostic Core tests run headless on Linux, where Path.GetDirectoryName wouldn't see '\'.</summary>
    public static string FolderLabel(string path)
    {
        if (string.IsNullOrEmpty(path))
            return string.Empty;
        if (YouTubeLink.Classify(path, out _) == YouTubeLinkKind.Video)
            return "YouTube";
        string[] parts = path.Split(new[] { '\\', '/' }, StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length <= 1)
            return string.Empty; // just a bare filename — no folder to show
        // Drop the file name (last part), then the bare drive letter ("C:") so it doesn't eat a slot.
        string[] dirs = parts.Take(parts.Length - 1).Where(s => !(s.Length == 2 && s[1] == ':')).ToArray();
        if (dirs.Length == 0)
            return parts[^2]; // e.g. a drive-root file "C:\clip.mkv" -> "C:"
        int take = Math.Min(2, dirs.Length);
        return string.Join(" › ", dirs[^take..]);
    }
}
