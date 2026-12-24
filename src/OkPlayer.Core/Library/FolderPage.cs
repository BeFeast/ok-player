using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;

namespace OkPlayer.Core.Library;

/// <summary>Where the viewer is: at a level of a chosen folder, or at what a search has found in all of them.</summary>
/// <param name="Folder">The chosen folder, as the list has it.</param>
/// <param name="Level">The path of the subfolder that is open, or null for the folder itself.</param>
public sealed record LibraryPlace(string? Folder, string? Level = null, string Query = "")
{
    public bool IsSearch => !string.IsNullOrWhiteSpace(Query);

    /// <summary>One level up. Null when there is none.</summary>
    /// <param name="shown">Where the folder begins, see <see cref="LibraryFolder.Shown"/>.</param>
    public LibraryPlace? Up(string shown)
    {
        if (Level is null || IsSearch)
            return null;
        string? above = Path.GetDirectoryName(Level);
        return this with
        {
            Level = above is null || !FolderScan.IsUnder(above, shown) || FolderScan.Paths.Equals(above, shown) ? null : above,
        };
    }
}

public enum LibraryRowKind
{
    Folder,
    Video,
    /// <summary>A folder or a link that did not open.</summary>
    Closed,
}

/// <param name="ShownPath">Through the links, as it is listed.</param>
/// <param name="Path">Where it really is.</param>
/// <param name="Available">False for what is only remembered: its disk or server is away.</param>
public sealed record LibraryRow(LibraryRowKind Kind, string ShownPath, string Path, string Name, string Detail, bool Available)
{
    public string Key => $"{Kind}|{ShownPath}|{Path}";
}

/// <summary>What was read of one chosen folder.</summary>
internal sealed record FolderContents(
    string Shown, string Name, IReadOnlyList<ScannedMedia> Media, IReadOnlyList<UnreadPlace> Places);

/// <summary>What is listed at a place: folders first, then videos, in natural order.</summary>
/// <param name="Videos">How many videos are here or further in.</param>
public sealed record FolderPage(LibraryPlace Place, IReadOnlyList<LibraryRow> Rows, int Videos)
{
    internal static FolderPage Of(LibraryPlace place, IReadOnlyList<FolderContents> folders) =>
        place.IsSearch ? Search(place, folders)
        : folders is [var folder, ..] ? List(place, folder)
        : new FolderPage(place, [], 0);

    private sealed class Subfolder
    {
        public int Videos;
        public bool Available, Unread;
    }

    private static FolderPage List(LibraryPlace place, FolderContents folder)
    {
        string level = place.Level ?? folder.Shown;
        var inside = new Dictionary<string, Subfolder>(FolderScan.Paths);
        var videos = new List<LibraryRow>();
        int count = 0;

        // The first name below this level, and whether it is the end of the path.
        bool Below(string shown, out string name, out bool last)
        {
            (name, last) = ("", true);
            if (!FolderScan.IsUnder(shown, level) || FolderScan.Paths.Equals(shown, level))
                return false;
            string rest = shown[level.Length..].TrimStart(Path.DirectorySeparatorChar);
            int end = rest.IndexOf(Path.DirectorySeparatorChar);
            (name, last) = (end < 0 ? rest : rest[..end], end < 0);
            return true;
        }
        Subfolder Inside(string name) => inside.TryGetValue(name, out var known) ? known : inside[name] = new Subfolder();

        foreach (ScannedMedia media in folder.Media)
        {
            if (!Below(media.ShownPath, out string name, out bool last))
                continue;
            count++;
            if (last)
            {
                videos.Add(Video(media, name, ""));
                continue;
            }
            Subfolder subfolder = Inside(name);
            subfolder.Videos++;
            subfolder.Available |= !media.Kept;
        }

        var closed = new List<LibraryRow>();
        var listed = videos.Select(video => video.Name).ToHashSet(FolderScan.Paths);
        foreach (UnreadPlace unread in folder.Places)
        {
            if (!Below(unread.ShownPath, out string name, out bool last))
                continue;
            if (last && !inside.ContainsKey(name))
            {
                // A video on a silent server is in the list already.
                if (listed.Add(name))
                    closed.Add(new LibraryRow(LibraryRowKind.Closed, unread.ShownPath, unread.ShownPath, name,
                        LibraryText.Problem(unread.Problem), Available: false));
                continue;
            }
            Inside(name).Unread = true;
        }

        var rows = inside.Select(pair =>
        {
            string shown = Path.Combine(level, pair.Key);
            bool available = pair.Value.Available || pair.Value.Videos == 0;
            return new LibraryRow(LibraryRowKind.Folder, shown, shown, pair.Key,
                LibraryText.Subfolder(pair.Value.Videos, available, pair.Value.Unread), available);
        }).Concat(closed).OrderBy(row => row.Name, NaturalComparer.Instance)
          .Concat(videos.OrderBy(row => row.Name, NaturalComparer.Instance));
        return new FolderPage(place, [.. rows], count);
    }

    /// <summary>Every word must occur in the name of the video or of a folder on the way to it. The name of the chosen
    /// folder itself would find everything.</summary>
    private static FolderPage Search(LibraryPlace place, IReadOnlyList<FolderContents> folders)
    {
        string[] words = place.Query.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries);
        var seen = new HashSet<string>(FolderScan.Paths); // links in two folders may lead to one video
        var rows = new List<LibraryRow>();
        foreach (FolderContents folder in folders)
            foreach (ScannedMedia media in folder.Media)
            {
                string inside = FolderScan.IsUnder(media.ShownPath, folder.Shown) ? media.ShownPath[folder.Shown.Length..] : media.ShownPath;
                if (!words.All(word => inside.Contains(word, StringComparison.CurrentCultureIgnoreCase)) || !seen.Add(media.Path))
                    continue;
                string[] way = inside.Split(Path.DirectorySeparatorChar, StringSplitOptions.RemoveEmptyEntries);
                rows.Add(way.Length == 0
                    ? Video(media, Path.GetFileName(media.ShownPath), folder.Name)
                    : Video(media, way[^1], string.Join(" \u203A ", way[..^1].Prepend(folder.Name))));
            }
        return new FolderPage(place, [.. rows.OrderBy(row => row.Name, NaturalComparer.Instance)
            .ThenBy(row => row.ShownPath, NaturalComparer.Instance)], rows.Count);
    }

    private static LibraryRow Video(ScannedMedia media, string name, string where) =>
        new(LibraryRowKind.Video, media.ShownPath, media.Path, name,
            !media.Kept ? where : where.Length == 0 ? "Unavailable" : $"Unavailable \u00B7 {where}", !media.Kept);
}
