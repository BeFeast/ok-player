using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core;

/// <summary>What a look at the disk says about a remembered local file.</summary>
public enum FileAvailability
{
    Present,
    /// <summary>Proven deleted or moved.</summary>
    Missing,
    /// <summary>Not reachable, but its drive may only be disconnected.</summary>
    Offline,
}

/// <summary>Tells a deleted file from one whose drive is away, by the rules of the shared core
/// (okp-session, history/missing.rs). In doubt a file is offline: a wrong "missing" would cost its history,
/// a wrong "offline" costs nothing.</summary>
public static class FileCheck
{
    /// <summary>Looks at the disk, which can take seconds on a sleeping drive — never call it on the UI
    /// thread. A URL or a network path is always present: it is not probed (see <see cref="NetworkPath"/>).</summary>
    public static FileAvailability Check(string path) => Check(path, OwnFolders(), ProbeDriveType);

    /// <param name="path">The remembered path.</param>
    /// <param name="ownFolders">Folders where a missing parent folder means it was deleted. Elsewhere it may
    /// belong to another drive that had the same letter, or to a volume mounted in a folder.</param>
    /// <param name="rootDriveType">The kind of drive at a root; null when it can't be told.</param>
    internal static FileAvailability Check(string path, IReadOnlyCollection<string> ownFolders,
                                           Func<string, DriveType?> rootDriveType)
    {
        if (path.Contains("://", StringComparison.Ordinal) || NetworkPath.IsNetwork(path, rootDriveType) || File.Exists(path))
            return FileAvailability.Present;
        try
        {
            return IsProvenMissing(path, ownFolders, rootDriveType) ? FileAvailability.Missing : FileAvailability.Offline;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or ArgumentException
                                      or NotSupportedException or System.Security.SecurityException)
        {
            return FileAvailability.Offline; // it can't be read, so nothing is proven
        }
    }

    private static bool IsProvenMissing(string path, IReadOnlyCollection<string> ownFolders,
                                        Func<string, DriveType?> rootDriveType)
    {
        string plain = path.StartsWith(@"\\?\", StringComparison.Ordinal) ? path[4..] : path;
        if (!Path.IsPathFullyQualified(plain))
            return false;
        plain = Path.GetFullPath(plain);
        string root = Path.GetPathRoot(plain)!;
        // Any stick or disc gets the same letter, so a removable drive that is there now proves nothing.
        if (rootDriveType(root) is not (DriveType.Fixed or DriveType.Ram) || !Directory.Exists(root))
            return false;
        if (!IsNotFound(path) || IsBehindLink(plain, root))
            return false;
        string? folder = Path.GetDirectoryName(plain);
        string? last = ClosestFolder(plain);
        // An unmounted volume leaves an empty folder where its files were, so an empty one proves nothing,
        // be it the file's own folder or the last one still there.
        return last is not null && HoldsFiles(last)
            && (string.Equals(last, folder, StringComparison.OrdinalIgnoreCase) || ownFolders.Any(own => IsBelow(plain, own)));
    }

    /// <summary>The closest folder above <paramref name="path"/> that still exists; null when none does.
    /// Looks at the disk.</summary>
    public static string? ClosestFolder(string path)
    {
        string? folder = Path.GetDirectoryName(path);
        while (folder is not null && !Directory.Exists(folder))
            folder = Path.GetDirectoryName(folder);
        return string.IsNullOrEmpty(folder) ? null : folder;
    }

    /// <summary>The disk answered that nothing has this name, rather than refusing to say. File.Exists is
    /// false for both.</summary>
    private static bool IsNotFound(string path)
    {
        try
        {
            File.GetAttributes(path);
            return false; // a folder, or a link whose target is gone
        }
        catch (Exception ex) when (ex is FileNotFoundException or DirectoryNotFoundException)
        {
            return true;
        }
    }

    /// <summary>The path leads through a symbolic link or junction, so it names a place that may be on
    /// another drive.</summary>
    private static bool IsBehindLink(string path, string root)
    {
        for (string? part = path; part is not null && part != root; part = Path.GetDirectoryName(part))
            if (new DirectoryInfo(part).LinkTarget is not null)
                return true;
        return false;
    }

    /// <summary>Whether the folder holds more than hidden files such as desktop.ini.</summary>
    private static bool HoldsFiles(string folder)
        => new DirectoryInfo(folder).EnumerateFileSystemInfos()
            .Any(entry => !entry.Name.StartsWith('.') && (entry.Attributes & FileAttributes.Hidden) == 0);

    private static bool IsBelow(string path, string folder)
        => path.StartsWith(Path.TrimEndingDirectorySeparator(folder) + Path.DirectorySeparatorChar,
                           StringComparison.OrdinalIgnoreCase);

    private static string[] OwnFolders()
        => new[] { Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), Path.GetTempPath() }
            .Where(folder => Path.IsPathFullyQualified(folder) && Path.GetDirectoryName(folder) is not null)
            .ToArray();

