using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Library;

public enum FolderState
{
    /// <summary>Nothing has come from it yet. A disk may be starting.</summary>
    Waiting,
    Reading,
    Ready,
    /// <summary>Some of what is in it could not be read.</summary>
    Partial,
    /// <summary>Its disk or server is not there or does not answer.</summary>
    Unavailable,
    Denied,
    /// <summary>The disk is there and the folder is not.</summary>
    Missing,
}

/// <param name="Path">As the list has it.</param>
/// <param name="Shown">Where the paths of its videos begin.</param>
/// <param name="Videos">How many are listed now, with those that cannot be opened.</param>
public sealed record LibraryFolder(string Path, string Shown, string Name, FolderState State, int Videos);

/// <param name="Path">Where the video is, or null and <paramref name="Problem"/> says why it does not open.</param>
public sealed record VideoToOpen(string? Path, string? Problem);

/// <summary>
/// The folders with videos the viewer chose, and what is in them, for as long as the app runs. The shared core keeps
/// the choice; <see cref="FolderScan"/> reads the folders, each by itself, so one that is silent holds up no other.
/// Nothing here writes to those folders, and what was found in them is never saved.
/// </summary>
public sealed class FolderLibrary : IDisposable
{
    private sealed class Entry(string path)
    {
        public readonly string Path = path, Shown = FolderScan.Shown(path);
        public FolderScanResult? Last;
        public List<ScannedMedia> Found = []; // by the scan that runs
        public CancellationTokenSource? Running;
        public FolderState State = FolderState.Waiting;

        /// <summary>What was known stays on screen until the scan has found it again, or is over.</summary>
        public IReadOnlyList<ScannedMedia> Media()
        {
            IReadOnlyList<ScannedMedia> last = Last?.Media ?? [];
            if (Found.Count == 0)
                return last;
            if (last.Count == 0)
                return [.. Found];
            var again = Found.Select(item => item.ShownPath).ToHashSet(FolderScan.Paths);
            return [.. Found, .. last.Where(item => !again.Contains(item.ShownPath))];
        }

        public int Count => Math.Max(Found.Count, Last?.Media.Count ?? 0);
    }

    /// <summary>As deep as the other platforms go. Links in a circle end by themselves.</summary>
    private const int Depth = 64;

    private readonly object _lock = new();
    private readonly SemaphoreSlim _editing = new(1); // one change of the list at a time, so the last one is what is shown
    private readonly Func<IChosenFolders> _open;
    private readonly FolderScan _scan;
    private IChosenFolders? _chosen; // under _lock, as are those below
    private List<Entry> _entries = [];
    private string? _problem;
    private bool _private, _loaded, _disposed;

    /// <param name="open">Opens the list of folders. Called once, off the UI thread.</param>
    public FolderLibrary(Func<IChosenFolders> open, bool isPrivate)
        : this(open, isPrivate, RealFolderFiles.Instance, Patience.Shared) { }

    /// <param name="dropped">The limits for a dropped folder. The viewer waits for that one, and not for a library: so
    /// here a server behind a link has as long as any disk to wake up, which also keeps it from counting as silent for
    /// the rest of the app, and everything behind links is read.</param>
    internal FolderLibrary(Func<IChosenFolders> open, bool isPrivate, IFolderFiles files, Patience patience, FolderScan? dropped = null)
    {
        dropped ??= new FolderScan();
        (_open, _private) = (open, isPrivate);
        _scan = new FolderScan
        {
            Files = files, Patience = patience, MaxDepth = Depth, Leave = IsLeft,
            RootPatience = dropped.RootPatience, LinkPatience = dropped.RootPatience,
            LinkedBudget = TimeSpan.MaxValue, MaxLinks = int.MaxValue,
        };
    }

    /// <summary>Adds what was known to a new scan. Slow for thousands of videos, so not under the lock, which the
    /// window takes several times a second.</summary>
    internal Func<FolderScanResult, FolderScanResult?, FolderScanResult> Merge { get; init; } = (result, last) => result.KeepUnread(last);

    /// <summary>The list, the state of a folder or the problem is different now. Raised on any thread. Videos that are
    /// found meanwhile are not announced one by one.</summary>
    public event Action? Changed;

    /// <summary>The list was read, so an empty one means that nothing is chosen.</summary>
    public bool Loaded { get { lock (_lock) return _loaded; } }

    /// <summary>Why the list could not be read, or null.</summary>
    public string? Problem { get { lock (_lock) return _problem; } }

