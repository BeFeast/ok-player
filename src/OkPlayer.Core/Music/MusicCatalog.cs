using System;
using System.Collections.Generic;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core.Music;

/// <summary>The music folders and what is in them, for as long as the app runs. Scans run on the thread pool; the
/// library shown so far stays until the next one is complete.</summary>
public sealed class MusicCatalog(MusicFolderStore folders, MusicScanner scanner)
{
    private sealed record State(MusicLibrary Library, MusicScan Scan);

    private readonly object _lock = new();
    private State _state = new(MusicLibrary.Empty, MusicScan.Empty);
    private CancellationTokenSource? _running;
    private int _found;
    private bool _scanned; // under _lock

    public MusicFolderStore Folders => folders;
    public MusicLibrary Library => Volatile.Read(ref _state).Library;

    /// <summary>Folders the last scan could not open.</summary>
    public IReadOnlyList<string> Unread => Volatile.Read(ref _state).Scan.Unread;

    public bool Scanning { get { lock (_lock) return _running is not null; } }

    /// <summary>Audio files found by the scan that runs.</summary>
    public int Found => Volatile.Read(ref _found);

    /// <summary>A scan started or ended. Raised on any thread.</summary>
    public event Action? Changed;

    /// <summary>Read the folders if that was not done yet and one of them may have this file: the player asks for its
    /// album before the library was ever opened. Null when there is nothing to wait for.</summary>
    public Task? ScanFor(string path)
    {
        lock (_lock)
            if (_scanned || _running is not null)
                return null;
        return folders.Folders.Any(folder => MusicScanner.IsUnder(path, folder)) ? ScanAsync() : null;
    }

    /// <summary>Read the folders again. A scan that still runs is given up. The task ends when this scan did and never
    /// fails.</summary>
    public Task ScanAsync()
    {
        IReadOnlyList<string> roots = folders.Folders;
        var cancel = new CancellationTokenSource();
        lock (_lock)
        {
            _running?.Cancel();
            _running = cancel;
        }
        Volatile.Write(ref _found, 0);
        Changed?.Invoke();
        return Task.Run(() =>
        {
            State? next = null;
            try
            {
                State before = Volatile.Read(ref _state);
                MusicScan scan = scanner.Scan(roots, before.Scan,
                    count => { if (!cancel.IsCancellationRequested) Volatile.Write(ref _found, count); }, cancel.Token);
                // The same songs are the same library, so a list on screen can stay as it is.
                next = new State(scan.Tracks.SequenceEqual(before.Scan.Tracks) ? before.Library : new MusicLibrary(scan.Tracks), scan);
            }
            catch (OperationCanceledException) { /* a newer scan runs, or the app closes */ }
            finally
            {
                bool current;
                lock (_lock)
                {
                    current = ReferenceEquals(_running, cancel);
                    if (current)
                    {
                        _running = null;
                        if (next is not null)
                        {
                            Volatile.Write(ref _state, next);
                            _scanned = true;
                        }
                    }
                }
                if (current)
                    Changed?.Invoke();
            }
        });
    }

    public MusicFolderEdit Add(string folder) => Rescan(folders.Add(folder));

    public MusicFolderEdit Remove(string folder) => Rescan(folders.Remove(folder));

    /// <summary>Give up a running scan. The library stays as it is.</summary>
    public void Stop()
    {
        lock (_lock)
        {
            _running?.Cancel();
            _running = null;
        }
    }

    private MusicFolderEdit Rescan(MusicFolderEdit edit)
    {
        if (edit == MusicFolderEdit.Done)
            _ = ScanAsync();
        return edit;
    }
}
