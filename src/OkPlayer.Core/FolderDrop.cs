using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core;

/// <summary>Turns dropped files and folders into a playlist: decides what needs a scan, runs one scan at a time
/// off the calling thread and remembers the last result.</summary>
public sealed class FolderDrop
{
    private readonly FolderScan _scan;
    private CancellationTokenSource? _running;
    private FolderScanResult? _last, _scanned;
    private IReadOnlyList<string> _dropped = [];
    private Dictionary<string, string> _names = new(FolderScan.Paths);

    public FolderDrop() : this(new FolderScan()) { }
    internal FolderDrop(FolderScan scan) => _scan = scan;

    /// <summary>True when the drop holds folders, shortcuts or several media files. A single file opens by itself,
    /// with its folder as the playlist. Looks at names only.</summary>
    public static bool NeedsScan(IReadOnlyList<(string Path, bool IsFolder)> items) =>
        items.Any(item => item.IsFolder || ShellLink.IsShortcut(item.Path)) ||
        items.Count(item => MediaFormats.IsMedia(item.Path)) > 1;

    /// <summary>The last scan is the list the user sees now. Until this is said, the search and the videos of a
    /// silent server belong to the list before it.</summary>
    public void Use()
    {
        if (_scanned is null)
            return;
        _last = _scanned;
        _names = Names(_last.Media, _dropped);
    }

    /// <summary>Scan off the calling thread. Null when it was cancelled or a newer scan replaced it:
    /// the caller then leaves everything as it is. Call from one thread.</summary>
    public async Task<FolderScanResult?> ScanAsync(IReadOnlyList<string> paths, CancellationToken cancel = default)
    {
        _running?.Cancel();
        var running = _running = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        try
        {
            FolderScanResult result = await Task.Run(() => _scan.Run(paths, running.Token), running.Token);
            running.Token.ThrowIfCancellationRequested(); // it may have ended just before it was replaced
            _dropped = paths;
            return _scanned = result.KeepUnread(_last);
        }
        catch (OperationCanceledException)
        {
            return null;
        }
    }

    /// <summary>One line for the user about the links that were left out, or null when there are none.</summary>
    public static string? Describe(FolderScanResult result)
    {
        if (result.Skipped is [var one])
            return one.Problem switch
            {
                LinkProblem.Missing => $"The original of “{one.Name}” is no longer there",
                LinkProblem.Denied => $"No access to “{one.Name}”",
                LinkProblem.OtherServer => $"“{one.Name}” leads to another server. Drop it by itself to open it",
                _ => $"“{one.Name}” is not connected",
            };
        if (result.Skipped.Count > 1)
            return $"{result.Skipped.Count} linked folders did not open: " +
                string.Join(", ", result.Skipped.Take(3).Select(link => link.Name)) +
                (result.Skipped.Count > 3 ? "…" : "");
        return result.Complete ? null : "Some folders could not be read";
    }

    /// <summary>Whether a playlist entry matches the search: every word must occur in its title or in the folders
    /// it was reached through (from the dropped item down), so the name of a linked folder finds what is inside.</summary>
    /// <param name="title">The title of an entry whose address does not name it.</param>
    public bool Matches(string query, string path, string? title = null)
    {
        string text = (title ?? Path.GetFileName(path)) + "\n" + _names.GetValueOrDefault(path);
        return query.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries)
            .All(word => text.Contains(word, StringComparison.CurrentCultureIgnoreCase));
    }

    /// <summary>Shown paths from the dropped item down. What lies above it says nothing about the video.</summary>
    private static Dictionary<string, string> Names(IReadOnlyList<ScannedMedia> media, IReadOnlyList<string> dropped)
    {
        var roots = dropped.Select(FolderScan.Shown).ToList();
        var names = new Dictionary<string, string>(FolderScan.Paths);
        foreach (ScannedMedia item in media)
        {
            string? above = roots.Where(root => FolderScan.IsUnder(item.ShownPath, root))
                .Select(root => Path.GetDirectoryName(Path.TrimEndingDirectorySeparator(root))).FirstOrDefault();
            names[item.Path] = above is null ? item.ShownPath : item.ShownPath[above.Length..];
        }
        return names;
    }
}
