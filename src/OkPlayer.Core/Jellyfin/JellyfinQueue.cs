using OkPlayer.App.Services;
using OkPlayer.Core.InFocus;
using OkPlayer.Core.Playlists;

namespace OkPlayer.Core.Jellyfin;

/// <summary>How opening a title ended. Without a playback and a problem, something newer took
/// over.</summary>
/// <param name="Problem">Why it cannot be opened, for the viewer.</param>
public sealed record JellyfinReopened(JellyfinPlayback? Playback, string? Problem)
{
    /// <summary>The viewer has chosen the title itself while the server was asked: see
    /// <see cref="JellyfinQueue.ChooseOpening"/>.</summary>
    public bool Chosen { get; init; }
}

/// <summary>
/// The Jellyfin titles of the player's queue. The queue holds their locations, which name nothing outside the account; this
/// knows what they are and gets a new location for the same title and edition. In memory only. Call it from the UI
/// thread.
/// </summary>
/// <param name="canPlay">Whether the player can open an <c>okpjellyfin://</c> location.</param>
/// <param name="whyNot">What to say while it cannot; <see cref="JellyfinBrowser.PlaybackUnavailable"/> without it.</param>
public sealed class JellyfinQueue(Func<JellyfinService?> service, Func<bool> canPlay, Func<string>? whyNot = null) : IFilmPageSource
{
    private readonly Dictionary<string, JellyfinPlayback> _titles = new(StringComparer.OrdinalIgnoreCase); // as Playlist
    private int _request; // for a title of a queue
    private int _choice;  // for a film chosen outside of one, which the queue moving on does not overtake

    /// <summary>The title that waits for the server, or null.</summary>
    public string? Opening { get; private set; }

    private bool _chosen; // the one that is opening

    /// <summary>The viewer chose the title that is <see cref="Opening"/>, which was asked for without that.</summary>
    public void ChooseOpening() => _chosen = Opening is not null;

    /// <summary>Told when a title gets another location.</summary>
    public HistoryService? History { get; init; }

    /// <summary>The player opened this title, so its location may be in the queue.</summary>
    public void Remember(JellyfinPlayback playback) => _titles[playback.Stream] = playback;

    /// <summary>These titles of a saved playlist are about to be in the queue.</summary>
    public void Remember(PlaylistToPlay playlist)
    {
        foreach (var item in playlist.Items.Where(item => JellyfinPlayback.IsStream(item.Path)))
            Remember(new JellyfinPlayback(item.Path, item.Title, 0) { FromPlaylist = true, SavedItem = item.Jellyfin });
    }

    /// <summary>These songs are about to be in the music queue.</summary>
    public void Remember(JellyfinMusic music)
    {
        foreach (var song in music.Songs)
            Remember(song);
    }

    /// <summary>What is known of a location, or null.</summary>
    public JellyfinPlayback? Find(string? location) => location is null ? null : _titles.GetValueOrDefault(location);

    /// <summary>A song, or a title of a saved playlist, whose location the core has withdrawn: another account, another policy
    /// or a refused library. It opens no more, and one that plays stops where it was read to. The location of a film is given
    /// for one opening and says nothing about that.</summary>
    public bool Ended(string? location) =>
        Find(location) is { OpensAgain: true } && service()?.OpensAgain(location!) != true;

    /// <summary>The title behind a location. Null for everything that is not from Jellyfin.</summary>
    public string? TitleOf(string? location) =>
        !JellyfinPlayback.IsStream(location) ? null
        : _titles.TryGetValue(location!, out var playback) ? playback.Title : "Jellyfin title";

    /// <summary>Whether this location is that film, whatever its edition.</summary>
    public bool Is(string? location, JellyfinVideo film) =>
        location is not null && _titles.TryGetValue(location, out var playback)
        && (playback.Video?.Id == film.Id
            || (playback.SavedItem is { } item && Guid.TryParse(film.Id, out var id) && id == item));

    /// <summary>The film page of a location the player opened. Nothing is asked about any other location.</summary>
    public Task<FilmPage?> ReadAsync(string location, CancellationToken cancel) =>
        _titles.TryGetValue(location, out var playback) && service() is { } jellyfin
            ? jellyfin.FilmPageAsync(playback, cancel)
            : Task.FromResult<FilmPage?>(null);

