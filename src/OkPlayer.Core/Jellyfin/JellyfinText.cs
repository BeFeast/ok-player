namespace OkPlayer.Core.Jellyfin;

/// <summary>Words for a row of a Jellyfin library.</summary>
public static class JellyfinText
{
    /// <summary>The question before the server is told about viewing, as on macOS.</summary>
    public const string SyncTitle = "Share playback progress with Jellyfin?";
    public const string SyncDetail =
        "When you stop watching, OK Player will send your position and watched status to this Jellyfin profile for " +
        "verified single editions. Private sessions and short replays are excluded.";

    /// <summary>The line under the title: series and episode or year, length, and whether it was seen.</summary>
    public static string Detail(JellyfinEntry entry)
    {
        if (entry.Folder)
            return "";
        if (entry.Video is not { } video)
            return "Cannot be played here yet";
        var parts = new List<string>();
        if (video.Series is { Length: > 0 } series)
            parts.Add(series);
        else if (video.Year is { } year)
            parts.Add($"{year}");
        if (video is { Season: { } season, Episode: { } episode })
            parts.Add($"S{season} E{episode}");
        if (Length(video.Duration) is { } length)
            parts.Add(length);
        if (video.Played)
            parts.Add("Watched");
        return string.Join(" \u00B7 ", parts);
    }

    private static string? Length(double seconds)
    {
        if (!double.IsFinite(seconds) || seconds < 30)
            return null;
        long minutes = (long)Math.Round(seconds / 60);
        return minutes < 60 ? $"{minutes} min" : minutes % 60 == 0 ? $"{minutes / 60} h" : $"{minutes / 60} h {minutes % 60} min";
    }
}
