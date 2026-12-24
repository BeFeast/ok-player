using System.Text.RegularExpressions;

namespace OkPlayer.Core.Jellyfin;

/// <summary>A title ready for the player.</summary>
/// <param name="Stream">A one-time <c>okpjellyfin://</c> location inside the shared core, not a web address. The
/// core serves its bytes through a custom libmpv protocol. It grants access, so never log it.</param>
/// <param name="Start">Where to start, in seconds.</param>
public sealed record JellyfinPlayback(string Stream, string Title, double Start)
{
    private const string Scheme = "okpjellyfin://";

    /// <summary>What was asked for, to ask for it again: the location opens once.</summary>
    public JellyfinVideo? Video { get; init; }

    /// <summary>The edition that was chosen, or null for a title with a single one.</summary>
    public string? Version { get; init; }

    /// <summary>It comes from a saved playlist: its location opens again and again, and no place is kept in
    /// it.</summary>
    public bool FromPlaylist { get; init; }

    public static bool IsStream(string? location) =>
        location is not null && location.StartsWith(Scheme, StringComparison.Ordinal);

    /// <summary>The text with every stream location cut off after the scheme, for a log. libmpv quotes what it
    /// could not open.</summary>
    public static string Redact(string text) =>
        text.Contains(Scheme, StringComparison.OrdinalIgnoreCase)
            ? Regex.Replace(text, Scheme + @"\S*", Scheme + "...", RegexOptions.IgnoreCase | RegexOptions.CultureInvariant)
            : text;

    public override string ToString() => nameof(JellyfinPlayback);
}

/// <summary>What Play led to: something to play, or editions to choose from.</summary>
public sealed record JellyfinPlayResult(JellyfinPlayback? Playback, IReadOnlyList<JellyfinVersion> Versions);
