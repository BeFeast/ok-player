using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;

namespace OkPlayer.Core.Music;

/// <summary>How the library is listed.</summary>
public enum MusicView { Albums, Artists, Folders }

/// <summary>A song as it is shown: tags first, then what the file and folder names say.</summary>
/// <param name="Folder">The folder, starting with the name of the music folder it is in.</param>
public sealed record MusicSong(
    string Path, string Title, string? Artist, string Album, string? AlbumArtist, string Folder,
    int? Number, int Disc, int? Year, double? Duration)
{
    private readonly string _search = string.Join('\n', Title, Artist, Album, AlbumArtist, Folder, System.IO.Path.GetFileName(Path));

    /// <summary>False for a file that is only in the cloud: reading it would download it.</summary>
    public bool OnThisComputer { get; init; } = true;

    internal long Size { get; init; }
    internal DateTime ModifiedUtc { get; init; }

    internal bool Matches(string[] words) =>
        Array.TrueForAll(words, word => _search.Contains(word, StringComparison.OrdinalIgnoreCase));
}

/// <summary>An album, an artist or a folder with its songs in playing order.</summary>
public sealed record MusicGroup(string Id, string Title, string Detail, IReadOnlyList<MusicSong> Songs)
{
    /// <summary>What a queue of these songs is made of.</summary>
    public QueueOrigin Origin { get; init; } = QueueOrigin.Mixed;

    /// <summary>"9 songs", with the length when it is known for all of them.</summary>
    public string Summary
    {
        get
        {
            string count = Songs.Count == 1 ? "1 song" : $"{Songs.Count} songs";
            double? total = Songs.Aggregate((double?)0, (sum, song) => sum + song.Duration);
            return total is > 0 ? $"{count} \u00B7 {Math.Max(1, Math.Round(total.Value / 60))} min" : count;
        }
    }
}

/// <summary>What the player is asked to play: songs in order, and the one to start with.</summary>
public sealed record MusicQueue(IReadOnlyList<string> Paths, int Start)
{
    public string First => Paths[Start];

    public QueueOrigin Origin { get; init; } = QueueOrigin.Mixed;

    /// <summary>A song starts at its beginning, as in the other players. An audiobook goes on from its saved place,
    /// which playing from the beginning would overwrite.</summary>
    public bool FromStart => !MediaFormats.IsAudiobook(First);

    /// <summary>The songs as listed, from <paramref name="start"/> or from the top. Songs before the chosen one stay
    /// in the queue, so Previous reaches them. Null when there is nothing to play or the chosen one is not listed.</summary>
    /// <param name="origin">Where they were listed. Null for what a search found.</param>
    public static MusicQueue? From(IReadOnlyList<MusicSong> songs, MusicSong? start = null, QueueOrigin? origin = null)
    {
        int index = start is null ? 0 : songs.ToList().FindIndex(song => song.Path == start.Path);
        return index < 0 || songs.Count == 0 ? null : new MusicQueue(songs.Select(song => song.Path).ToList(), index)
        {
            Origin = origin ?? QueueOrigin.Mixed,
        };
    }

    public Playlist ToPlaylist() => new(Paths, First, sort: false) { Origin = Origin };
}

/// <summary>The scanned songs by album, artist and folder. As in the shared core, an album is a folder and tags name it
/// when all its files agree. Beyond that, "CD 1" and "CD 2" are one album, and a folder with several whole albums
/// in it is split by their tags.</summary>
public sealed class MusicLibrary
{
    public const string UnknownArtist = "Unknown artist";
    private const string VariousArtists = "Various artists";

    public static readonly MusicLibrary Empty = new([]);

    private readonly Dictionary<MusicView, IReadOnlyList<MusicGroup>> _views;

    public MusicLibrary(IReadOnlyList<MusicTrack> tracks)
    {
        var albums = tracks.GroupBy(AlbumFolder, MusicFolderStore.Paths).SelectMany(SplitFolder).Select(Album).ToList();
        List<MusicSong> songs = albums.SelectMany(album => album.Songs).ToList();
        Songs = songs;
        _views = new()
        {
            [MusicView.Albums] = Sorted(albums),
            [MusicView.Artists] = Sorted(songs
                .GroupBy(song => song.AlbumArtist ?? song.Artist ?? UnknownArtist, StringComparer.OrdinalIgnoreCase)
                .Select(Artist)),
            [MusicView.Folders] = Sorted(songs
                .GroupBy(song => Path.GetDirectoryName(song.Path) ?? song.Folder, MusicFolderStore.Paths)
                .Select(folder => new MusicGroup(folder.Key, folder.First().Folder, "",
                    [.. folder.OrderBy(song => song.Path, NaturalComparer.Instance).ThenBy(song => song.Path, StringComparer.Ordinal)])
                    { Origin = QueueOrigin.Folder })),
        };
    }

