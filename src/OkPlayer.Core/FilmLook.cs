using System.Globalization;

namespace OkPlayer.Core;

/// <summary>The numbers of the tracks to play: -1 for none, null where libmpv chooses.</summary>
public sealed record TrackChoice(int? Audio = null, int? Subtitle = null, int? SecondSubtitle = null)
{
    /// <summary>This one, and <paramref name="other"/> where it says nothing.</summary>
    public TrackChoice Or(TrackChoice other) =>
        new(Audio ?? other.Audio, Subtitle ?? other.Subtitle, SecondSubtitle ?? other.SecondSubtitle);

    /// <summary>The options of <c>loadfile</c> for this file alone, or null when there are none. Not to be set after the
    /// command: the file before may still play then, and a track it does not have means "no" for the next one. libmpv forgets
    /// the numbers when the viewer had chosen a track of another file by hand, so <see cref="Among"/> follows.</summary>
    public string? LoadOptions
    {
        get
        {
            string options = string.Join(',', All.Select(track => $"{track.Name}={Text(track.Number)}"));
            return options.Length > 0 ? options : null;
        }
    }

    /// <summary>What to set once the file has loaded. A track it does not have is left out: it would turn the others off.</summary>
    public IReadOnlyList<(string Name, string Value)> Among(IEnumerable<long> audio, IEnumerable<long> subtitles)
    {
        var (sounds, texts) = (audio.ToHashSet(), subtitles.ToHashSet());
        return [.. All.Where(track => track.Number < 0 || (track.Name == "aid" ? sounds : texts).Contains(track.Number))
            .Select(track => (track.Name, Text(track.Number)))];
    }

    // 0 means nothing here, and "auto" to libmpv.
    private IEnumerable<(string Name, int Number)> All =>
        new[] { ("aid", Audio), ("sid", Subtitle), ("secondary-sid", SecondSubtitle) }
            .Where(track => track.Item2 is < 0 or > 0).Select(track => (track.Item1, track.Item2!.Value));

    private static string Text(int number) => number < 0 ? "no" : number.ToString(CultureInfo.InvariantCulture);
}

/// <summary>What the viewer has changed for the film that is open. When the same film has to be loaded once more, it is to go
/// on as it was; every load begins with the defaults.</summary>
public sealed record FilmLook
{
    public double Speed { get; init; } = 1;
    public double SubtitleScale { get; init; } = 1;

    /// <summary>Degrees: 0, 90, 180 or 270.</summary>
    public int Rotation { get; init; }

    /// <summary>"no" is the one of the film.</summary>
    public string Aspect { get; init; } = "no";

    /// <summary>The video fills the window.</summary>
    public bool Fill { get; init; }

    /// <summary>Seconds.</summary>
    public double SubtitleDelay { get; init; }

    // Of the A-B loop, in seconds, or null.
    public double? LoopFrom { get; init; }
    public double? LoopTo { get; init; }

    // The numbers of the chosen tracks, -1 for none, or null when that is not known.
    public int? Audio { get; init; }
    public int? Subtitle { get; init; }
    public int? SecondSubtitle { get; init; }

    // The file of the chosen one when the viewer has added it. Its number depends on the files before it.
    public string? SubtitleFile { get; init; }
    public string? SecondSubtitleFile { get; init; }

    /// <summary>The files the viewer has added, in that order.</summary>
    public IReadOnlyList<string> SubtitleFiles { get; init; } = [];

    /// <summary>For libmpv, once the film is being loaded and the defaults are set. What the viewer has not changed is left
    /// out: it may come from their mpv.conf.</summary>
    public IReadOnlyList<(string Name, string Value)> Properties
    {
        get
        {
            var all = new List<(string, string)> { ("speed", Text(Speed)), ("sub-scale", Text(SubtitleScale)) };
            if (Rotation != 0) all.Add(("video-rotate", Text(Rotation)));
            if (Aspect != "no") all.Add(("video-aspect-override", Aspect));
            if (Fill) all.Add(("panscan", "1"));
            return all;
        }
    }

    /// <summary>The same once the film has loaded. libmpv drops these with the file before, which may still be there until
    /// then.</summary>
    public IReadOnlyList<(string Name, string Value)> OnceLoaded =>
    [
        ("sub-delay", Text(SubtitleDelay)),
        ("ab-loop-a", LoopFrom is { } from ? Text(from) : "no"), ("ab-loop-b", LoopTo is { } to ? Text(to) : "no"),
    ];

