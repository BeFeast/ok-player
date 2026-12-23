using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core.Music;

/// <summary>One audio file and what is known about it. The scanner fills the names from the file's tags only;
/// <see cref="MusicLibrary"/> completes them from the file and folder names.</summary>
public sealed record MusicTrack(string Path, string Root)
{
    public MusicTags Tags { get; init; } = MusicTags.None;
    public long Size { get; init; }
    public DateTime ModifiedUtc { get; init; }

    /// <summary>False for a file that is only in the cloud: reading it would download it.</summary>
    public bool OnThisComputer { get; init; } = true;

    public string Folder => System.IO.Path.GetDirectoryName(Path) ?? Root;
}

/// <summary>What a scan found.</summary>
/// <param name="Tracks">In natural order of their paths.</param>
/// <param name="Unread">Folders that did not open. What an earlier scan had found there is still in
/// <paramref name="Tracks"/>.</param>
public sealed record MusicScan(IReadOnlyList<MusicTrack> Tracks, IReadOnlyList<string> Unread)
{
    public static readonly MusicScan Empty = new([], []);
}

/// <summary>Collects the audio files under the music folders. Blocks for as long as the disks need: call it off the
/// UI thread.</summary>
public sealed class MusicScanner
{
    /// <summary>Levels below a music folder that are read (the folder itself is 0).</summary>
    public const int DefaultMaxDepth = 12;

    // OneDrive and similar: reading the content would download the file.
    private const FileAttributes NotOnThisComputer = FileAttributes.Offline | (FileAttributes)0x00400000 | (FileAttributes)0x00040000;

    private static bool IsOnThisComputer(FileAttributes attributes) => (attributes & NotOnThisComputer) == 0;

    /// <summary>Whether a listed file can be read without downloading it.</summary>
    public static bool IsOnThisComputer(FileSystemInfo file) => IsOnThisComputer(file.Attributes);

    /// <summary>Whether a file can be read now without downloading it. False when it is gone.</summary>
    public static bool IsOnThisComputer(string path)
    {
        try { return IsOnThisComputer(File.GetAttributes(path)); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return false; }
    }

    internal int MaxDepth { get; init; } = DefaultMaxDepth;

    /// <summary>Lists one folder; may throw at any entry, as a disk does.</summary>
    internal Func<string, IEnumerable<FileSystemInfo>> List { get; init; } =
        folder => new DirectoryInfo(folder).EnumerateFileSystemInfos();

    internal Func<string, MusicTags> ReadTags { get; init; } = MusicTagReader.Read;

    /// <param name="earlier">The previous scan. Unchanged files are not opened again, and its tracks in folders that
    /// do not open now are kept.</param>
    /// <param name="found">Called with the number of files found so far.</param>
    /// <exception cref="OperationCanceledException">Cancelled; there is no partial result.</exception>
    public MusicScan Scan(IEnumerable<string> roots, MusicScan? earlier = null, Action<int>? found = null,
                          CancellationToken cancel = default)
    {
        var files = new Dictionary<string, MusicTrack>(MusicFolderStore.Paths);
        var unread = new List<string>();
        var seen = new Dictionary<string, int>(MusicFolderStore.Paths); // folder -> the smallest depth it was read at
        var folders = new Stack<(string Path, string Root, int Depth)>();
        foreach (string root in roots.Reverse())
            folders.Push((root, root, 0));

        while (folders.TryPop(out var folder))
        {
            cancel.ThrowIfCancellationRequested();
            // Music folders may lie inside each other. Read again only from closer up, which reaches deeper.
            if (seen.TryGetValue(folder.Path, out int depth) && depth <= folder.Depth)
                continue;
            seen[folder.Path] = folder.Depth;
            try
            {
                foreach (FileSystemInfo entry in List(folder.Path))
                {
                    cancel.ThrowIfCancellationRequested();
                    if (entry is FileInfo file)
                        AddFile(file, folder.Root);
                    else if (folder.Depth < MaxDepth && IsPlainFolder(entry))
                        folders.Push((entry.FullName, folder.Root, folder.Depth + 1));
                }
            }
            catch (DirectoryNotFoundException) when (folder.Depth > 0)
            {
                // Deleted since its parent was listed. A music folder itself may be on a drive that is away.
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.Security.SecurityException)
            {
                if (!unread.Contains(folder.Path, MusicFolderStore.Paths))
                    unread.Add(folder.Path);
            }
        }

        var before = new Dictionary<string, MusicTrack>(MusicFolderStore.Paths);
        foreach (MusicTrack track in earlier?.Tracks ?? [])
            before[track.Path] = track;

        var result = new ConcurrentBag<MusicTrack>();
        Parallel.ForEach(files.Values, new ParallelOptions { MaxDegreeOfParallelism = 4, CancellationToken = cancel },
            file => result.Add(before.TryGetValue(file.Path, out var known)
                               && known.Tags != MusicTags.None // or it was locked, or not on this computer yet
                               && known.Size == file.Size && known.ModifiedUtc == file.ModifiedUtc
                ? file with { Tags = known.Tags }
                : file with { Tags = Tags(file) }));

        IEnumerable<MusicTrack> kept = before.Values.Where(track =>
            !files.ContainsKey(track.Path)
            && (!seen.ContainsKey(track.Folder) || unread.Contains(track.Folder, MusicFolderStore.Paths))
            && unread.Any(folder => IsUnder(track.Path, folder)));
        return new MusicScan(
            result.Concat(kept).OrderBy(track => track.Path, NaturalComparer.Instance)
                .ThenBy(track => track.Path, StringComparer.Ordinal).ToList(),
            unread);

        void AddFile(FileInfo file, string root)
        {
            // "._name" is what macOS leaves beside a file on a foreign disk.
            if (!MediaFormats.IsAudio(file.Name) || file.Name.StartsWith('.') || files.ContainsKey(file.FullName))
                return;
            long size = 0;
            DateTime modified = default;
            bool local = true;
            try { (size, modified, local) = (file.Length, file.LastWriteTimeUtc, IsOnThisComputer(file)); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { /* gone or locked: its name is enough */ }
            files[file.FullName] = new MusicTrack(file.FullName, root)
            {
                Size = size, ModifiedUtc = modified, OnThisComputer = local, Tags = local ? MusicTags.None : MusicTags.NotRead,
            };
            found?.Invoke(files.Count);
        }
    }

    private MusicTags Tags(MusicTrack file) =>
        ReferenceEquals(file.Tags, MusicTags.NotRead) ? MusicTags.None : ReadTags(file.Path);

    /// <summary>Links and junctions are not followed: they may lead back up. Folders of OneDrive are reparse points
    /// too, but no links. Hidden system folders are the recycle bin and the like.</summary>
    private static bool IsPlainFolder(FileSystemInfo folder)
    {
        try
        {
            const FileAttributes Internal = FileAttributes.Hidden | FileAttributes.System;
            return (folder.Attributes & Internal) != Internal
                && ((folder.Attributes & FileAttributes.ReparsePoint) == 0 || folder.LinkTarget is null);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return false; }
    }

    internal static bool IsUnder(string path, string folder) =>
        path.Length > folder.Length
        && MusicFolderStore.Paths.Equals(path[..folder.Length], folder)
        && (Path.EndsInDirectorySeparator(folder) || path[folder.Length] == Path.DirectorySeparatorChar);
}
