using System;
using System.IO;
using System.Threading.Tasks;
using OkPlayer.App.Services;

namespace OkPlayer.Core;

/// <summary>Why a file cannot go to the Recycle Bin. It stays where it is.</summary>
public enum TrashProblem
{
    /// <summary>An address, not a file.</summary>
    NotLocal,
    NotThere,
    /// <summary>A symbolic link: moving it would leave the film where it is, and following it would take a file from
    /// a place that History doesn't show.</summary>
    Link,
    /// <summary>Only in the cloud: Windows deletes such a file here without the Recycle Bin.</summary>
    OnlineOnly,
    Network,
    /// <summary>A stick, a card or a disc: these have no Recycle Bin.</summary>
    Removable,
    /// <summary>The Recycle Bin of the drive is switched off, or Windows doesn't say that it is on.</summary>
    BinOff,
    TooBig,
    NoAccess,
    InUse,
    /// <summary>Windows gave up, or would have deleted the file for good and was stopped.</summary>
    Failed,
}

/// <summary>What the disk says of a file before it is moved.</summary>
/// <param name="BinRoom">The most the Recycle Bin of the drive takes, in bytes. Null when it is off or not known.</param>
public sealed record TrashFacts(
    bool Exists = true, bool IsLink = false, bool IsOnlineOnly = false, DriveType Drive = DriveType.Fixed,
    long Size = 0, long? BinRoom = null, bool AccessDenied = false, bool InUse = false);

/// <summary>What became of a file that was handed to the Recycle Bin.</summary>
public enum RecycleResult
{
    /// <summary>Windows named its place in the Recycle Bin.</summary>
    InBin,
    /// <summary>It is where it was.</summary>
    NotMoved,
    /// <summary>It is gone from its place, and Windows did not say that it is in the Recycle Bin.</summary>
    Unconfirmed,
}

/// <summary>The Recycle Bin of the system. Both calls can take seconds on a sleeping drive.</summary>
public interface IRecycleBin
{
    TrashFacts Look(string path);

    /// <summary>Move the file so that it can be restored, or leave it.</summary>
    RecycleResult Recycle(string path);
}

public enum TrashEnd
{
    Cancelled,
    /// <summary>Nothing was moved, and History is as it was.</summary>
    Refused,
    Moved,
    /// <summary>In the Recycle Bin, but History could not be saved and still has the entry.</summary>
    MovedHistoryNotSaved,
    /// <summary>See <see cref="RecycleResult.Unconfirmed"/>. The entry stays.</summary>
    Unconfirmed,
}

/// <param name="Problem">Set when refused.</param>
/// <param name="Closed">It was playing, and was closed for this.</param>
/// <param name="Forgotten">Its entry was removed now. False when it was gone already.</param>
public readonly record struct TrashOutcome(TrashEnd End, TrashProblem? Problem = null, bool Closed = false, bool Forgotten = false);

