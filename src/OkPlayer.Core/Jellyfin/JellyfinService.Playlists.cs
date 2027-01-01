using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Jellyfin;

/// <summary>Locations for the Jellyfin titles of a saved playlist.</summary>
/// <param name="Batch">To be handed to <see cref="JellyfinService.ActivatePlaylistAsync"/> once the first one is
/// opened.</param>
/// <param name="Streams">One for each title, in the same order. It opens as often as needed.</param>
public sealed record JellyfinPlaylist(Guid Batch, IReadOnlyList<string> Streams)
{
    /// <summary>The server has this title no more, or not in the edition that was saved. The core names the location
    /// so; it opens nothing.</summary>
    public static bool IsUnavailable(string stream) => stream.EndsWith("/Unavailable", StringComparison.Ordinal);

    public override string ToString() => nameof(JellyfinPlaylist);
}

/// <summary>Jellyfin titles in saved playlists. A playlist holds who may see a title, its ID and its edition; the
/// core turns an open stream into those and, when the playlist plays, those into streams.</summary>
public sealed partial class JellyfinService
{
    /// <summary>Whose titles a saved playlist may hold and show now. Null when signed out and in a private
    /// session.</summary>
    public string? PlaylistProfile => _ready && !isPrivate() ? _viewing?.PlaylistProfile : null;

    /// <summary>Whether a queue of the player still has a location that <see cref="OpensAgain"/>. Listing the libraries
    /// again would withdraw it.</summary>
    public Func<bool>? PlaylistInUse { get; set; }

    private bool PlaylistPlays => _viewing is { } viewing
        && viewing.PlaylistStreams.Count + viewing.SongStreams.Count > 0 && PlaylistInUse?.Invoke() == true;

    /// <summary>What to save for each stream, in the same order. Null marks a song Jellyfin has yet to check.</summary>
    public async Task<IReadOnlyList<PlaylistEntry?>> CapturePlaylistAsync(IReadOnlyCollection<string> streams)
    {
        var reply = await AskAsync(JellyfinRequests.CapturePlaylist(streams),
            PlaylistJson.Default.JellyfinCapturedReply);
        var entries = reply.PlaylistEntries;
        var omitted = (reply.PlaylistOmitted ?? []).ToHashSet();
        if (omitted.Count != (reply.PlaylistOmitted?.Count ?? 0)
            || omitted.Any(index => index < 0 || index >= streams.Count)
            || entries.Count != streams.Count - omitted.Count
            || entries.Any(entry => entry.Source is not PlaylistSource.Jellyfin))
            throw Unreadable();

        var slots = new PlaylistEntry?[streams.Count];
        for (int slot = 0, entry = 0; slot < slots.Length; slot++)
        {
            if (!omitted.Contains(slot))
                slots[slot] = entries[entry++];
        }
        return slots;
    }

    /// <summary>Ask the server for titles of a saved playlist.</summary>
    public async Task<JellyfinPlaylist> PreparePlaylistAsync(IReadOnlyList<PlaylistSource> sources)
    {
        var reply = await AskAsync(JellyfinRequests.PreparePlaylist(sources), PlaylistJson.Default.JellyfinPreparedReply);
        return reply.PlaylistStreams.Count == sources.Count && reply.PlaylistStreams.All(JellyfinPlayback.IsStream)
            ? new JellyfinPlaylist(reply.PlaylistBatch, reply.PlaylistStreams) : throw Unreadable();
    }

    /// <summary>The player opened the first title. The core lets go of the playlist before.</summary>
    public async Task ActivatePlaylistAsync(JellyfinPlaylist playlist)
    {
        if (_viewing is not { } viewing)
            return;
        viewing.PlaylistStreams.Clear();
        viewing.PlaylistStreams.UnionWith(playlist.Streams);
        await SendAsync(Current(), JellyfinRequests.ActivatePlaylist(playlist.Batch));
    }

    /// <summary>This location of a saved playlist, or of a song, still opens.</summary>
    public bool OpensAgain(string stream) =>
        HasSong(stream) || (_ready && _viewing?.PlaylistStreams.Contains(stream) == true);
}
