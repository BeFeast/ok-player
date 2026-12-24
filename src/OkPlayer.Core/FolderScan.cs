using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Threading;

namespace OkPlayer.Core;

/// <summary>Why a linked folder was left out.</summary>
public enum LinkProblem { Missing, Denied, NotConnected, OtherServer }

/// <summary>A dropped item or a link that did not open.</summary>
public sealed record SkippedLink(string Name, LinkProblem Problem);

/// <summary>A place that did not open, by the path that leads to it through the links.</summary>
public sealed record UnreadPlace(string ShownPath, LinkProblem Problem);

/// <summary>A media file. <paramref name="Path"/> is where it really is, so it keeps one place in History however
/// it was reached. <paramref name="ShownPath"/> leads through the links that were followed.</summary>
public sealed record ScannedMedia(string Path, string ShownPath)
{
    /// <summary>Listed although its place did not answer this time: a link to it, or an earlier scan, names it.</summary>
    public bool Kept { get; init; }
}

/// <summary>What a scan found and which places it could not read.</summary>
public sealed record FolderScanResult(
    IReadOnlyList<ScannedMedia> Media, IReadOnlyList<SkippedLink> Skipped, IReadOnlyList<string> Unread)
{
    /// <summary>Every place that did not open and why. A limit of the scan is only in <c>Unread</c>.</summary>
    public IReadOnlyList<UnreadPlace> Places { get; init; } = [];

    /// <summary>False when a folder failed or the scan reached one of its limits.</summary>
    public bool Complete => Unread.Count == 0;

    /// <summary>Where playback starts: the first file that is there now.</summary>
    public ScannedMedia? First => Media.FirstOrDefault(item => !item.Kept);

    /// <summary>Add what an earlier scan had found in the places this one could not read. A place that was read,
    /// or is known to be gone, is taken as it is now.</summary>
    public FolderScanResult KeepUnread(FolderScanResult? earlier)
    {
        if (earlier is null || Complete)
            return this;
        // A silent link to a video is known by its own path now and by the real one from before: keep the real one.
        var before = new HashSet<string>(earlier.Media.Select(item => item.ShownPath), FolderScan.Paths);
        var media = Media.Where(item => !item.Kept || !before.Contains(item.ShownPath)).ToList();
        var known = new HashSet<string>(media.Select(item => item.Path), FolderScan.Paths);
        var kept = earlier.Media
            .Where(item => Unread.Any(place => FolderScan.IsUnder(item.ShownPath, place)) && known.Add(item.Path))
            .Select(item => item with { Kept = true });
        return this with { Media = FolderScan.Sorted(media.Concat(kept)) };
    }
}

