using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;

namespace OkPlayer.Core;

/// <summary>Why a linked folder was left out.</summary>
public enum LinkProblem { Missing, Denied, NotConnected }

/// <summary>A dropped item or a link that did not open.</summary>
public sealed record SkippedLink(string Name, LinkProblem Problem);

/// <summary>A media file. <paramref name="Path"/> is where it really is, so it keeps one place in History however
/// it was reached. <paramref name="ShownPath"/> leads through the links that were followed.</summary>
public sealed record ScannedMedia(string Path, string ShownPath)
{
    /// <summary>Kept from an earlier scan because its folder did not answer this time.</summary>
    public bool Kept { get; init; }
}

/// <summary>What a scan found and which places it could not read.</summary>
public sealed record FolderScanResult(
    IReadOnlyList<ScannedMedia> Media, IReadOnlyList<SkippedLink> Skipped, IReadOnlyList<string> Unread)
{
    /// <summary>False when a folder failed or the scan reached one of its limits.</summary>
    public bool Complete => Unread.Count == 0;

    /// <summary>Add what an earlier scan had found in the places this one could not read. A place that was read,
    /// or is known to be gone, is taken as it is now.</summary>
    public FolderScanResult KeepUnread(FolderScanResult? earlier)
    {
        if (earlier is null || Complete)
            return this;
        var known = new HashSet<string>(Media.Select(item => item.Path), FolderScan.Paths);
        var kept = earlier.Media
            .Where(item => Unread.Any(place => FolderScan.IsUnder(item.ShownPath, place)) && known.Add(item.Path))
            .Select(item => item with { Kept = true });
        return this with { Media = FolderScan.Sorted(Media.Concat(kept)) };
    }
}

/// <summary>Collects the media files under dropped files and folders so they can become a playlist, following
/// linked folders: symbolic links, NTFS junctions and <c>.lnk</c> shortcuts. A folder is read once however many
/// links lead to it, so links that form a loop end. A link that is dead, refused or silent is reported and never
/// stops the rest. Blocks for as long as the disks need: call it off the UI thread.</summary>
public sealed class FolderScan
{
    /// <summary>Default recursion depth (a dropped folder is depth 0), counted through links.</summary>
    public const int DefaultMaxDepth = 12;

    internal static readonly StringComparer Paths =
        OperatingSystem.IsWindows() ? StringComparer.OrdinalIgnoreCase : StringComparer.Ordinal;

    private const int FollowThreads = 8;
    private const int MaxSilentFolders = 3;

    internal int MaxDepth { get; init; } = DefaultMaxDepth;
    /// <summary>How long a dropped item may stay silent. A sleeping disk needs several seconds to start.</summary>
    internal TimeSpan RootPatience { get; init; } = TimeSpan.FromSeconds(30);
    /// <summary>How long a link met on the way may stay silent.</summary>
    internal TimeSpan LinkPatience { get; init; } = TimeSpan.FromSeconds(3);
    /// <summary>Time for everything behind links together: one of them may lead to a whole disk.</summary>
    internal TimeSpan LinkedBudget { get; init; } = TimeSpan.FromSeconds(30);
    internal int MaxLinks { get; init; } = 1000;
    internal IFolderFiles Files { get; init; } = RealFolderFiles.Instance;
    internal Patience Patience { get; init; } = Patience.Shared;

    /// <summary>Scan the dropped files and folders. Media come in natural order of their shown path.</summary>
    /// <exception cref="OperationCanceledException">The scan was cancelled. There is no partial result, so
    /// nothing can replace a list that is already shown.</exception>
    public FolderScanResult Run(IEnumerable<string> roots, CancellationToken cancel = default) =>
        new Walk(this, cancel).Run(roots);

    internal static bool IsUnder(string path, string folder) =>
        Paths.Equals(path, folder) ||
        path.Length > folder.Length &&
        path.StartsWith(folder, OperatingSystem.IsWindows() ? StringComparison.OrdinalIgnoreCase : StringComparison.Ordinal) &&
        (Path.EndsInDirectorySeparator(folder) || path[folder.Length] == Path.DirectorySeparatorChar);

    /// <summary>The path of a shortcut without <c>.lnk</c>, which Explorer does not show either.</summary>
    internal static string Shown(string path) => ShellLink.IsShortcut(path) ? path[..^4] : path;