/// <summary>"Move to Trash" of an entry of History: the file goes to the Recycle Bin, then the entry goes. Never deletes
/// a file for good, and touches no other file.</summary>
/// <param name="forget">Removes the entry.</param>
/// <param name="close">Closes the file if it plays. True when it did.</param>
/// <param name="pause">Between two looks at a file in use.</param>
public sealed class HistoryTrash(
    IRecycleBin bin, Func<string, HistoryEditResult> forget, Func<string, bool> close, Func<Task>? pause = null)
{
    /// <summary>A player that was told to stop needs a moment to let go of the file.</summary>
    private const int LooksAtFileInUse = 12;

    private readonly Func<Task> _pause = pause ?? (() => Task.Delay(250));

    /// <summary>Why the file cannot be moved, or null. In doubt it cannot.</summary>
    internal static TrashProblem? ProblemOf(TrashFacts facts) =>
        !facts.Exists ? TrashProblem.NotThere
        : facts.Drive == DriveType.Network ? TrashProblem.Network
        : facts.IsLink ? TrashProblem.Link
        : facts.IsOnlineOnly ? TrashProblem.OnlineOnly
        : facts.Drive != DriveType.Fixed ? TrashProblem.Removable
        : facts.BinRoom is not { } room ? TrashProblem.BinOff
        : facts.Size > room ? TrashProblem.TooBig
        : facts.AccessDenied ? TrashProblem.NoAccess
        : facts.InUse ? TrashProblem.InUse
        : null;

    /// <param name="confirm">Asks the viewer. Only called for a file that can be moved.</param>
    public async Task<TrashOutcome> MoveAsync(string path, Func<Task<bool>> confirm)
    {
        if (await LookAsync(path) is { } known and not TrashProblem.InUse) // the player may be what uses it
            return new(TrashEnd.Refused, known);
        if (!await confirm())
            return new(TrashEnd.Cancelled);
        // The question may have been open for long. Look again before the playback is closed for nothing.
        if (await LookAsync(path) is { } changed and not TrashProblem.InUse)
            return new(TrashEnd.Refused, changed);

        bool closed = close(path);
        TrashProblem? problem = await LookAsync(path);
        for (int look = 1; problem == TrashProblem.InUse && look < LooksAtFileInUse; look++)
        {
            await _pause();
            problem = await LookAsync(path);
        }
        if (problem is not null)
            return new(TrashEnd.Refused, problem, closed);

        switch (await Task.Run(() => bin.Recycle(path)))
        {
            case RecycleResult.NotMoved:
                return new(TrashEnd.Refused, TrashProblem.Failed, closed);
            case RecycleResult.Unconfirmed:
                return new(TrashEnd.Unconfirmed, Closed: closed);
        }
        HistoryEditResult entry = forget(path);
        return entry == HistoryEditResult.NotSaved
            ? new(TrashEnd.MovedHistoryNotSaved, Closed: closed)
            : new(TrashEnd.Moved, Closed: closed, Forgotten: entry == HistoryEditResult.Done);
    }

    private async Task<TrashProblem?> LookAsync(string path) =>
        path.Contains("://", StringComparison.Ordinal) ? TrashProblem.NotLocal
        : ProblemOf(await Task.Run(() => bin.Look(path)));

    /// <summary>What the viewer is told, or null after Cancel.</summary>
    /// <param name="name">The name of the file.</param>
    public static string? Say(TrashOutcome outcome, string name) => outcome.End switch
    {
        TrashEnd.Cancelled => null,
        TrashEnd.Moved => outcome.Forgotten ? "Moved to Trash and removed from history" : "Moved to Trash",
        TrashEnd.MovedHistoryNotSaved => $"\u201C{name}\u201D is in Trash, but history could not be saved and still lists it",
        TrashEnd.Unconfirmed => $"\u201C{name}\u201D is gone from its folder, but Windows did not confirm that it is in the Recycle Bin",
        _ => $"\u201C{name}\u201D was not moved: {Reason(outcome.Problem)}" + (outcome.Closed ? ". Playback was closed" : string.Empty),
    };

    private static string Reason(TrashProblem? problem) => problem switch
    {
        TrashProblem.NotLocal => "it is not a file on this computer",
        TrashProblem.NotThere => "it is no longer there",
        TrashProblem.Link => "it is a link to another file",
        TrashProblem.OnlineOnly => "it is only in the cloud, and Windows would delete it without the Recycle Bin",
        TrashProblem.Network => "a network drive has no Recycle Bin, so it would be deleted for good",
        TrashProblem.Removable => "this drive has no Recycle Bin, so it would be deleted for good",
        TrashProblem.BinOff => "the Recycle Bin is off for this drive, so it would be deleted for good",
        TrashProblem.TooBig => "it is too big for the Recycle Bin and would be deleted for good",
        TrashProblem.NoAccess => "Windows does not let you delete it",
        TrashProblem.InUse => "another program is using it",
        _ => "Windows could not put it in the Recycle Bin",
    };
}

/// <summary>What the settings of Windows say about the Recycle Bin of a drive.</summary>
public static class RecycleBinRoom
{
    /// <summary>The most it takes, in bytes, or null when files are deleted at once.</summary>
    /// <param name="switchedOff">"Don't move files to the Recycle Bin", chosen for the drive or by a policy.</param>
    /// <param name="maxMegabytes">The size chosen for the drive. Null while Windows has written none down.</param>
    /// <param name="policyPercent">The size set by a policy, in percent of the drive.</param>
    /// <param name="driveSize">In bytes.</param>
    public static long? Of(bool switchedOff, long? maxMegabytes, int? policyPercent, long driveSize)
    {
        if (switchedOff || driveSize <= 0)
            return null;
        // What Windows takes by itself is at least a twentieth of the drive.
        long room = maxMegabytes is { } megabytes ? megabytes * 1024 * 1024 : driveSize / 20;
        return policyPercent is { } percent ? Math.Min(room, driveSize / 100 * percent) : room;
    }
}