/// <summary>What a scan tells while it runs, on the thread that runs it.</summary>
/// <param name="Answered">A chosen folder has answered. May be told more than once.</param>
/// <param name="Found">A media file.</param>
internal sealed record ScanProgress(Action Answered, Action<ScannedMedia> Found);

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

    private const int MaxLocations = 32; // asked at the same time
    private const int DiskThreads = 3;   // for one disk, so a single stuck link does not hold the others there
    private const int MaxWaits = 3;      // for one disk or server, before the scan goes on without it

    internal int MaxDepth { get; init; } = DefaultMaxDepth;
    /// <summary>How long a dropped item or a disk may stay silent. A sleeping disk needs several seconds to start.</summary>
    internal TimeSpan RootPatience { get; init; } = TimeSpan.FromSeconds(30);
    /// <summary>How long a server behind a link may stay silent. One that is away never answers.</summary>
    internal TimeSpan LinkPatience { get; init; } = TimeSpan.FromSeconds(3);
    /// <summary>Time for listing everything behind links together: one of them may lead to a whole disk. Waiting for
    /// a silent place does not count, or it would cost the others their time.</summary>
    internal TimeSpan LinkedBudget { get; init; } = TimeSpan.FromSeconds(30);
    internal int MaxLinks { get; init; } = 1000;
    /// <summary>Names inside the folder that are passed over, with all that is in them.</summary>
    internal Func<string, bool> Leave { get; init; } = _ => false;
    internal IFolderFiles Files { get; init; } = RealFolderFiles.Instance;
    internal Patience Patience { get; init; } = Patience.Shared;

    /// <summary>Scan the dropped files and folders. Media come in natural order of their shown path.</summary>
    /// <exception cref="OperationCanceledException">The scan was cancelled. There is no partial result, so
    /// nothing can replace a list that is already shown.</exception>
    public FolderScanResult Run(IEnumerable<string> roots, CancellationToken cancel = default) =>
        Run(roots, [], null, cancel);

    /// <param name="alsoChosen">Other places the user chose: a link may lead to their servers too.</param>
    internal FolderScanResult Run(IEnumerable<string> roots, IEnumerable<string> alsoChosen, ScanProgress? progress,
        CancellationToken cancel) =>
        new Walk(this, progress, cancel).Run(roots, alsoChosen);

    /// <summary>Look for one file again, just before it is opened. Blocks no longer than a disk may stay silent.</summary>
    /// <param name="mayAsk">Whether a shortcut may lead to this server.</param>
    /// <returns>Where the file really is, or why it cannot be opened.</returns>
    internal (string? Path, LinkProblem Problem) Find(string path, Func<string, bool> mayAsk, CancellationToken cancel)
    {
        string place = Walk.Place(path, Files.Where(path));
        LinkTarget? target = null;
        LinkProblem? problem = null;
        bool answered = !Patience.IsSilent(place) && Patience.Run<(LinkTarget? Target, LinkProblem? Problem)>(place, emit =>
        {
            try { emit((Files.Follow(path, mayAsk), null)); }
            catch (Exception e) { emit((null, Walk.Reason(e))); }
        }, answer => (target, problem) = answer, RootPatience, cancel);
        if (!answered)
            return (null, LinkProblem.NotConnected);
        if (target is not { Kind: TargetKind.File } file)
            return (null, problem ?? LinkProblem.Missing);
        return (Walk.Playable(file.Path, path), default);
    }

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
    private sealed class Walk(FolderScan scan, ScanProgress? progress, CancellationToken cancel)
    {
        /// <param name="Shown">The path through the links.</param>
        /// <param name="Link">The name to report when this folder itself does not open; null for a plain subfolder.</param>
        private sealed record Folder(string Path, string Shown, string Identity, int Depth, string? Link, TimeSpan Patience);

        private sealed record Link(string Path, string Shown, int Depth);

        private readonly List<ScannedMedia> _media = [];
        private readonly List<SkippedLink> _skipped = [];
        private readonly List<string> _unread = [];
        private readonly List<UnreadPlace> _places = [];
        private readonly HashSet<string> _seenFolders = new(Paths), _seenFiles = new(Paths);
        private readonly Queue<Folder> _folders = new();
        private List<Link> _links = [];
        private readonly Dictionary<Location, int> _waits = [];
        private readonly List<string> _droppedServers = [];
        private HashSet<string>? _knownServers; // set before the threads that read it start
        private TimeSpan _listingLinked;
        private int _linksFollowed;

        public FolderScanResult Run(IEnumerable<string> roots, IEnumerable<string> alsoChosen)
        {
            foreach (string path in alsoChosen)
                Know(path);
            Follow(roots.Select(root => new Link(root, Shown(root), 0)).ToList(), isRoot: true);
            ListFolders(linked: false);
            // The real folders come first and the links behind them, level by level. So a link into the dropped
            // folder finds everything already listed, and the order of the names does not matter.
            while (_links.Count > 0)
            {
                _knownServers ??= new(_droppedServers.Concat(scan.Files.ConnectedServers()), StringComparer.OrdinalIgnoreCase);
                List<Link> links = _links;
                _links = [];
                int room = Math.Max(0, scan.MaxLinks - _linksFollowed);
                _unread.AddRange(links.Skip(room).Select(link => link.Shown));
                links = links.Take(room).ToList();
                _linksFollowed += links.Count;
                Follow(links, isRoot: false);
                ListFolders(linked: true);
            }
            return new FolderScanResult(Sorted(_media), _skipped, _unread) { Places = _places };
        }

        private void ListFolders(bool linked)
        {
            while (_folders.TryDequeue(out Folder? folder))
            {
                Location at = scan.Files.Where(folder.Path);
                if (GivenUp(at))
                    NotRead(folder.Shown, folder.Link, LinkProblem.NotConnected);
                else if (linked && _listingLinked > scan.LinkedBudget)
                    _unread.Add(folder.Shown);
                else if (_seenFolders.Add(folder.Identity))
                {
                    long start = Stopwatch.GetTimestamp();
                    if (List(folder, at) && linked)
                        _listingLinked += Stopwatch.GetElapsedTime(start);
                }
            }
        }

        /// <summary>False when the folder did not answer.</summary>
        private bool List(Folder folder, Location at)
        {
            string place = Place(folder.Path, at);
            Exception? fault = null;
            bool known = scan.Patience.IsSilent(place); // then there is no wait, and it does not count as one
            bool answered = !known && scan.Patience.Run<FolderEntry>(place, emit =>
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
                if (!known)
                    Waited(at);
                NotRead(folder.Shown, folder.Link, LinkProblem.NotConnected);
            }
            else if (fault is not null)
                NotRead(folder.Shown, folder.Link, Reason(fault));
            else
                progress?.Answered();
            return answered;
        }

        private void Take(Folder folder, FolderEntry entry)
        {
            string name = Path.GetFileName(entry.Path);
            progress?.Answered();
            if (scan.Leave(name))
                return;
            string shown = Path.Combine(folder.Shown, name), identity = Path.Combine(folder.Identity, name);
            if (entry.Kind == EntryKind.File)
                AddFile(entry.Path, shown, identity);
            else if (entry.Kind == EntryKind.Link)
                _links.Add(new Link(entry.Path, Shown(shown), folder.Depth + 1));
            else if (folder.Depth < scan.MaxDepth)
                _folders.Enqueue(new Folder(entry.Path, shown, identity, folder.Depth + 1, null, folder.Patience));
        }

        /// <summary>Follow links, each disk and server by itself, so one that is asleep or away does not use up the
        /// time of the others.</summary>
        private void Follow(List<Link> links, bool isRoot)
        {
            Dictionary<Link, Location> places =
                Ask(links, link => scan.Files.Where(link.Path), link => scan.Files.Target(link.Path), isRoot);
            Dictionary<Link, (LinkTarget Target, Exception? Fault)> answers =
                Ask(links.Where(places.ContainsKey), link => places[link], link =>
                {
                    // What the user dropped may lead anywhere.
                    try { return (scan.Files.Follow(link.Path, server => isRoot || MayAsk(server)), (Exception?)null); }
                    catch (Exception e) { return (default, e); }
                }, isRoot);
            foreach (Link link in links)
                if (!answers.TryGetValue(link, out var answer))
                    NoAnswer(link);
                else if (answer.Fault is not null)
                    NotRead(link.Shown, Name(link), Reason(answer.Fault));
                else
                    Open(link, answer.Target, isRoot);
        }

        /// <summary>Put one question about each link. Those without an answer are missing from the result.</summary>
        private Dictionary<Link, T> Ask<T>(IEnumerable<Link> links, Func<Link, Location> where, Func<Link, T> question, bool isRoot)
        {
            var answers = new ConcurrentDictionary<Link, T>();
            var silent = new ConcurrentBag<Location>();
            var groups = new ConcurrentQueue<IGrouping<Location, Link>>(
                links.Distinct().GroupBy(where).Where(group => !GivenUp(group.Key)));

            void Work()
            {
                while (groups.TryDequeue(out var group))
                {
                    Location at = group.Key;
                    var jobs = group.Select(link => (Place: Place(link.Path, at), Link: link))
                        .Where(job => !scan.Patience.IsSilent(job.Place))
                        .Select(job => (job.Place, new Action<Func<(Link, T), bool>>(emit => emit((job.Link, question(job.Link))))))
                        .ToList();
                    try
                    {
                        // One thread for a server: the links wait for the first of them.
                        if (!scan.Patience.RunAll<(Link Link, T Answer)>(jobs, at.IsServer ? 1 : DiskThreads,
                                found => answers[found.Link] = found.Answer, PatienceFor(at, isRoot), cancel))
                            silent.Add(at);
                    }
                    catch (OperationCanceledException) { return; }
                }
            }

            var threads = Enumerable.Range(0, Math.Min(MaxLocations, groups.Count))
                .Select(_ => new Thread(Work) { IsBackground = true, Name = "Folder links" }).ToList();
            threads.ForEach(thread => thread.Start());
            threads.ForEach(thread => thread.Join()); // each ends when its patience does, or at once on cancel
            cancel.ThrowIfCancellationRequested();
            foreach (Location at in silent)
                Waited(at);
            return new Dictionary<Link, T>(answers);
        }

        /// <summary>A shortcut inside a dropped folder leads only to servers the user already deals with: that of
        /// the dropped item, or of a connected network drive.</summary>
        private bool MayAsk(string server) => server.Length > 0 && _knownServers!.Contains(server);

        private void Know(string path)
        {
            if (NetworkPath.Server(scan.Files.Where(path).Root) is { } server)
                _droppedServers.Add(server);
        }

        private TimeSpan PatienceFor(Location at, bool isRoot) =>
            isRoot || !at.IsServer ? scan.RootPatience : scan.LinkPatience;

        private bool GivenUp(Location at) => _waits.GetValueOrDefault(at) >= MaxWaits;
        private void Waited(Location at) => _waits[at] = _waits.GetValueOrDefault(at) + 1;

        private void Open(Link link, LinkTarget target, bool isRoot)
        {
            if (isRoot)
            {
                Know(link.Path);
                Know(target.Path);
            }
            if (target.Kind == TargetKind.Folder)
            {
                if (link.Depth <= scan.MaxDepth)
                    _folders.Enqueue(new Folder(target.Path, link.Shown, target.Identity, link.Depth, Name(link),
                        PatienceFor(scan.Files.Where(target.Path), isRoot)));
            }
            else if (target.Kind == TargetKind.File)
                AddFile(Playable(target.Path, link.Path), link.Shown, target.Identity);
        }

        /// <summary>A link may carry the only media name, as in a store that names files by their content.</summary>
        internal static string Playable(string target, string link) => MediaFormats.IsMedia(target) ? target : link;

        /// <summary>A linked video on a silent server stays in the list; playing it asks again.</summary>
        private void NoAnswer(Link link)
        {
            AddFile(link.Path, link.Shown, link.Path, kept: true);
            NotRead(link.Shown, Name(link), LinkProblem.NotConnected);
        }

        private void AddFile(string path, string shown, string identity, bool kept = false)
        {
            if (!MediaFormats.IsMedia(path) || !_seenFiles.Add(identity))
                return;
            var media = new ScannedMedia(path, shown) { Kept = kept };
            _media.Add(media);
            progress?.Found(media);
        }

        private void NotRead(string shown, string? link, LinkProblem problem)
        {
            if (link is not null)
                _skipped.Add(new SkippedLink(link, problem));
            if (problem != LinkProblem.Missing)
                _unread.Add(shown);
            if (link is not null || problem != LinkProblem.Missing) // a plain folder deleted meanwhile is just gone
                _places.Add(new UnreadPlace(shown, problem));
        }

        /// <summary>A silent server is silent for all its folders; a silent local folder only for itself.</summary>
        internal static string Place(string path, Location at) => at.IsServer ? at.Root : path;

        private static string Name(Link link) =>
            Path.GetFileName(Path.TrimEndingDirectorySeparator(link.Shown)) is { Length: > 0 } name ? name : link.Shown;

        internal static LinkProblem Reason(Exception fault) => fault switch
        {
            ServerNotAskedException => LinkProblem.OtherServer,
            UnauthorizedAccessException => LinkProblem.Denied,
            DriveNotFoundException => LinkProblem.NotConnected, // carries the code of a missing folder
            FileNotFoundException or DirectoryNotFoundException => LinkProblem.Missing,
            IOException { HResult: unchecked((int)0x80070002) or unchecked((int)0x80070003) // not found
                or unchecked((int)0x80070781) } => LinkProblem.Missing,                      // links in a circle
            _ => LinkProblem.NotConnected,
        };
    }
}
