using System.Runtime.InteropServices;

namespace OkPlayer.Core.Ffi;

/// <summary>
/// Pictures for History and bookmarks (<c>okp_mpv</c> posters, <c>okp_core::url_poster</c>). Images are four
/// bytes a pixel in the order B, G, R, unused. Decoding takes up to seconds, so stay off the UI thread.
/// </summary>
public static class HistoryPosters
{
    public const int PosterWidth = 384;
    public const int PosterHeight = 216;
    public const int FrameWidth = 160;
    public const int FrameHeight = 90;

    // Both sizes count the final NUL.
    private const int KeyCapacity = 17;
    private const int UrlPathCapacity = 99;

    /// <summary>Whether the page is one public YouTube video.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe bool IsYouTubeVideoPage(string url)
    {
        fixed (byte* text = Text(url, nameof(url)))
            return LiveMpvMethods.okp_is_youtube_video_page(text);
    }

    /// <summary>Whether the text is a title to show, rather than an address standing in for one.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe bool IsPublicVideoTitle(string title)
    {
        fixed (byte* text = Text(title, nameof(title)))
            return LiveMpvMethods.okp_is_public_video_title(text);
    }

    /// <summary>16 hexadecimal digits that change with the local video or its cover. Null when the file cannot
    /// have a poster.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe string? Key(string path)
    {
        var output = stackalloc byte[KeyCapacity];
        fixed (byte* text = Text(path, nameof(path)))
            return LiveMpvMethods.okp_history_poster_key(text, output, KeyCapacity) ? Written(output) : null;
    }

    /// <summary>Where the poster of an online video is kept, relative to the cache directory. Says nothing about
    /// whether it is there. Null for an empty address.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe string? UrlPath(string url)
    {
        var output = stackalloc byte[UrlPathCapacity];
        fixed (byte* text = Text(url, nameof(url)))
            return LiveMpvMethods.okp_history_url_poster_path(text, output, UrlPathCapacity) ? Written(output) : null;
    }

    /// <summary><see cref="UrlPath"/>, then the places older versions used for the same video. Take the first
    /// that holds a readable image.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe IReadOnlyList<string> UrlPaths(string url)
    {
        var paths = new List<string>();
        var output = stackalloc byte[UrlPathCapacity];
        fixed (byte* text = Text(url, nameof(url)))
            while (LiveMpvMethods.okp_history_url_poster_path_at(text, (uint)paths.Count, output, UrlPathCapacity))
                paths.Add(Written(output));
        return paths;
    }

    /// <summary>A poster for a local video, <see cref="PosterWidth"/> by <see cref="PosterHeight"/>: its cover, or
    /// a frame that shows something. Null when there is none.</summary>
    /// <param name="duration">Seconds, or null when unknown.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe byte[]? Decode(string path, double? duration = null)
    {
        // The core measures the file when it gets 0, or anything else that is no duration.
        if (duration is { } seconds && !(double.IsFinite(seconds) && seconds > 0))
            throw new ArgumentOutOfRangeException(nameof(duration), duration, null);
        var image = new byte[PosterWidth * PosterHeight * 4];
        fixed (byte* text = Text(path, nameof(path)), pixels = image)
            return LiveMpvMethods.okp_history_poster_decode(text, duration ?? 0, pixels, (nuint)image.Length)
                ? image : null;
    }

    /// <summary>One frame of a local video, <see cref="FrameWidth"/> by <see cref="FrameHeight"/>. Null when it
    /// cannot be decoded.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe byte[]? FrameAt(string path, double seconds)
    {
        if (!double.IsFinite(seconds) || seconds < 0)
            throw new ArgumentOutOfRangeException(nameof(seconds), seconds, null);
        var image = new byte[FrameWidth * FrameHeight * 4];
        fixed (byte* text = Text(path, nameof(path)), pixels = image)
            return LiveMpvMethods.okp_media_frame_decode(text, seconds, pixels, (nuint)image.Length) ? image : null;
    }

    private static byte[] Text(string value, string parameter)
    {
        var text = Utf8Text.Encode(value, parameter);
        OkpCore.EnsureLiveMpv();
        return text;
    }

    private static unsafe string Written(byte* text) =>
        Utf8Text.Decode(MemoryMarshal.CreateReadOnlySpanFromNullTerminated(text));
}
