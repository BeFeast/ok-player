using System.Text.RegularExpressions;

namespace OkPlayer.Core.Jellyfin;

/// <summary>A title ready for the player.</summary>
/// <param name="Stream">An <c>okpjellyfin://</c> location inside the shared core, not a web address. That of a film opens
/// once, see <see cref="OpensAgain"/>. The core serves its bytes through a custom libmpv protocol. It grants access, so
/// never log it.</param>
/// <param name="Start">Where to start, in seconds.</param>
public sealed record JellyfinPlayback(string Stream, string Title, double Start)
{
    private const string Scheme = "okpjellyfin://";

    /// <summary>What was asked for, to ask for it again: the location of a film opens once.</summary>
    public JellyfinVideo? Video { get; init; }

    /// <summary>The edition that was chosen, or null for a title with a single one.</summary>
    public string? Version { get; init; }

    /// <summary>It comes from a saved playlist or from the queue of the last start: its location opens again and
    /// again.</summary>
    public bool FromPlaylist { get; init; }

    /// <summary>Which title of the server it is, when it is <see cref="FromPlaylist"/> and that is known.</summary>
    public Guid? SavedItem { get; init; }

    /// <summary>A song of the server. Its location opens again and again too.</summary>
    public bool Song => IsSong(Stream);

    /// <summary>A song, also one of a saved playlist. No place is kept in it.</summary>
    public bool Audio => IsStream(Stream) && Stream.Contains("/Music.", StringComparison.Ordinal);

    /// <summary>The location holds as long as the sign-in and the policy it was given under.</summary>
    public bool OpensAgain => FromPlaylist || Song;

    public static bool IsStream(string? location) =>
        location is not null && location.StartsWith(Scheme, StringComparison.Ordinal);

    /// <summary>A song the core has put in the queue. It names all of them so, whatever their format is.</summary>
    public static bool IsSong(string? location) =>
        IsStream(location) && location!.EndsWith("/Music.audio", StringComparison.Ordinal);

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
