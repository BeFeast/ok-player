using OkPlayer.Core.Ffi;
using OkPlayer.Core.InFocus;

namespace OkPlayer.Core.Jellyfin;

public sealed partial class JellyfinService
{
    /// <summary>What the server knows about a film this account plays: facts, trailers, links and similar films.</summary>
    /// <returns>Null for anything but a film, for a stream of another account, in a private session, and when the
    /// server does not describe the film.</returns>
    public async Task<FilmPage?> FilmPageAsync(JellyfinPlayback playback, CancellationToken cancel)
    {
        if (!_ready || AwaitsServer || _session is not { } session || !session.Streams.Contains(playback.Stream)
            || playback.Video is not { Kind: "Movie" } film || isPrivate())
            return null;

        bool refused = false;
        FilmPage? page = await ReadAsync(film);
        if (page is null && refused)
        {
            // As for Play: the core describes only what its latest lists hold.
            var found = await AskAsync(JellyfinRequests.Search(film.Title));
            if (found.Error is null && Decode(found, JellyfinContract.Default.JellyfinItemsReply).Items
                    .FirstOrDefault(listed => listed.Id == film.Id) is { } listed)
                page = await ReadAsync(listed);
        }
        cancel.ThrowIfCancellationRequested();
        RequireCurrent(session);
        return page;

        Task<FilmPage?> ReadAsync(JellyfinVideo listed) =>
            FilmPageReader.ReadAsync((request, _) => AskAsync(request), listed.Id, listed.Overview, cancel);

        async Task<JellyfinReply> AskAsync(string request)
        {
            // The panel may close, or a private session begin, while other requests are served.
            var reply = await ExchangeAsync(session, request, () => !cancel.IsCancellationRequested && !isPrivate());
            refused = reply.Error == JellyfinRequests.Refused;
            return reply;
        }
    }
}
