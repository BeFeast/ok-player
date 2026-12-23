namespace OkPlayer.Core.Jellyfin;

/// <summary>A title ready for the player.</summary>
/// <param name="Stream">A one-time <c>okpjellyfin://</c> location inside the shared core, not a web address. The
/// core serves its bytes through a custom libmpv protocol. It grants access, so never log it.</param>
/// <param name="Start">Where to start, in seconds.</param>
public sealed record JellyfinPlayback(string Stream, string Title, double Start)
{
    private const string Scheme = "okpjellyfin://";

    public static bool IsStream(string? location) =>
        location is not null && location.StartsWith(Scheme, StringComparison.Ordinal);

    public override string ToString() => nameof(JellyfinPlayback);
}

/// <summary>What Play led to: something to play, or editions to choose from.</summary>
public sealed record JellyfinPlayResult(JellyfinPlayback? Playback, IReadOnlyList<JellyfinVersion> Versions);