    internal static IReadOnlyList<ScannedMedia> Sorted(IEnumerable<ScannedMedia> media) =>
        media.OrderBy(item => item.ShownPath, NaturalComparer.Instance).ToList();

    /// <summary>The state of one run.</summary>
    private sealed class Walk(FolderScan scan, CancellationToken cancel)
    {
        /// <param name="Shown">The path through the links.</param>
        /// <param name="Link">The name to report when this folder itself does not open; null for a plain subfolder.</param>
        private sealed record Folder(string Path, string Shown, string Identity, int Depth, string? Link, TimeSpan Patience);

        private sealed record Link(string Path, string Shown, int Depth);

        private readonly List<ScannedMedia> _media = [];
        private readonly List<SkippedLink> _skipped = [];
        private readonly List<string> _unread = [];
        private readonly HashSet<string> _seenFolders = new(Paths), _seenFiles = new(Paths);
        private readonly Queue<Folder> _folders = new();
        private List<Link> _links = [];
        private int _silentFolders, _linksFollowed;

        public FolderScanResult Run(IEnumerable<string> roots)
        {
            Follow(roots.Select(root => new Link(root, Shown(root), 0)).ToList(), scan.RootPatience, isRoot: true);
            ListFolders(deadline: null);
            // The real folders come first and the links behind them, level by level. So a link into the dropped
            // folder finds everything already listed, and the order of the names does not matter.
            long deadline = Environment.TickCount64 + (long)scan.LinkedBudget.TotalMilliseconds;
            while (_links.Count > 0)
            {
                List<Link> links = _links;
                _links = [];
                int room = Math.Max(0, scan.MaxLinks - _linksFollowed);
                _unread.AddRange(links.Skip(room).Select(link => link.Shown));
                links = links.Take(room).ToList();
                _linksFollowed += links.Count;
                Follow(links, scan.LinkPatience, isRoot: false);
                ListFolders(deadline);
            }
            return new FolderScanResult(Sorted(_media), _skipped, _unread);
        }

        private void ListFolders(long? deadline)
        {
            while (_folders.TryDequeue(out Folder? folder))
            {
                if (_silentFolders >= MaxSilentFolders || Environment.TickCount64 > deadline)
                {
                    _unread.Add(folder.Shown);
                    continue;
                }
                if (_seenFolders.Add(folder.Identity))
                    List(folder);
            }
        }

        private void List(Folder folder)
        {
            string place = Place(folder.Path);
            Exception? fault = null;
            bool answered = !scan.Patience.IsSilent(place) && scan.Patience.Run<FolderEntry>(place, emit =>
            {
                try
                {
                    foreach (FolderEntry entry in scan.Files.List(folder.Path))
                        if (!emit(entry))
                            return;
                }
                // Whatever was listed before the fault stays.
                catch (Exception e) { fault = e; }
            }, entry => Take(folder, entry), folder.Patience, cancel);

            if (!answered)
            {
                _silentFolders++;
                NotRead(folder.Shown, folder.Link, LinkProblem.NotConnected);
            }
            else if (fault is not null)
                NotRead(folder.Shown, folder.Link, Reason(fault));
        }

        private void Take(Folder folder, FolderEntry entry)
        {
            string name = Path.GetFileName(entry.Path);
            string shown = Path.Combine(folder.Shown, name), identity = Path.Combine(folder.Identity, name);
            if (entry.Kind == EntryKind.File)
                AddFile(entry.Path, shown, identity);
            else if (entry.Kind == EntryKind.Link)
                _links.Add(new Link(entry.Path, Shown(shown), folder.Depth + 1));
            else if (folder.Depth < scan.MaxDepth)
                _folders.Enqueue(new Folder(entry.Path, shown, identity, folder.Depth + 1, null, folder.Patience));
        }

