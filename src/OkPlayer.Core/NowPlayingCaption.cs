using System;

namespace OkPlayer.Core;

/// <summary>The artist and the album under the title of the playing song, as its tags name them. A tag that is not
/// there is null and has no line. Tags are read in the background, so an answer counts only for the song it was asked
/// for, and only when no later question was asked. Not thread-safe.</summary>
public sealed class NowPlayingCaption
{
    private int? _open; // the open the lines belong to
    private int _asked;

    public string? Artist { get; private set; }

    public string? Album { get; private set; }

    /// <summary>A song is on the screen. When it is another one than before, the lines of that one are gone.</summary>
    /// <param name="open">The number of its open, see <see cref="OpenTracker.Current"/>.</param>
    /// <returns>Whether it is another one, so its tags are to be read.</returns>
    public bool Show(int open)
    {
        if (_open == open)
            return false;
        _open = open;
        _asked++;
        (Artist, Album) = (null, null);
        return true;
    }

    /// <summary>Whether the lines are those of this open.</summary>
    public bool IsFor(int open) => _open == open;

    /// <summary>The tags are about to be read. Hand the result to <see cref="Answer"/>.</summary>
    public int Ask() => ++_asked;

    /// <summary>The tags were read.</summary>
    /// <param name="open">The open the player serves now.</param>
    /// <returns>Whether the lines are to be drawn again.</returns>
    public bool Answer(int asked, int open, string? artist, string? album)
    {
        if (asked != _asked || !IsFor(open))
            return false;
        var before = (Artist, Album);
        (Artist, Album) = (Clean(artist), Clean(album));
        return before != (Artist, Album);
    }

    /// <summary>A tag on one line, or null when it says nothing.</summary>
    internal static string? Clean(string? tag) =>
        string.Join(' ', (tag ?? "").Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries)) is { Length: > 0 } text
            ? text : null;
}