    public IReadOnlyList<MusicSong> Songs { get; }

    /// <summary>The groups of a view, or those with a song that matches the search.</summary>
    public IReadOnlyList<MusicGroup> Groups(MusicView view, string? search = null)
    {
        string[] words = Words(search);
        return words.Length == 0
            ? _views[view]
            : _views[view].Where(group => group.Songs.Any(song => song.Matches(words))).ToList();
    }

    /// <summary>The album this file is in, or null when the library does not have it.</summary>
    public MusicGroup? AlbumOf(string path) =>
        _views[MusicView.Albums].FirstOrDefault(album => album.Songs.Any(song => MusicFolderStore.Paths.Equals(song.Path, path)));

    /// <summary>The songs that match the search, in the order of the view. None without a search.</summary>
    public IReadOnlyList<MusicSong> Find(MusicView view, string? search)
    {
        string[] words = Words(search);
        return words.Length == 0 ? [] : _views[view].SelectMany(group => group.Songs).Where(song => song.Matches(words)).ToList();
    }

    /// <summary>Every word has to occur somewhere: in the title, artist, album, folder or file name.</summary>
    private static string[] Words(string? search) =>
        (search ?? "").Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries);

    private static List<MusicGroup> Sorted(IEnumerable<MusicGroup> groups) =>
        groups.OrderBy(group => group.Title, NaturalComparer.Instance)
            .ThenBy(group => group.Detail, NaturalComparer.Instance)
            .ThenBy(group => group.Id, StringComparer.Ordinal).ToList();

    // ---- albums ----

    private sealed record Source(string Folder, string? Tag, List<MusicTrack> Tracks);

    /// <summary>The folder of the album a file is in: the one above for "CD 2".</summary>
    private static string AlbumFolder(MusicTrack track) =>
        DiscOf(track) is not null && Path.GetDirectoryName(track.Folder) is { } above ? above : track.Folder;

    /// <summary>The number of a "CD 2" or "Disc 2" folder below a music folder.</summary>
    private static int? DiscOf(MusicTrack track)
    {
        if (MusicFolderStore.Paths.Equals(track.Folder, track.Root))
            return null;
        string name = Path.GetFileName(track.Folder);
        foreach (string word in (string[])["cd", "disc", "disk"])
            if (name.StartsWith(word, StringComparison.OrdinalIgnoreCase)
                && int.TryParse(name.AsSpan(word.Length).Trim([' ', '-', '_', '.']), System.Globalization.NumberStyles.None, null, out int disc)
                && disc is > 0 and < 100)
                return disc;
        return null;
    }

    /// <summary>One album, or several when at least two have two songs or more each. Single songs of many albums are a
    /// compilation, and stay together.</summary>
    private static IEnumerable<Source> SplitFolder(IGrouping<string, MusicTrack> folder)
    {
        var tagged = folder.Where(track => track.Tags.Album is not null)
            .GroupBy(track => track.Tags.Album!, StringComparer.OrdinalIgnoreCase).Where(album => album.Count() > 1).ToList();
        if (tagged.Count < 2)
            return [new Source(folder.Key, null, [.. folder])];
        var whole = tagged.Select(album => new Source(folder.Key, album.Key, [.. album])).ToList();
        var rest = folder.Except(tagged.SelectMany(album => album)).ToList();
        if (rest.Count > 0)
            whole.Add(new Source(folder.Key, null, rest));
        return whole;
    }

    private static MusicGroup Album(Source source)
    {
        List<MusicTrack> tracks = source.Tracks;
        string root = tracks[0].Root;
        var (folderArtist, folderTitle, folderYear) = ParseAlbumFolder(NameOf(source.Folder));
        string title = source.Tag ?? Shared(tracks.Select(track => track.Tags.Album)) ?? folderTitle;
        string? artist = Shared(tracks.Select(track => track.Tags.AlbumArtist)) ?? Shared(tracks.Select(track => track.Tags.Artist));
        bool several = tracks.Select(track => track.Tags.Artist).OfType<string>().Distinct(StringComparer.OrdinalIgnoreCase).Count() > 1;
        // The names of folders speak for untagged files only: a folder of many tagged albums is nobody's.
        if (artist is null && !several && source.Tag is null)
            artist = folderArtist ?? ArtistFolder(source.Folder, root);
        int? year = Shared(tracks.Select(track => track.Tags.Year?.ToString())) is { } shared ? int.Parse(shared)
            : source.Tag is null ? folderYear : null;

        List<MusicSong> songs = tracks.Select(track =>
            {
                var (number, name) = ParseFileName(Path.GetFileNameWithoutExtension(track.Path));
                return new MusicSong(track.Path, track.Tags.Title ?? name, track.Tags.Artist ?? artist, title, artist,
                    ShownFolder(track), track.Tags.Number ?? number, track.Tags.Disc ?? DiscOf(track) ?? 1,
                    track.Tags.Year ?? year, track.Tags.Duration)
                {
                    OnThisComputer = track.OnThisComputer, Size = track.Size, ModifiedUtc = track.ModifiedUtc,
                };
            })
            .OrderBy(song => song.Disc)
            .ThenBy(song => song.Number ?? int.MaxValue)
            .ThenBy(song => Path.GetFileName(song.Path), NaturalComparer.Instance)
            .ThenBy(song => song.Path, StringComparer.Ordinal).ToList();

        string? shownArtist = artist ?? (several ? VariousArtists : null);
        return new MusicGroup(source.Folder + "\n" + source.Tag, title,
            string.Join(" \u00B7 ", new[] { shownArtist, year?.ToString() }.OfType<string>()), songs)
        {
            Origin = QueueOrigin.Of(title),
        };
    }

    /// <summary>The value all songs with one agree on.</summary>
    private static string? Shared(IEnumerable<string?> values)
    {
        List<string> known = values.OfType<string>().Distinct(StringComparer.OrdinalIgnoreCase).Take(2).ToList();
        return known.Count == 1 ? known[0] : null;
    }

    /// <summary>In <c>Music\Artist\Album</c>, the artist.</summary>
    private static string? ArtistFolder(string album, string root)
    {
        if (!MusicScanner.IsUnder(album, root))
            return null;
        string[] parts = Path.GetRelativePath(root, album).Split(Path.DirectorySeparatorChar);
        return parts.Length > 1 ? parts[0] : null;
    }

    private static string ShownFolder(MusicTrack track) =>
        MusicScanner.IsUnder(track.Folder, track.Root)
            ? Path.Combine(NameOf(track.Root), Path.GetRelativePath(track.Root, track.Folder))
            : NameOf(track.Folder);

    /// <summary>The last part of a path; a whole drive has none and is called by its path.</summary>
    private static string NameOf(string folder) => Path.GetFileName(folder) is { Length: > 0 } name ? name : folder;

    private static MusicGroup Artist(IGrouping<string, MusicSong> artist)
    {
        int albums = artist.Select(song => song.Album).Distinct(StringComparer.OrdinalIgnoreCase).Count();
        // The songs come album by album in album order; a stable sort keeps that inside each album.
        var songs = artist.GroupBy(song => (Path.GetDirectoryName(song.Path), song.Album))
            .OrderBy(album => album.Min(song => song.Year) ?? int.MaxValue)
            .ThenBy(album => album.Key.Album, NaturalComparer.Instance)
            .ThenBy(album => album.Min(song => song.Disc))
            .ThenBy(album => album.Key.Item1, StringComparer.Ordinal)
            .SelectMany(album => album).ToList();
        return new MusicGroup(artist.Key.ToUpperInvariant(), artist.Key, albums == 1 ? "1 album" : $"{albums} albums", songs)
        {
            Origin = artist.Key == UnknownArtist ? QueueOrigin.Mixed : QueueOrigin.Of(artist.Key),
        };
    }

    // ---- names, as okp-core reads them ----

    /// <summary><c>Artist - Album (Year)</c>; artist and year are optional.</summary>
    internal static (string? Artist, string Title, int? Year) ParseAlbumFolder(string name)
    {
        string rest = name.Trim();
        int? year = null;
        if (rest.Length > 6 && rest[^1] == ')' && rest[^6] == '('
            && int.TryParse(rest.AsSpan(rest.Length - 5, 4), System.Globalization.NumberStyles.None, null, out int value))
        {
            year = value;
            rest = rest[..^6].TrimEnd();
        }
        int dash = rest.IndexOf(" - ", StringComparison.Ordinal);
        if (dash > 0 && rest[(dash + 3)..].Trim() is { Length: > 0 } album)
            return (rest[..dash].Trim(), album, year);
        return (null, rest, year);
    }

    /// <summary><c>02 - Title</c>, <c>02. Title</c> or <c>02 Title</c>. A name that is only a number is a title.</summary>
    internal static (int? Number, string Title) ParseFileName(string stem)
    {
        string name = stem.Trim();
        int digits = name.TakeWhile(char.IsAsciiDigit).Count();
        string rest = name[digits..].TrimStart(' ', '.', '-', '_').Trim();
        return digits is 0 or > 3 || rest.Length == 0 ? (null, name) : (int.Parse(name[..digits]), rest);
    }
}
