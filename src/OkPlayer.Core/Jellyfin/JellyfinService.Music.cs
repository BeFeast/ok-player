namespace OkPlayer.Core.Jellyfin;

/// <summary>The songs of an album, a playlist or a folder on the server, as a queue.</summary>
/// <param name="Title">Of the album, for the line over Up Next.</param>
/// <param name="Start">The place of the song the viewer chose. Those before it stay in the queue, so Previous reaches
/// them.</param>
public sealed record JellyfinMusic(string Title, IReadOnlyList<JellyfinPlayback> Songs, int Start)
{
    public JellyfinPlayback First => Songs[Start];

    public Playlist ToPlaylist() =>
        new(Songs.Select(song => song.Stream), First.Stream, sort: false) { Origin = QueueOrigin.Of(Title) };

    public override string ToString() => nameof(JellyfinMusic);
}

/// <summary>Music of the server. The core gives every song of an album a location at once and asks the server for the
/// file only when the player gets to it, so the queue needs no further request. No place is kept in a song, and the
/// server is told nothing about it.</summary>
public sealed partial class JellyfinService
{
    /// <summary>The core withdrew what it had listed, or the server changed the album.</summary>
    internal const string AlbumGone = "This album has changed or is not available any more. Open it again.";

    /// <summary>Locations for songs of one folder, in the same order. All pages of the folder must have been
    /// listed.</summary>
    /// <param name="root">The library the folder was reached through.</param>
    public async Task<IReadOnlyList<JellyfinPlayback>> QueueMusicAsync(
        string root, string parent, IReadOnlyList<JellyfinEntry> songs)
    {
        Current();
        var granted = _viewing?.SongStreams; // of the policy the answer belongs to
        JellyfinStreamsReply reply;
        try
        {
            reply = await AskAsync(JellyfinRequests.QueueMusic(root, parent, songs.Select(song => song.Id)),
                JellyfinContract.Default.JellyfinStreamsReply);
        }
        catch (JellyfinException e) when (e.Message == JellyfinRequests.Refused)
        {
            throw new JellyfinException(JellyfinFailureKind.Failed, AlbumGone);
        }
        if (granted is null || granted != _viewing?.SongStreams || _viewing!.Private != isPrivate())
            throw new OperationCanceledException(); // another policy is on its way, which withdraws them
        if (reply.Streams.Count != songs.Count || !reply.Streams.All(JellyfinPlayback.IsSong))
            throw Unreadable();
        granted.UnionWith(reply.Streams);
        return [.. reply.Streams.Zip(songs, (stream, song) => new JellyfinPlayback(stream, song.Title, 0))];
    }

    /// <summary>This location is a song of the account that is signed in now.</summary>
    internal bool HasSong(string stream) => _ready && _viewing?.SongStreams.Contains(stream) == true;
}