    public bool IsPrivate { get { lock (_lock) return _private; } }

    /// <summary>The folders in the order they were added.</summary>
    public IReadOnlyList<LibraryFolder> Folders
    {
        get
        {
            lock (_lock)
                return [.. _entries.Select(entry =>
                    new LibraryFolder(entry.Path, entry.Shown, NameOf(entry.Path), entry.State, entry.Count))];
        }
    }

    /// <summary>The list can be used in a private session but not changed.</summary>
    public void SetPrivate(bool enabled)
    {
        lock (_lock)
        {
            _private = enabled;
            if (!_disposed)
                _chosen?.SetPrivate(enabled);
        }
        Changed?.Invoke();
    }

    /// <summary>Read the list and every folder again. Never fails.</summary>
    /// <returns>Why the list could not be read, or null.</returns>
    public Task<string?> ReloadAsync() => ListAsync(chosen => chosen.Folders(), rescan: true);

    /// <summary>Put a folder on the list and read it.</summary>
    /// <returns>Why it was not added, or null.</returns>
    public Task<string?> AddAsync(string path) => Path.IsPathFullyQualified(path)
        ? ListAsync(chosen => chosen.Choose(path))
        : Task.FromResult<string?>("This place has no folder path and cannot be added.");

    /// <summary>Take a folder off the list. Its files stay.</summary>
    /// <returns>Why it was not removed, or null.</returns>
    public Task<string?> RemoveAsync(string path) => ListAsync(chosen => chosen.Forget(path));

    /// <summary>Stop reading. What was found stays.</summary>
    public void Stop()
    {
        CancellationTokenSource?[] running;
        lock (_lock)
        {
            running = [.. _entries.Select(entry => entry.Running)];
            foreach (Entry entry in _entries)
                entry.Running = null;
        }
        foreach (var scan in running)
            scan?.Cancel();
    }

    public void Dispose()
    {
        Stop();
        IChosenFolders? chosen;
        lock (_lock)
        {
            _disposed = true;
            chosen = _chosen;
        }
        chosen?.Dispose();
    }

    /// <summary>What to list at a place. Takes a while for thousands of videos, so stay off the UI thread.</summary>
    public FolderPage Page(LibraryPlace place)
    {
        List<FolderContents> contents;
        lock (_lock)
            contents = [.. _entries
                .Where(entry => place.IsSearch || FolderScan.Paths.Equals(entry.Path, place.Folder))
                .Select(entry => new FolderContents(entry.Shown, NameOf(entry.Path), entry.Media(), entry.Last?.Places ?? []))];
        return FolderPage.Of(place, contents);
    }

    /// <summary>Look for a video just before it plays: a disk may have gone since it was listed.</summary>
    public Task<VideoToOpen> FindAsync(LibraryRow video) => Task.Factory.StartNew(() =>
    {
        var (path, problem) = _scan.Find(video.Path, MayAsk, CancellationToken.None);
        return new VideoToOpen(path, path is null ? LibraryText.WhyNot(video.Name, problem) : null);
    }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);

    /// <summary>The servers of the chosen folders and of connected network drives, as in a scan.</summary>
    private bool MayAsk(string server)
    {
        if (server.Length == 0)
            return false;
        string[] folders;
        lock (_lock)
            folders = [.. _entries.Select(entry => entry.Path)];
        return folders.Select(folder => NetworkPath.Server(_scan.Files.Where(folder).Root)).OfType<string>()
            .Concat(_scan.Files.ConnectedServers()).Contains(server, StringComparer.OrdinalIgnoreCase);
    }

    private async Task<string?> ListAsync(Func<IChosenFolders, IReadOnlyList<ChosenFolder>> ask, bool rescan = false)
    {
        await _editing.WaitAsync().ConfigureAwait(false);
        try
        {
            IReadOnlyList<ChosenFolder>? folders = await Task.Run(() => Opened() is { } chosen ? ask(chosen) : null).ConfigureAwait(false);
            if (folders is not null)
                Show(folders, rescan);
            return null;
        }
        catch (Exception e) when (e is LocalCatalogException or OkpCoreException or ArgumentException or ObjectDisposedException)
        {
            string problem = e is LocalCatalogException ? e.Message : "The folder list cannot be used now.";
            if (rescan)
            {
                lock (_lock)
                    _problem = problem;
                Changed?.Invoke();
            }
            return problem;
        }
        finally
        {
            _editing.Release();
        }
    }