    /// <summary>Ask the core for the location of a film the viewer chose outside the Jellyfin window.</summary>
    /// <param name="choose">Lets the viewer choose one of several editions; null when they choose none.</param>
    public Task<JellyfinReopened> OpenAsync(
        JellyfinVideo film, Func<IReadOnlyList<JellyfinVersion>, Task<JellyfinVersion?>> choose)
    {
        Cancel();
        int choice = _choice;
        return AnswerAsync(() => choice == _choice, async jellyfin =>
        {
            var result = await jellyfin.PlayAsync(film);
            if (choice == _choice && result.Versions.Count > 0)
            {
                if (await choose(result.Versions) is not { } version || choice != _choice)
                    return new JellyfinReopened(null, null);
                result = await jellyfin.PlayAsync(film, version.Id);
            }
            return new JellyfinReopened(result.Playback, result.Playback is null ? "Choose it in the Jellyfin window." : null);
        });
    }

    /// <summary>The same for a title that waits under a song. One of a saved playlist opens again by itself, but not after a
    /// private session or another account: then it is asked for as the film the viewer chose, if they did.</summary>
    public Task<JellyfinReopened> BringBackAsync(string location, Func<Playlist?> queue, JellyfinVideo? film = null) =>
        ReopenAsync(location, queue, service()?.OpensAgain(location) == true ? null : film);

    /// <summary>Ask the core for a new location of a title in the queue, which starts at its kept place. The entry
    /// keeps its position. When this fails, the queue stays as it is.</summary>
    /// <param name="queue">The queue as it is when the answer comes. The title may be gone from it by then.</param>
    /// <param name="film">What it is, when the viewer chose it in a list of the account. Else only what opened from such a list
    /// can be asked for.</param>
    public async Task<JellyfinReopened> ReopenAsync(string location, Func<Playlist?> queue, JellyfinVideo? film = null)
    {
        if (Opening == location)
            return new JellyfinReopened(null, null); // the first request will do
        if (film is null && _titles.TryGetValue(location, out var saved) && saved.OpensAgain)
        {
            // Nothing is asked, so what waits for the server, such as the parked film, goes on waiting.
            return service()?.OpensAgain(location) == true
                ? new JellyfinReopened(saved, null)
                : new JellyfinReopened(null, (saved.Song ? "Choose it in the Jellyfin window again." : "Open its playlist again.")
                    + " The Jellyfin account or the private session has changed.");
        }
        int request = ++_request;
        (Opening, _chosen) = (location, false);
        if (!_titles.TryGetValue(location, out var before) || (before.Video ?? film) is not { } video)
        {
            Opening = null;
            return new JellyfinReopened(null, "Choose it in the Jellyfin window again.");
        }
        var answer = await AnswerAsync(() => request == _request, async jellyfin =>
        {
            var result = await jellyfin.PlayAsync(video, before.Version);
            if (request != _request)
                return new JellyfinReopened(null, null);
            if (result.Playback is not { } playback)
                return new JellyfinReopened(null, "It has several editions now. Choose one in the Jellyfin window.");
            if (queue()?.Rename(location, playback.Stream) != true)
                return new JellyfinReopened(null, null); // removed meanwhile
            History?.Renamed(location, playback.Stream);
            _titles.Remove(location);
            Remember(playback);
            return new JellyfinReopened(playback, null);
        });
        if (request != _request)
            return answer;
        Opening = null;
        return answer with { Chosen = _chosen };
    }

    /// <summary>Run one request to its end, with a reason for the viewer when it fails. It says nothing once a newer
    /// one took over.</summary>
    private async Task<JellyfinReopened> AnswerAsync(Func<bool> wanted, Func<JellyfinService, Task<JellyfinReopened>> ask)
    {
        JellyfinReopened answer;
        try
        {
            answer = service() is not { } jellyfin ? Fails(JellyfinService.SignInFirst)
                : !canPlay() ? Fails(whyNot?.Invoke() ?? JellyfinBrowser.PlaybackUnavailable)
                : await ask(jellyfin);
        }
        catch (JellyfinException e)
        {
            answer = Fails(e.Message);
        }
        catch (OperationCanceledException)
        {
            answer = Fails(service()?.User is null
                ? JellyfinService.SignInFirst : "The Jellyfin account has just changed. Try again.");
        }
        return wanted() ? answer : new JellyfinReopened(null, null);

        static JellyfinReopened Fails(string problem) => new(null, problem);
    }

    /// <summary>The viewer chose something else to open or close: an answer still on its way does not count.</summary>
    public void Cancel()
    {
        _choice++;
        _request++;
        Opening = null;
    }

    /// <summary>The queue in front goes on to its next entry, which is no choice of the viewer: a film they have chosen
    /// still opens.</summary>
    /// <param name="parked">The parked title, or null. Its answer still counts too.</param>
    public void MovesOn(string? parked)
    {
        if (parked is not null && Opening == parked)
            return;
        _request++;
        Opening = null;
    }
}
