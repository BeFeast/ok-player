namespace OkPlayer.Core.Jellyfin;

/// <summary>How opening a title of the queue again ended. Without a playback and a problem, something newer took
/// over.</summary>
/// <param name="Problem">Why it cannot be opened, for the viewer.</param>
public sealed record JellyfinReopened(JellyfinPlayback? Playback, string? Problem);

/// <summary>
/// The Jellyfin titles of the player's queue. The queue holds their locations, which name nothing and open once; this
/// knows what they are and gets a new location for the same title and edition. In memory only. Call it from the UI
/// thread.
/// </summary>
/// <param name="canPlay">Whether the player can open an <c>okpjellyfin://</c> location.</param>
public sealed class JellyfinQueue(Func<JellyfinService?> service, Func<bool> canPlay)
{
    private readonly Dictionary<string, JellyfinPlayback> _titles = new(StringComparer.OrdinalIgnoreCase); // as Playlist
    private int _request;

    /// <summary>The title that waits for the server, or null.</summary>
    public string? Opening { get; private set; }

    /// <summary>The player opened this title, so its location may be in the queue.</summary>
    public void Remember(JellyfinPlayback playback) => _titles[playback.Stream] = playback;

    /// <summary>The title behind a location. Null for everything that is not from Jellyfin.</summary>
    public string? TitleOf(string? location) =>
        !JellyfinPlayback.IsStream(location) ? null
        : _titles.TryGetValue(location!, out var playback) ? playback.Title : "Jellyfin title";

    /// <summary>Ask the core for a new location of a title in the queue, which starts at its kept place. The entry
    /// keeps its position. When this fails, the queue stays as it is.</summary>
    /// <param name="queue">The queue as it is when the answer comes. The title may be gone from it by then.</param>
    public async Task<JellyfinReopened> ReopenAsync(string location, Func<Playlist?> queue)
    {
        if (Opening == location)
            return new JellyfinReopened(null, null); // the first request will do
        int request = ++_request;
        Opening = location;
        string? problem;
        try
        {
            if (!_titles.TryGetValue(location, out var before) || before.Video is not { } video)
                problem = "Choose it in the Jellyfin window again.";
            else if (service() is not { } jellyfin)
                problem = JellyfinService.SignInFirst;
            else if (!canPlay())
                problem = JellyfinBrowser.PlaybackUnavailable;
            else
            {
                var result = await jellyfin.PlayAsync(video, before.Version);
                if (request != _request)
                    return new JellyfinReopened(null, null);
                if (result.Playback is { } playback)
                {
                    if (queue()?.Rename(location, playback.Stream) != true)
                        return new JellyfinReopened(null, null); // removed meanwhile
                    _titles.Remove(location);
                    Remember(playback);
                    return new JellyfinReopened(playback, null);
                }
                problem = "It has several editions now. Choose one in the Jellyfin window.";
            }
        }
        catch (JellyfinException e)
        {
            problem = e.Message;
        }
        catch (OperationCanceledException)
        {
            problem = service()?.User is null ? JellyfinService.SignInFirst : "The Jellyfin account has just changed. Try again.";
        }
        finally
        {
            if (request == _request)
                Opening = null;
        }
        return new JellyfinReopened(null, request == _request ? problem : null);
    }

    /// <summary>Something else was opened or closed: an answer still on its way does not count.</summary>
    public void Cancel()
    {
        _request++;
        Opening = null;
    }
}
