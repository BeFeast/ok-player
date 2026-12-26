using System;
using System.Collections.Generic;
using System.IO;
using System.Threading.Tasks;
using OkPlayer.App.Services;

namespace OkPlayer.Core;

/// <summary>Why a file cannot go to the Recycle Bin. It stays where it is.</summary>
public enum TrashProblem
{
    /// <summary>An address, not a file.</summary>
    NotLocal,
    /// <summary>History has only a part of the path, from an old version. Which file it means depends on where the
    /// player runs.</summary>
    NotFullPath,
    /// <summary>The shell would read the name differently, and could take another file.</summary>
    OddName,
    NotThere,
    /// <summary>Another file has taken its place since the viewer was asked.</summary>
    Replaced,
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
    /// <summary>Windows did not say what the file is.</summary>
    Unclear,
    NoAccess,
    InUse,
    /// <summary>Windows gave up, or would have deleted the file for good and was stopped.</summary>
    Failed,
}

/// <summary>Which file it is, whatever its name: the volume, and the number of the file there.</summary>
public readonly record struct FileIdentity(ulong Volume, ulong Low, ulong High);

/// <summary>What the disk says of a file before it is moved.</summary>
/// <param name="BinRoom">The most the Recycle Bin of the drive takes, in bytes. Null when it is off or not known.</param>
/// <param name="File">Null when Windows doesn't say.</param>
/// <param name="IsUnclear">Something that decides could not be read.</param>
/// <param name="HasOddName">See <see cref="TrashPath"/>; for the place where the file really is.</param>
public sealed record TrashFacts(
    bool Exists = true, bool IsLink = false, bool IsOnlineOnly = false, DriveType Drive = DriveType.Fixed,
    long Size = 0, long? BinRoom = null, bool AccessDenied = false, bool InUse = false,
    FileIdentity? File = null, bool IsUnclear = false, bool HasOddName = false);

/// <summary>What became of a file that was handed to the Recycle Bin.</summary>
public enum RecycleResult
{
    /// <summary>Windows named its place in the Recycle Bin.</summary>
    InBin,
    /// <summary>It is where it was.</summary>
    NotMoved,
    /// <summary>It was gone before anything was done.</summary>
    Gone,
    /// <summary>It went away meanwhile, and Windows did not say that it is in the Recycle Bin.</summary>
    Unconfirmed,
    /// <summary>Nobody could tell whether it is still there.</summary>
    Unchecked,
}

/// <summary>The Recycle Bin of the system. Both calls can take seconds on a sleeping drive.</summary>
public interface IRecycleBin
{
    TrashFacts Look(string path);

    /// <summary>Move the file so that it can be restored, or leave it.</summary>
    /// <param name="expected">The file that the viewer was asked about. Any other one stays. Null for the one that is
    /// there now.</param>
    RecycleResult Recycle(string path, FileIdentity? expected = null);
}

public enum TrashEnd
{
    Cancelled,
    /// <summary>Nothing was moved, and History is as it was.</summary>
    Refused,
    Moved,
    /// <summary>In the Recycle Bin, but its entry could not be removed.</summary>
    MovedHistoryNotSaved,
    /// <summary>See <see cref="RecycleResult.Unconfirmed"/>. The entry stays.</summary>
    Unconfirmed,
    /// <summary>See <see cref="RecycleResult.Unchecked"/>. The entry stays.</summary>
    Unchecked,
}

/// <param name="Problem">Set when refused.</param>
/// <param name="Closed">It was playing, and was closed for this.</param>
/// <param name="BroughtBack">It was closed for nothing, and is open again where it was, paused.</param>
/// <param name="Forgotten">Its entry was removed now. False when it was gone already.</param>
public readonly record struct TrashOutcome(
    TrashEnd End, TrashProblem? Problem = null, bool Closed = false, bool BroughtBack = false, bool Forgotten = false);

