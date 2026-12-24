namespace OkPlayer.Core.Jellyfin;

/// <summary>
/// The Jellyfin titles of the player's queue. The queue holds their locations, which name nothing; this
/// knows what they are. In memory only. Call it from the UI thread.
/// </summary>
public sealed class JellyfinQueue
{
    private readonly Dictionary<string, JellyfinPlayback> _titles = new(StringComparer.OrdinalIgnoreCase); // as Playlist

    /// <summary>The player opened this title, so its location may be in the queue.</summary>
    public void Remember(JellyfinPlayback playback) => _titles[playback.Stream] = playback;

    /// <summary>The title behind a location. Null for everything that is not from Jellyfin.</summary>
    public string? TitleOf(string? location) =>
        !JellyfinPlayback.IsStream(location) ? null
        : _titles.TryGetValue(location!, out var playback) ? playback.Title : "Jellyfin title";
}
