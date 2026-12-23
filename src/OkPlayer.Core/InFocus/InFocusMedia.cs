namespace OkPlayer.Core.InFocus;

public enum InFocusSource
{
    /// <summary>A file on a disk or a share.</summary>
    LocalFile,

    /// <summary>A Jellyfin title the shared core streams.</summary>
    JellyfinStream,

    /// <summary>Any other address: only its chapters are known.</summary>
    Other,
}

/// <summary>What is playing.</summary>
/// <param name="Location">A path, a web address, or an <c>okpjellyfin://</c> location, which grants access. Never
/// log it.</param>
/// <param name="Duration">Seconds; 0 when unknown.</param>
public sealed record InFocusMedia(string Location, double Duration)
{
    public InFocusSource Source =>
        Location.StartsWith("okpjellyfin://", StringComparison.Ordinal) ? InFocusSource.JellyfinStream
        : Location.Contains("://", StringComparison.Ordinal) ? InFocusSource.Other
        : InFocusSource.LocalFile;

    public override string ToString() => $"{nameof(InFocusMedia)} {{ Source = {Source} }}";
}

/// <summary>Positions on the media timeline.</summary>
public static class InFocusTime
{
    /// <summary>A position the core can be asked about: finite, not negative, and not past a known end.</summary>
    public static double Clamp(double seconds, double duration)
    {
        if (double.IsPositiveInfinity(seconds) && duration > 0 && double.IsFinite(duration))
            return duration;
        if (!double.IsFinite(seconds) || seconds < 0)
            return 0;
        return duration > 0 && seconds > duration ? duration : seconds;
    }

    public static string Format(double seconds) => TimeCode.Format(Clamp(seconds, 0));

    /// <summary>The chapter playing at this position, or null before the first one.</summary>
    public static Ffi.FilmChapter? ChapterAt(IReadOnlyList<Ffi.FilmChapter> chapters, double seconds)
    {
        Ffi.FilmChapter? current = null;
        foreach (var chapter in chapters)
        {
            // The list may come from a server: do not rely on its order.
            if (double.IsFinite(chapter.StartSeconds) && chapter.StartSeconds >= 0 && chapter.StartSeconds <= seconds
                && (current is null || chapter.StartSeconds >= current.StartSeconds))
                current = chapter;
        }
        return current;
    }
}