    /// <summary>The tracks that are of the film itself.</summary>
    public TrackChoice OfFilm => new(
        Audio, SubtitleFile is null ? Subtitle : null, SecondSubtitleFile is null ? SecondSubtitle : null);

    /// <summary>The chosen subtitles once <see cref="SubtitleFiles"/> are there again. One whose file is gone is left to
    /// libmpv.</summary>
    /// <param name="subtitles">The numbers and files of the subtitle tracks there are now.</param>
    public TrackChoice WithFiles(IReadOnlyList<(long Number, string? File)> subtitles)
    {
        return new(null, Find(SubtitleFile, Subtitle), Find(SecondSubtitleFile, SecondSubtitle));

        int? Find(string? file, int? number) => file is null ? number
            // The viewer may have added the same file twice.
            : subtitles.Where(track => track.File == file).OrderByDescending(track => track.Number == number)
                .Select(track => (int?)track.Number).FirstOrDefault();
    }

    private static string Text(double value) => value.ToString(CultureInfo.InvariantCulture);
}

/// <summary>The tracks of the film that is open: which are to play, and the subtitle files the viewer adds. libmpv answers for
/// each file in the order they were given to it, perhaps when another film is open. Call it from the UI thread.</summary>
public sealed class FilmTracks
{
    private readonly List<string> _files = [];
    private readonly Queue<(string Path, int Film, bool Again)> _asked = new();
    private readonly Queue<string> _again = new();
    private FilmLook? _look; // while its files come back
    private int _film;
    private bool _viewerChose;

    /// <summary>The files that were loaded.</summary>
    public IReadOnlyList<string> Files => _files;

    /// <summary>To be set once the film has loaded.</summary>
    public TrackChoice Choice { get; private set; } = new();

    /// <summary>Another film is opened, or the same once more.</summary>
    /// <param name="look">What the same one had. Its files are to be added again.</param>
    public void Opened(TrackChoice? choice = null, FilmLook? look = null)
    {
        _film++;
        _files.Clear();
        _again.Clear();
        (Choice, _look, _viewerChose) = (choice ?? new(), look, false);
        foreach (string file in look?.SubtitleFiles ?? [])
            _again.Enqueue(file);
    }

    /// <summary>History was read only now, and has this for the film.</summary>
    public void Remembered(TrackChoice choice)
    {
        if (!_viewerChose)
            Choice = Choice.Or(choice);
    }

    /// <summary>The viewer chooses a track, or adds a file. Nothing else is chosen or added for them any more.</summary>
    public void ViewerChose()
    {
        (Choice, _look, _viewerChose) = (new(), null, true);
        _again.Clear();
    }

    /// <summary>libmpv was asked to load this file.</summary>
    /// <param name="again">It is from <see cref="NextAgain"/>.</param>
    public void Asked(string path, bool again = false) => _asked.Enqueue((path, _film, again));

    /// <summary>libmpv has answered.</summary>
    /// <returns>Which file that was, and whether the viewer has just added it. Null when nothing was asked.</returns>
    public (string Path, bool Again)? Answered(bool loaded)
    {
        if (!_asked.TryDequeue(out var file))
            return null;
        if (file.Film == _film && loaded)
            _files.Add(file.Path);
        return (file.Path, file.Again);
    }

    /// <summary>The film has loaded once more, and the files of the viewer are not all back.</summary>
    public bool Returns => _look is not null;

    /// <summary>The next file to add again. One at a time, so that the tracks have their old order.</summary>
    public string? NextAgain() => _again.TryDequeue(out string? file) ? file : null;

    /// <summary>The list of tracks was read again.</summary>
    /// <param name="subtitles">As for <see cref="FilmLook.WithFiles"/>.</param>
    /// <returns>What to set now that every file has had its turn, or nothing.</returns>
    public TrackChoice Returned(IReadOnlyList<(long Number, string? File)> subtitles)
    {
        if (_look is not { } look || _again.Count > 0 || _asked.Any(file => file.Again && file.Film == _film))
            return new();
        _look = null;
        return look.WithFiles(subtitles);
    }
}
