using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Jellyfin;

/// <summary>Subtitle files for one open reader. The listing is local. Only a choice in
/// a private session may start a download, and an older choice cannot replace a newer one.</summary>
public sealed class ServerSubtitles(FilmLook? look = null)
{
    private string? _first = look?.SubtitleFile, _second = look?.SecondSubtitleFile;
    private readonly HashSet<string> _asked = [];
    public IReadOnlyList<JellyfinSubtitleTrack> Tracks { get; set; } = [];

    public static bool IsKey(string? file) => file?.StartsWith("jellyfin-subtitle:", StringComparison.Ordinal) == true;

    public void Choose(string? key, bool second)
    {
        if (second)
            _second = key;
        else
            _first = key;
    }

    public bool Request(JellyfinSubtitleTrack track, bool inPrivate, bool byHand) =>
        (byHand || !inPrivate) && _asked.Add(track.Key);

    public void Failed(string key) => _asked.Remove(key);

    /// <summary>Apply a choice once its own file has arrived, regardless of other additions.</summary>
    public TrackChoice Arrived(IEnumerable<MediaTrack> subtitles)
    {
        int? first = null, second = null;
        foreach (var track in subtitles)
        {
            if (track.Number <= 0 || !IsKey(track.File))
                continue;
            if (track.File == _first)
            {
                first = (int)track.Number;
                _first = null;
            }
            if (track.File == _second)
            {
                second = (int)track.Number;
                _second = null;
            }
        }
        return new(Subtitle: first, SecondSubtitle: second);
    }
}
