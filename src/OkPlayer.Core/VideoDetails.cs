using System;
using System.Collections.Generic;
using System.Globalization;
using System.Linq;
using System.Text;

namespace OkPlayer.Core;

/// <summary>What the Video details section of Media information shows for a YouTube video.</summary>
public sealed record VideoDetails(
    string Title, string? Channel, string? Description, string WatchUrl, IReadOnlyList<(string Label, string Value)> Facts)
{
    /// <summary>The details for the current media, or null when it is not the resolved video: a local file,
    /// another stream, or a video that has already been replaced.</summary>
    public static VideoDetails? For(string? currentPath, YouTubeVideo? video)
    {
        if (video is null || currentPath != video.WatchUrl)
            return null;
        var facts = new List<(string, string)>();
        if (video.Published is { } published)
            facts.Add(("Published", published.ToString("MMMM d, yyyy", CultureInfo.InvariantCulture)));
        if (video.IsLive)
            facts.Add(("Duration", "Live"));
        else if (video.Duration is { } duration)
            facts.Add(("Duration", FormatDuration(duration)));
        if (video.Views is { } views)
            facts.Add(("Views", views.ToString("N0", CultureInfo.InvariantCulture)));
        if (video.Likes is { } likes)
            facts.Add(("Likes", likes.ToString("N0", CultureInfo.InvariantCulture)));
        return new VideoDetails(video.Title ?? "YouTube video", video.Channel, video.Description, video.WatchUrl, facts);
    }

    /// <summary>The plain-text form used by "Copy all".</summary>
    public string ClipboardText()
    {
        var text = new StringBuilder("VIDEO DETAILS\n");
        text.Append("  Title: ").Append(Title).Append('\n');
        if (Channel is not null)
            text.Append("  Channel: ").Append(Channel).Append('\n');
        foreach ((string label, string value) in Facts)
            text.Append("  ").Append(label).Append(": ").Append(value).Append('\n');
        text.Append("  URL: ").Append(WatchUrl).Append('\n');
        if (Description is not null)
            text.Append('\n').Append(Description).Append('\n');
        return text.ToString();
    }

    private static string FormatDuration(double seconds)
    {
        var time = TimeSpan.FromSeconds(Math.Round(seconds));
        return time.TotalHours >= 1
            ? $"{(int)time.TotalHours}:{time.Minutes:00}:{time.Seconds:00}"
            : $"{time.Minutes}:{time.Seconds:00}";
    }
}
