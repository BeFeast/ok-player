using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

/// <summary>The words on a video in the YouTube window.</summary>
public static class YouTubeText
{
    /// <summary>The length as 4:05 or 1:02:03, or none for a live video and for one whose length is not known.</summary>
    public static string Length(YouTubeCard card) => card.Duration is not { } seconds || !RecentsShelf.IsDurationKnown(seconds) ? ""
        : seconds >= 3600 ? $"{seconds / 3600}:{seconds / 60 % 60:00}:{seconds % 60:00}"
        : $"{seconds / 60}:{seconds % 60:00}";

    public static string Badge(YouTubeCard card) =>
        card.Live ? "LIVE" : card.Premiere ? "PREMIERE" : card.Short ? "SHORT" : "";

    /// <summary>When it came out and how often it was watched.</summary>
    public static string Detail(YouTubeCard card) => Join(" \u00B7 ", card.Published, card.Views);

    /// <summary>What a screen reader says for the whole row.</summary>
    public static string Spoken(YouTubeCard card) => Join(", ", card.Title, card.Channel, Badge(card), Length(card),
        card.Published, card.Views, card.Percent is { } percent ? $"{percent}% watched" : null,
        card.Viewed ? "Viewed" : null, card.Later ? "In Watch Later" : null, card.Starred ? "Favorite" : null);

    /// <summary>Whether the controls beside the title of the page leave it too little to be read.</summary>
    /// <param name="textScale">Of Windows, from 1 to 2.25.</param>
    public static bool TitleNeedsARow(double width, double controls, double textScale) =>
        width - controls - 8 < 140 * Math.Clamp(textScale, 1, 2.25);

    private static string Join(string separator, params string?[] parts) =>
        string.Join(separator, parts.Where(part => !string.IsNullOrEmpty(part)));
}