/// <summary>"Move to Trash" of an entry of History, in the order of Linux (<c>history_actions.rs</c>): the file goes to the
/// Recycle Bin, then what plays of it is closed, and it leaves the queues and History. Never deletes a file for good, and touches no other
/// file.</summary>
/// <param name="forget">Removes the entry.</param>
/// <param name="close">Closes the file if it plays. Null when it does not; otherwise what opens it again where it was,
/// paused, and says whether that worked.</param>
/// <param name="drop">Takes the file out of the queues.</param>
/// <param name="over">Follows <paramref name="drop"/> once the entry was removed, or could not be.</param>
/// <param name="log">Told what went wrong on the way.</param>
/// <param name="pause">Between two looks at a file in use.</param>
public sealed class HistoryTrash(
    IRecycleBin bin, Func<string, HistoryEditResult> forget, Func<string, Func<bool>?> close,
    Action<string>? drop = null, Action<Exception>? log = null, Func<Task>? pause = null, Action? over = null)
{
    /// <summary>A player that was told to stop needs a moment to let go of the file.</summary>
    private const int LooksAtFileInUse = 12;

    private readonly Func<Task> _pause = pause ?? (() => Task.Delay(250));

    /// <summary>Why the file cannot be moved, or null. In doubt it cannot.</summary>
    public static TrashProblem? ProblemOf(TrashFacts facts) =>
        !facts.Exists ? TrashProblem.NotThere
        : facts.Drive == DriveType.Network ? TrashProblem.Network
        : facts.HasOddName ? TrashProblem.OddName
        : facts.IsLink ? TrashProblem.Link
        : facts.IsOnlineOnly ? TrashProblem.OnlineOnly
        : facts.IsUnclear ? TrashProblem.Unclear
        : facts.AccessDenied ? TrashProblem.NoAccess
        : facts.Drive != DriveType.Fixed ? TrashProblem.Removable
        : facts.BinRoom is not { } room ? TrashProblem.BinOff
        : facts.Size > room ? TrashProblem.TooBig
        : facts.InUse ? TrashProblem.InUse
        : null;

    /// <summary>The same for a file the viewer was asked about: it must be that one still.</summary>
    private static TrashProblem? ProblemOf(TrashFacts facts, FileIdentity? asked)
    {
        TrashProblem? problem = ProblemOf(facts);
        return problem is (null or TrashProblem.InUse) && facts.File != asked ? TrashProblem.Replaced : problem;
    }

    /// <summary>The last word, when the shell is about to move the file. That it is in use is for the shell to find
    /// out, which may be the one that uses it.</summary>
    public static bool MayStillGo(TrashFacts facts, FileIdentity? expected) =>
        expected is not null && facts.File == expected && ProblemOf(facts) is (null or TrashProblem.InUse);

    /// <param name="confirm">Asks the viewer. Only called for a file that can be moved.</param>
    public async Task<TrashOutcome> MoveAsync(string path, Func<Task<bool>> confirm)
    {
        if (TrashPath.ProblemOf(path) is { } unfit) // before the disk is touched
            return new(TrashEnd.Refused, unfit);
        TrashFacts first = await LookAsync(path);
        FileIdentity? asked = first.File;
        if (ProblemOf(first) is { } known and not TrashProblem.InUse) // the player may be what uses it
            return new(TrashEnd.Refused, known);
        if (!await confirm())
            return new(TrashEnd.Cancelled);

        Func<bool>? bringBack = null;
        TrashProblem? problem = ProblemOf(await LookAsync(path), asked);
        if (problem == TrashProblem.InUse)
        {
            // Mostly the file can be moved while it plays. Here it can't, so that has to end first.
            bringBack = close(path);
            problem = ProblemOf(await LookAsync(path), asked);
            for (int look = 1; problem == TrashProblem.InUse && look < LooksAtFileInUse; look++)
            {
                await _pause();
                problem = ProblemOf(await LookAsync(path), asked);
            }
        }
        if (problem is { } reason)
            return Refused(reason, bringBack);

        switch (await RecycleAsync(path, asked))
        {
            case RecycleResult.InBin:
                return Moved(path, bringBack is not null);
            case RecycleResult.NotMoved:
                return Refused(ProblemOf(await LookAsync(path), asked) ?? TrashProblem.Failed, bringBack);
            case RecycleResult.Gone:
                return Refused(TrashProblem.NotThere, bringBack);
            case RecycleResult.Unconfirmed:
                return new(TrashEnd.Unconfirmed, Closed: bringBack is not null);
            default:
                return new(TrashEnd.Unchecked, Closed: bringBack is not null);
        }
    }

    private TrashOutcome Refused(TrashProblem problem, Func<bool>? bringBack)
    {
        // What has its name now is not what was playing, and nobody asked to open that.
        bool itself = problem is not (TrashProblem.Replaced or TrashProblem.Link or TrashProblem.NotThere);
        return new(TrashEnd.Refused, problem, Closed: bringBack is not null,
            BroughtBack: itself && bringBack is not null && Try(bringBack, false));
    }

    /// <summary>The file is in the Recycle Bin, and nothing that fails from here on may hide that.</summary>
    private TrashOutcome Moved(string path, bool closed)
    {
        closed |= Try(() => close(path) is not null, false); // also when it was closed before: it may be open again
        // Before the entry goes: a queue that holds something removed from History is not kept for the next start.
        Try(() => { drop?.Invoke(path); return true; }, false);
        HistoryEditResult entry = Try(() => forget(path), HistoryEditResult.NotSaved);
        Try(() => { over?.Invoke(); return true; }, false);
        return entry == HistoryEditResult.NotSaved
            ? new(TrashEnd.MovedHistoryNotSaved, Closed: closed)
            : new(TrashEnd.Moved, Closed: closed, Forgotten: entry == HistoryEditResult.Done);
    }

    private T Try<T>(Func<T> step, T otherwise)
    {
        try { return step(); }
        catch (Exception ex)
        {
            log?.Invoke(ex);
            return otherwise;
        }
    }

    private Task<TrashFacts> LookAsync(string path) =>
        Task.Run(() => Try(() => bin.Look(path), new TrashFacts(IsUnclear: true)));

    private Task<RecycleResult> RecycleAsync(string path, FileIdentity? asked) =>
        Task.Run(() => Try(() => bin.Recycle(path, asked), RecycleResult.Unchecked));

    /// <summary>The question. It names the folder: History shows only a part of it.</summary>
    public static (string Title, string Body) Question(string path)
    {
        int end = path.LastIndexOfAny(['\\', '/']);
        return ($"Move \u201C{path[(end + 1)..]}\u201D to Trash?",
            $"In {path[..Math.Max(end, 0)]}\n\n"
            + "You can restore the file from the Recycle Bin. Its history entry goes too, with the saved position, the bookmarks "
            + "and the chapters you added, and those don\u2019t come back.\n\n"
            + "If it is playing, it is closed. Subtitles and other files beside it stay where they are.");
    }

    /// <summary>How long to show what <see cref="Say"/> says, or null for the usual time. Some of it has to be
    /// read.</summary>
    public static TimeSpan? ToastTime(TrashOutcome outcome) =>
        outcome.End is TrashEnd.MovedHistoryNotSaved or TrashEnd.Unconfirmed or TrashEnd.Unchecked ? TimeSpan.FromSeconds(7) : null;

    /// <summary>What the viewer is told, or null after Cancel.</summary>
    /// <param name="name">The name of the file.</param>
    public static string? Say(TrashOutcome outcome, string name) => outcome.End switch
    {
        TrashEnd.Cancelled => null,
        TrashEnd.Moved => outcome.Forgotten ? "Moved to Trash and removed from history" : "Moved to Trash",
        TrashEnd.MovedHistoryNotSaved => $"\u201C{name}\u201D is in Trash, but history could not be saved and may still list it",
        TrashEnd.Unconfirmed => $"\u201C{name}\u201D is gone from its folder, but Windows did not confirm that it is in the Recycle Bin",
        TrashEnd.Unchecked => $"Windows did not say what became of \u201C{name}\u201D. Look for it in its folder and in the Recycle Bin",
        _ => $"\u201C{name}\u201D was not moved: {Reason(outcome.Problem)}"
            + (outcome.BroughtBack ? ". Playback is paused" : outcome.Closed ? ". Playback was closed" : string.Empty),
    };

    private static string Reason(TrashProblem? problem) => problem switch
    {
        TrashProblem.NotLocal => "it is not a file on this computer",
        TrashProblem.NotFullPath => "history does not know its folder",
        TrashProblem.OddName => "Windows could take its name for another file",
        TrashProblem.NotThere => "it is no longer there",
        TrashProblem.Replaced => "another file has taken its place",
        TrashProblem.Link => "it is a link to another file",
        TrashProblem.OnlineOnly => "it is only in the cloud, and Windows would delete it without the Recycle Bin",
        TrashProblem.Network => "a network drive has no Recycle Bin, so it would be deleted for good",
        TrashProblem.Removable => "this drive has no Recycle Bin, so it would be deleted for good",
        TrashProblem.BinOff => "the Recycle Bin is off for this drive, so it would be deleted for good",
        TrashProblem.TooBig => "it is too big for the Recycle Bin and would be deleted for good",
        TrashProblem.Unclear => "Windows does not say enough about it",
        TrashProblem.NoAccess => "Windows does not let you delete it",
        TrashProblem.InUse => "another program is using it",
        _ => "Windows could not put it in the Recycle Bin",
    };
}

