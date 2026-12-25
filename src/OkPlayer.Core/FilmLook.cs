using System.Globalization;

namespace OkPlayer.Core;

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

    // The numbers of the chosen tracks, -1 for none, or null when that is not known.
    public int? Audio { get; init; }
    public int? Subtitle { get; init; }
    public int? SecondSubtitle { get; init; }

    /// <summary>The files the viewer has added, in that order. Their tracks have the numbers after those of the film.</summary>
    public IReadOnlyList<string> SubtitleFiles { get; init; } = [];

    /// <summary>For libmpv, once the film is being loaded and the defaults are set.</summary>
    public IReadOnlyList<(string Name, string Value)> Properties =>
    [
        ("speed", Text(Speed)), ("sub-scale", Text(SubtitleScale)),
        ("video-rotate", Text(Rotation)), ("video-aspect-override", Aspect), ("panscan", Fill ? "1" : "0"),
        .. Track("aid", Audio), .. SubtitleTracks,
    ];

    /// <summary>The same for the subtitles alone, once <see cref="SubtitleFiles"/> are there again.</summary>
    public IReadOnlyList<(string Name, string Value)> SubtitleTracks =>
        [.. Track("sid", Subtitle), .. Track("secondary-sid", SecondSubtitle)];

    private static IEnumerable<(string, string)> Track(string name, int? number) =>
        number is { } track ? [(name, track < 0 ? "no" : Text(track))] : [];

    private static string Text(double value) => value.ToString(CultureInfo.InvariantCulture);
}

/// <summary>The subtitle files the viewer adds to the film that is open. libmpv answers for each in the order they were given
/// to it, perhaps when another film is open. Call it from the UI thread.</summary>
public sealed class AddedSubtitles
{
    private readonly List<string> _files = [];
    private readonly Queue<(string Path, int Film, bool Again)> _asked = new();
    private readonly Queue<string> _again = new();
    private int _film;
    private bool _missing;

    /// <summary>Those that were loaded.</summary>
    public IReadOnlyList<string> Files => _files;

    /// <summary>Another film is opened, or the same once more.</summary>
    public void Opened()
    {
        _film++;
        _files.Clear();
        _again.Clear();
        _missing = false;
    }

    /// <summary>libmpv was asked to load this file.</summary>
    /// <param name="again">It is one of <see cref="Again"/>.</param>
    public void Asked(string path, bool again = false) => _asked.Enqueue((path, _film, again));

    /// <summary>libmpv has answered.</summary>
    /// <returns>Which file that was, and whether the viewer has just added it. Null when nothing was asked.</returns>
    public (string Path, bool Again)? Answered(bool loaded)
    {
        if (!_asked.TryDequeue(out var file))
            return null;
        if (file.Film == _film)
        {
            if (loaded)
                _files.Add(file.Path);
            _missing |= !loaded && file.Again;
        }
        return (file.Path, file.Again);
    }

    /// <summary>The film was loaded once more: these are to be added to it again.</summary>
    public void Again(IEnumerable<string> files)
    {
        foreach (string file in files)
            _again.Enqueue(file);
    }

    /// <summary>The next of them. One at a time, because the tracks are numbered as they come.</summary>
    public string? NextAgain() => _again.TryDequeue(out string? file) ? file : null;

    /// <summary>All of them are there, so that every track has the number it had.</summary>
    public bool AllAgain => !_missing && _again.Count == 0;
}
