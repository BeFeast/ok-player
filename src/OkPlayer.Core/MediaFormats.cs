using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;

namespace OkPlayer.Core;

/// <summary>The media file extensions OK Player recognizes — the single source of truth shared by the open
/// picker's filter and the folder-as-playlist scan, so the two never drift apart.</summary>
public static class MediaFormats
{
    /// <summary>The audio-only containers among <see cref="Extensions"/> — files that carry no video plane,
    /// so the player shows a now-playing card instead of a black void. (mpv may still decode embedded cover
    /// art as a video frame; that case is detected at runtime by a non-zero video width.) Covers the common
    /// lossy and lossless/audiophile formats libmpv decodes — a format missing here plays, but would otherwise
    /// fall through to a black screen since there's no video plane and no now-playing card.</summary>
    public static readonly IReadOnlyList<string> AudioExtensions = new[]
    {
        ".mp3", ".flac", ".m4a", ".m4b", ".opus", ".wav", ".ogg", ".oga", ".mka", ".aac",
        ".wv", ".ape", ".wma", ".aiff", ".aif", ".dsf", ".dff", ".tak", ".tta", ".mpc",
        ".ac3", ".dts", ".caf", ".spx", ".amr",
    };

    /// <summary>The video containers OK Player recognizes.</summary>
    public static readonly IReadOnlyList<string> VideoExtensions = new[]
    {
        ".mkv", ".mp4", ".m4v", ".avi", ".mov", ".webm", ".m2ts", ".ts", ".wmv", ".flv",
        ".mpg", ".mpeg", ".3gp", ".3g2", ".ogv", ".vob", ".divx", ".f4v", ".mts", ".m2t",
        ".asf", ".rm", ".rmvb", ".mxf",
    };

    // Composed from the video + audio lists so the two can't drift (and an audio format added above is
    // automatically a recognized media type for the open picker, folder scan, and file associations).
    public static readonly IReadOnlyList<string> Extensions =
        new List<string>(VideoExtensions).Concat(AudioExtensions).ToArray();

    /// <summary>External subtitle file extensions — the single source of truth shared by the "Add subtitle
    /// file" picker filter and the drag-drop router, so a dropped .srt loads as a track, not as media.</summary>
    public static readonly IReadOnlyList<string> SubtitleExtensions = new[]
    {
        ".srt", ".ass", ".ssa", ".sub", ".vtt", ".idx", ".sup",
    };

    private static readonly HashSet<string> Set = new(Extensions, StringComparer.OrdinalIgnoreCase);
    private static readonly HashSet<string> SubSet = new(SubtitleExtensions, StringComparer.OrdinalIgnoreCase);
    private static readonly HashSet<string> AudioSet = new(AudioExtensions, StringComparer.OrdinalIgnoreCase);

    /// <summary>True if the path's extension is a media type we play (case-insensitive).</summary>
    public static bool IsMedia(string path) => Set.Contains(Path.GetExtension(path));

    /// <summary>True if the path's extension is an audio-only container (case-insensitive) — the player has no
    /// video plane to show for it. A song from Jellyfin counts too: its location has no extension of a file.</summary>
    public static bool IsAudio(string path) => AudioSet.Contains(Path.GetExtension(path))
        || Jellyfin.JellyfinPlayback.IsSong(path);

    /// <summary>True for the audiobook container, <c>.m4b</c> (case-insensitive).</summary>
    public static bool IsAudiobook(string path) => ".m4b".Equals(Path.GetExtension(path), StringComparison.OrdinalIgnoreCase);

    /// <summary>True if the path's extension is an external subtitle file (case-insensitive).</summary>
    public static bool IsSubtitle(string path) => SubSet.Contains(Path.GetExtension(path));

    /// <summary>True when <paramref name="text"/> is a single absolute URL that can be handed to mpv as a stream
    /// (http/https/rtmp/rtsp/smb/…) — used to turn a dropped or pasted link into an open. Rejects a paragraph
    /// that merely contains a URL (it won't parse as an absolute Uri) and a bare local file path (it parses as a
    /// <c>file:</c> Uri, which we exclude; local files are opened by path, not through here). Trims the input.</summary>
    public static bool IsPlayableUrl(string? text)
        => !string.IsNullOrWhiteSpace(text)
           && Uri.TryCreate(text.Trim(), UriKind.Absolute, out var uri)
           && !uri.IsFile;
}