/// <summary>What is known of a file after the shell was asked to recycle it.</summary>
public static class RecycleResults
{
    /// <param name="inBin">Windows named its place in the Recycle Bin. That counts, whatever failed afterwards.</param>
    /// <param name="handedOver">The shell was told to begin, and was not stopped.</param>
    /// <param name="stillThere">Null when the disk did not say.</param>
    public static RecycleResult After(bool inBin, bool handedOver, bool? stillThere) =>
        inBin ? RecycleResult.InBin
        : !handedOver || stillThere == true ? RecycleResult.NotMoved
        : stillThere is null ? RecycleResult.Unchecked
        : RecycleResult.Unconfirmed;
}

/// <summary>What the settings of Windows say about the Recycle Bin of a drive.</summary>
public static class RecycleBinRoom
{
    /// <summary>The most it takes, in bytes, or null when files are deleted at once or a setting makes no sense.</summary>
    /// <param name="nukeOnDelete">As the registry has it for the drive, like the next one. Null for what isn't there.</param>
    /// <param name="noRecycleFiles">Of each policy, like the next one.</param>
    public static long? From(
        object? nukeOnDelete, object? maxCapacity, IEnumerable<object?> noRecycleFiles, IEnumerable<object?> percents, long driveSize)
    {
        bool known = true, off = false;
        int? Number(object? value)
        {
            known &= value is null or int;
            return value as int?;
        }
        off |= Number(nukeOnDelete) is not (null or 0);
        foreach (object? value in noRecycleFiles)
            off |= Number(value) is not (null or 0);
        int? least = null; // the stricter policy
        foreach (object? value in percents)
            if (Number(value) is { } percent)
            {
                known &= percent >= 0;
                least = Math.Min(least ?? 100, percent);
            }
        int? megabytes = Number(maxCapacity);
        return known ? Of(off, megabytes is { } number ? (uint)number : null, least, driveSize) : null;
    }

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
