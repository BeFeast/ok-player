using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Playlists;

/// <summary>What a look at the disk says about an entry of a playlist.</summary>
public enum EntryState
{
    /// <summary>Not looked at yet, or not a file.</summary>
    Unknown,
    Present,
    /// <summary>The drive or share is there, the file is not.</summary>
    Missing,
    /// <summary>The whole drive or share is away, so nothing is known about the file.</summary>
    DriveAway,
}

/// <summary>Looks for the files of a playlist. A share that is away can take a minute to say so, so this never runs on
/// the UI thread, and each drive or share is asked for only once.</summary>
public static class PlaylistFiles
{
    /// <summary>The state of each entry, on a thread of its own.</summary>
    public static Task<IReadOnlyList<EntryState>> LookAsync(IReadOnlyList<PlaylistEntry> entries, CancellationToken cancel) =>
        Task.Factory.StartNew(() => Look(entries, File.Exists, Directory.Exists, Path.GetPathRoot, cancel),
            cancel, TaskCreationOptions.LongRunning, TaskScheduler.Default);

    /// <param name="rootOf">The drive or share a path is on.</param>
    internal static IReadOnlyList<EntryState> Look(IReadOnlyList<PlaylistEntry> entries, Func<string, bool> fileExists,
        Func<string, bool> folderExists, Func<string, string?> rootOf, CancellationToken cancel = default)
    {
        var roots = new Dictionary<string, bool>(StringComparer.OrdinalIgnoreCase);
        var states = new EntryState[entries.Count];
        for (int i = 0; i < states.Length; i++)
        {
            cancel.ThrowIfCancellationRequested();
            if (entries[i].Source is not PlaylistSource.Local { Path: var path })
                continue;
            string root = rootOf(path) ?? "";
            if (!roots.TryGetValue(root, out bool there))
                roots[root] = there = folderExists(root);
            states[i] = !there ? EntryState.DriveAway : fileExists(path) ? EntryState.Present : EntryState.Missing;
        }
        return states;
    }
}