    /// <summary>Null once the app closes.</summary>
    private IChosenFolders? Opened()
    {
        lock (_lock)
            if (_disposed || _chosen is not null)
                return _disposed ? null : _chosen;
        IChosenFolders opened = _open(); // not under the lock, which the window waits for
        lock (_lock)
        {
            if (!_disposed)
            {
                opened.SetPrivate(_private);
                return _chosen = opened;
            }
        }
        opened.Dispose();
        return null;
    }

    private void Show(IReadOnlyList<ChosenFolder> folders, bool rescan)
    {
        List<Entry> read;
        List<CancellationTokenSource> dropped;
        lock (_lock)
        {
            if (_disposed)
                return;
            List<Entry> before = _entries;
            _entries = [.. folders.Select(folder =>
                before.Find(entry => FolderScan.Paths.Equals(entry.Path, folder.Path)) ?? new Entry(folder.Path))];
            dropped = [.. before.Except(_entries).Select(entry => entry.Running).OfType<CancellationTokenSource>()];
            foreach (Entry entry in before.Except(_entries))
                entry.Running = null; // what its scan still finds counts for nothing
            // A folder that has not answered yet is being asked already.
            read = [.. _entries.Where(entry => rescan
                ? entry.Running is null || entry.State != FolderState.Waiting
                : !before.Contains(entry))];
            (_loaded, _problem) = (true, null);
        }
        dropped.ForEach(scan => scan.Cancel());
        read.ForEach(Read);
        Changed?.Invoke();
    }

    /// <summary>Read one folder on a thread of its own.</summary>
    private void Read(Entry entry)
    {
        var cancel = new CancellationTokenSource();
        CancellationTokenSource? older;
        List<ScannedMedia> found = [];
        string[] others;
        lock (_lock)
        {
            (older, entry.Running) = (entry.Running, cancel);
            // A scan that was given up has no result, but what it found is known.
            if (entry.Found.Count > 0)
                entry.Last = (entry.Last ?? new FolderScanResult([], [], [])) with { Media = entry.Media() };
            (entry.Found, entry.State) = (found, FolderState.Waiting);
            others = [.. _entries.Where(other => other != entry).Select(other => other.Path)];
        }
        older?.Cancel();
        var progress = new ScanProgress(
            Answered: () =>
            {
                lock (_lock)
                {
                    if (entry.Running != cancel || entry.State != FolderState.Waiting)
                        return;
                    entry.State = FolderState.Reading;
                }
                Changed?.Invoke();
            },
            Found: media =>
            {
                if (IsVideo(media))
                    lock (_lock)
                        found.Add(media);
            });
        _ = Task.Factory.StartNew(() =>
        {
            FolderScanResult result;
            try
            {
                result = _scan.Run([entry.Path], others, progress, cancel.Token);
            }
            catch (OperationCanceledException)
            {
                return; // removed, read again, or the window was closed
            }
            result = result with { Media = [.. result.Media.Where(IsVideo)] };
            FolderScanResult? last;
            lock (_lock)
                last = entry.Last; // only the scan that runs changes it
            FolderScanResult merged = Merge(result, last);
            lock (_lock)
            {
                if (entry.Running != cancel)
                    return;
                entry.Last = merged;
                (entry.Running, entry.Found, entry.State) = (null, [], StateOf(entry.Shown, result));
            }
            Changed?.Invoke();
        }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
    }

    private static FolderState StateOf(string shown, FolderScanResult result)
    {
        var self = result.Places.FirstOrDefault(place => FolderScan.Paths.Equals(place.ShownPath, shown));
        if (self is not null && result.First is null)
            return self.Problem switch
            {
                LinkProblem.Missing => FolderState.Missing,
                LinkProblem.Denied => FolderState.Denied,
                _ => FolderState.Unavailable,
            };
        return result.Complete && self is null ? FolderState.Ready : FolderState.Partial;
    }

    private static bool IsVideo(ScannedMedia media) => !MediaFormats.IsAudio(media.Path);

    /// <summary>Hidden files, among them those a Mac leaves beside a video, and what Windows keeps on every disk: a
    /// whole disk may be chosen, and deleted videos are not in the library.</summary>
    private static bool IsLeft(string name) => name.StartsWith('.')
        || name.Equals("$RECYCLE.BIN", StringComparison.OrdinalIgnoreCase)
        || name.Equals("System Volume Information", StringComparison.OrdinalIgnoreCase);

    /// <summary>A disk or share has no name of its own.</summary>
    internal static string NameOf(string path) => Path.GetFileName(path) is { Length: > 0 } name ? name : path;
}