    private static DriveType? ProbeDriveType(string root)
    {
        try { return new DriveInfo(root).DriveType; }
        catch (Exception ex) when (ex is ArgumentException or IOException or UnauthorizedAccessException) { return null; }
    }
}

/// <summary>The last answer for each remembered file and the background look that renews it. Asking never
/// touches the disk, so a drive that hangs can't freeze the window.</summary>
public sealed class MissingFiles
{
    private readonly Func<string, FileAvailability> _check;
    private readonly TimeSpan _confirmTimeout;
    private readonly object _lock = new();
    private readonly Dictionary<string, FileAvailability> _known = new(StringComparer.OrdinalIgnoreCase);
    private HashSet<string> _pending = new(StringComparer.OrdinalIgnoreCase); // each file once, however often asked for
    private bool _running;
    private int _confirming; // 1 while a last look is out, on a disk that may be hanging

    /// <summary>Raised on a background thread when a look changed an answer.</summary>
    public event Action? Changed;

    /// <param name="check">Looks at one file.</param>
    /// <param name="confirmTimeout">How long <see cref="ConfirmAsync"/> waits for the disk; one second by default.</param>
    public MissingFiles(Func<string, FileAvailability> check, TimeSpan? confirmTimeout = null)
    {
        _check = check;
        _confirmTimeout = confirmTimeout ?? TimeSpan.FromSeconds(1);
    }

    /// <summary>The last answer, or null while the disk has not given one.</summary>
    public FileAvailability? Last(string path)
    {
        lock (_lock)
            return _known.TryGetValue(path, out var found) ? found : null;
    }

    /// <summary>Have the files looked at again in the background.</summary>
    public void Request(IEnumerable<string> paths)
    {
        lock (_lock)
        {
            _pending.UnionWith(paths);
            if (_running || _pending.Count == 0)
                return; // the look that is under way takes these along
            _running = true;
        }
        Task.Factory.StartNew(Run, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
    }

    /// <summary>The file was just seen at this place.</summary>
    public void MarkPresent(string path)
    {
        lock (_lock)
            _known[path] = FileAvailability.Present;
    }

    /// <summary>Look once more and return the files that are still missing, or null when the disk does not
    /// answer in time. A late answer changes nothing, and until it is there a further look is refused.</summary>
    public async Task<IReadOnlyList<string>?> ConfirmAsync(IReadOnlyCollection<string> paths)
    {
        if (Interlocked.Exchange(ref _confirming, 1) == 1)
            return null;
        Task<List<string>> look = Task.Factory.StartNew(() =>
        {
            try { return paths.Where(path => _check(path) == FileAvailability.Missing).ToList(); }
            finally { Volatile.Write(ref _confirming, 0); }
        }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
        Task first = await Task.WhenAny(look, Task.Delay(_confirmTimeout)).ConfigureAwait(false);
        return first == look ? await look.ConfigureAwait(false) : null;
    }

    private void Run()
    {
        while (true)
        {
            HashSet<string> paths;
            lock (_lock)
            {
                if (_pending.Count == 0)
                {
                    _running = false;
                    return;
                }
                paths = _pending;
                _pending = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            }
            bool changed = false;
            foreach (string path in paths)
            {
                FileAvailability found = _check(path);
                lock (_lock)
                {
                    changed |= _known.GetValueOrDefault(path, FileAvailability.Present) != found;
                    _known[path] = found;
                }
            }
            if (changed)
                Changed?.Invoke();
        }
    }
}