        /// <summary>Follow links side by side. Links to one server wait for the first of them, so a server that is
        /// away takes one thread and does not use up the time of the others.</summary>
        private void Follow(List<Link> links, TimeSpan patience, bool isRoot)
        {
            var servers = new Dictionary<Link, string?>();
            if (isRoot)
                foreach (Link link in links)
                    servers[link] = NetworkPath.IsNetwork(link.Path) ? Path.GetPathRoot(link.Path) : null;
            else
                // Reading a link is quick, but its own folder may be on a server too.
                scan.Patience.RunAll<(Link, string?)>(
                    links.Select(link => (link.Path, new Action<Func<(Link, string?), bool>>(
                        emit => emit((link, scan.Files.Server(link.Path)))))).ToList(),
                    FollowThreads, found => servers[found.Item1] = found.Item2, patience, cancel);

            var asked = new HashSet<string>(Paths);
            var first = new List<Link>();
            var later = new List<Link>();
            foreach (Link link in links)
                if (!servers.TryGetValue(link, out string? server))
                    NoAnswer(link);
                else if (server is null || asked.Add(server))
                    first.Add(link);
                else
                    later.Add(link);
            // Local links go first: they never wait for a thread that a server holds.
            first = first.OrderBy(link => servers[link] is not null).ToList();

            foreach (List<Link> round in new[] { first, later })
            {
                var ask = round.Where(link => !scan.Patience.IsSilent(servers[link] ?? link.Path)).ToList();
                var answers = new Dictionary<Link, (LinkTarget Target, Exception? Fault)>();
                scan.Patience.RunAll<(Link, LinkTarget, Exception?)>(
                    ask.Select(link => (servers[link] ?? link.Path, new Action<Func<(Link, LinkTarget, Exception?), bool>>(
                        emit =>
                        {
                            try { emit((link, scan.Files.Follow(link.Path), null)); }
                            catch (Exception e) { emit((link, default, e)); }
                        }))).ToList(),
                    FollowThreads, answer => answers[answer.Item1] = (answer.Item2, answer.Item3), patience, cancel);
                foreach (Link link in round)
                    if (!answers.TryGetValue(link, out var answer))
                        NoAnswer(link);
                    else if (answer.Fault is not null)
                        NotRead(link.Shown, Name(link), Reason(answer.Fault));
                    else
                        Open(link, answer.Target, patience);
            }
        }

        private void Open(Link link, LinkTarget target, TimeSpan patience)
        {
            if (target.Kind == TargetKind.Folder)
            {
                if (link.Depth <= scan.MaxDepth)
                    _folders.Enqueue(new Folder(target.Path, link.Shown, target.Identity, link.Depth, Name(link), patience));
            }
            else if (target.Kind == TargetKind.File)
                // A link may carry the only media name, as in a store that names files by their content.
                AddFile(MediaFormats.IsMedia(target.Path) ? target.Path : link.Path, link.Shown, target.Identity);
        }

        /// <summary>A linked video on a silent server stays in the list; playing it asks again.</summary>
        private void NoAnswer(Link link)
        {
            if (MediaFormats.IsMedia(link.Path))
                AddFile(link.Path, link.Shown, link.Path);
            else
                NotRead(link.Shown, Name(link), LinkProblem.NotConnected);
        }

        private void AddFile(string path, string shown, string identity)
        {
            if (MediaFormats.IsMedia(path) && _seenFiles.Add(identity))
                _media.Add(new ScannedMedia(path, shown));
        }

        private void NotRead(string shown, string? link, LinkProblem problem)
        {
            if (link is not null)
                _skipped.Add(new SkippedLink(link, problem));
            if (problem != LinkProblem.Missing)
                _unread.Add(shown);
        }

        /// <summary>A silent server is silent for all its folders; a silent local folder only for itself.</summary>
        private static string Place(string path) =>
            NetworkPath.IsNetwork(path) ? Path.GetPathRoot(path) ?? path : path;

        private static string Name(Link link) =>
            Path.GetFileName(Path.TrimEndingDirectorySeparator(link.Shown)) is { Length: > 0 } name ? name : link.Shown;

        private static LinkProblem Reason(Exception fault) => fault switch
        {
            UnauthorizedAccessException => LinkProblem.Denied,
            DriveNotFoundException => LinkProblem.NotConnected, // carries the code of a missing folder
            FileNotFoundException or DirectoryNotFoundException => LinkProblem.Missing,
            IOException { HResult: unchecked((int)0x80070002) or unchecked((int)0x80070003) // not found
                or unchecked((int)0x80070781) } => LinkProblem.Missing,                      // links in a circle
            _ => LinkProblem.NotConnected,
        };
    }
}
