namespace OkPlayer.Core.Jellyfin;

/// <summary>Words for a row of a Jellyfin library.</summary>
public static class JellyfinText
{
    /// <summary>The question before the server is told about viewing, as on macOS.</summary>
    public const string SyncTitle = "Share playback progress with Jellyfin?";
    public const string SyncDetail =
        "When you stop watching, OK Player will send your position and watched status to this Jellyfin profile for " +
        "verified single editions. Private sessions and short replays are excluded.";

    /// <summary>The line under the title. Of an album: artist and year. Of a song: artist and length. Of a video: series and episode or year, length, and whether it was seen.</summary>
    public static string Detail(JellyfinEntry entry)
    {
        var parts = new List<string>();
        if (entry.Folder || entry.IsSong)
        {
            if (entry.Artists is { Count: > 0 } artists)
                parts.Add(string.Join(", ", artists));
            if (entry is { Folder: true, Year: { } released })
                parts.Add($"{released}");
            if (entry is { Folder: false, Duration: { } seconds } && double.IsFinite(seconds) && seconds >= 1)
                parts.Add(TimeCode.Format(seconds));
            return string.Join(" \u00B7 ", parts);
        }
        if (entry.Video is not { } video)
            return "Cannot be played here yet";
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
