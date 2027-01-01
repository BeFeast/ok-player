using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Core.Playlists;

/// <summary>An entry of the player's queue.</summary>
/// <param name="Path">A file, an address, or the location of a Jellyfin stream.</param>
/// <param name="Title">What Up Next calls it, or null when it has no name of its own.</param>
public sealed record QueuedItem(string Path, string? Title);

/// <summary>The player's queue when it was asked for.</summary>
/// <param name="Loading">The folder of the open file is still being listed.</param>
/// <param name="Private">It was played in a private session.</param>
public sealed record PlayerQueue(IReadOnlyList<QueuedItem> Items, bool Loading = false, bool Private = false);

/// <summary>An entry that cannot be in a saved playlist.</summary>
public sealed record LeftOutItem(string Title, string Reason);

/// <summary>A queue as a playlist can keep it.</summary>
/// <param name="LeftOut">What it cannot keep, for the viewer to see before it is saved.</param>
/// <param name="Name">A name to begin with.</param>
public sealed record CapturedQueue(IReadOnlyList<PlaylistEntry> Entries, IReadOnlyList<LeftOutItem> LeftOut, string Name);

/// <summary>Turns the player's queue into entries that still play another day: files by their path, videos by their
/// page, Jellyfin titles by their ID. An address that works only now is never saved.</summary>
internal static class QueueCapture
{
    internal const int MaxEntries = 10_000; // as okp_core::playlist_library
    internal const string TemporaryAddress = "A stream address may stop working, so it cannot be saved.";
    internal const string JellyfinGone = "Sign in to Jellyfin and open this title again to save it.";
    internal const string JellyfinSong = "Songs from Jellyfin cannot be saved in a playlist here yet.";
    internal const string JellyfinUncheckedSong = "Jellyfin has not checked this song yet.";
    internal const string Refused = "Its path cannot be saved.";

    /// <exception cref="PlaylistProblem">Nothing can be saved now.</exception>
    public static async Task<CapturedQueue> TakeAsync(PlayerQueue queue, JellyfinService jellyfin, IPlaylistLibrary library)
    {
        if (queue.Private)
            throw new PlaylistProblem("This queue was played in a private session and cannot be saved.");
        if (queue.Loading)
            throw new PlaylistProblem("Wait for Up Next to finish loading.");
        if (queue.Items.Count == 0)
            throw new PlaylistProblem("Open something in the player, then try again.");

        var streams = queue.Items.Select(item => item.Path)
            .Where(path => JellyfinPlayback.IsStream(path) && !JellyfinPlayback.IsSong(path)).Distinct().ToList();
        var (titles, problems) = await JellyfinEntriesAsync(streams, jellyfin);
        var entries = new List<PlaylistEntry?>();
        var reasons = new string[queue.Items.Count];
        for (int i = 0; i < queue.Items.Count; i++)
            entries.Add(EntryOf(queue.Items[i], i, titles, problems, out reasons[i]));

        // One entry the core does not take would make it refuse all of them.
        await DropRefusedAsync(entries, reasons, library, i => entries[i]! with { Label = PlainLabel(entries[i]!, i) });
        await DropRefusedAsync(entries, reasons, library, _ => null);

        var kept = entries.OfType<PlaylistEntry>().ToList();
        var leftOut = Enumerable.Range(0, entries.Count).Where(i => entries[i] is null)
            .Select(i => new LeftOutItem(NameOf(queue.Items[i], i), reasons[i])).ToList();
        if (kept.Count == 0)
            throw new PlaylistProblem("Nothing in this queue can be saved. " + leftOut[0].Reason);
        if (kept.Count > MaxEntries)
            throw new PlaylistProblem("The queue has more than 10,000 items, too many for a playlist.");
        return new CapturedQueue(kept, leftOut, kept[0].Label);
    }

    private static PlaylistEntry? EntryOf(
        QueuedItem item, int index, IReadOnlyDictionary<string, PlaylistEntry> titles,
        IReadOnlyDictionary<string, string> problems, out string reason)
    {
        reason = Refused;
        if (JellyfinPlayback.IsStream(item.Path))
        {
            reason = JellyfinPlayback.IsSong(item.Path) ? JellyfinSong : problems.GetValueOrDefault(item.Path, JellyfinGone);
            return titles.GetValueOrDefault(item.Path);
        }
        if (YouTubeLink.Classify(item.Path, out var video) is YouTubeLinkKind.Video)
            return new PlaylistEntry(TitleOf(item) ?? $"YouTube video {index + 1}", new PlaylistSource.YouTube(video!.WatchUrl));
        string path = item.Path;
        if (path.Contains("://", StringComparison.Ordinal))
        {
            if (!Uri.TryCreate(path, UriKind.Absolute, out var address) || !address.IsFile)
            {
                reason = TemporaryAddress;
                return null;
            }
            path = address.LocalPath;
        }
        try
        {
            Utf8Text.RequireUnicode(path); // a Windows file name may be anything, and would then name another file
        }
        catch (System.Text.EncoderFallbackException)
        {
            return null;
        }
        string label = TitleOf(item) ?? Path.GetFileNameWithoutExtension(path);
        return new PlaylistEntry(label, new PlaylistSource.Local(path));
    }

    /// <summary>The title, unless it is only the address again.</summary>
    private static string? TitleOf(QueuedItem item) =>
        string.IsNullOrWhiteSpace(item.Title) || item.Title.Contains("://", StringComparison.Ordinal)
        || (item.Path.Contains("://", StringComparison.Ordinal) && item.Path.EndsWith(item.Title, StringComparison.Ordinal))
            ? null : item.Title;

    private static string PlainLabel(PlaylistEntry entry, int index) =>
        entry.Source is PlaylistSource.YouTube ? $"YouTube video {index + 1}" : $"Item {index + 1}";

    /// <summary>For the list of what is left out. An address may hold a password, so only its host is shown.</summary>
    private static string NameOf(QueuedItem item, int index) =>
        TitleOf(item) ?? (JellyfinPlayback.IsStream(item.Path) ? "Jellyfin title"
            : !item.Path.Contains("://", StringComparison.Ordinal) ? Path.GetFileName(item.Path)
            : Uri.TryCreate(item.Path, UriKind.Absolute, out var address) && address.Host.Length > 0
                ? $"Stream from {address.Host}" : $"Item {index + 1}");

    private static async Task DropRefusedAsync(
        List<PlaylistEntry?> entries, string[] reasons, IPlaylistLibrary library, Func<int, PlaylistEntry?> instead)
    {
        var places = Enumerable.Range(0, entries.Count).Where(i => entries[i] is not null).ToList();
        if (places.Count == 0)
            return;
        var asked = places.Select(i => entries[i]!).ToList();
        foreach (int refused in await Task.Run(() => library.RefusedEntries(asked)))
        {
            entries[places[refused]] = instead(places[refused]);
            reasons[places[refused]] = Refused;
        }
    }

    /// <returns>The entries, and for the others the reason when the core named one.</returns>
    private static async Task<(Dictionary<string, PlaylistEntry> Found, Dictionary<string, string> Problems)>
        JellyfinEntriesAsync(IReadOnlyList<string> streams, JellyfinService jellyfin)
    {
        var found = new Dictionary<string, PlaylistEntry>();
        var problems = new Dictionary<string, string>();
        string? failure = null;
        if (streams.Count == 0 || await AskAsync(streams) || streams.Count == 1)
            return (found, problems);
        if (jellyfin.AwaitsServer && failure is not null) // it would not answer for any of them
            return (found, streams.ToDictionary(stream => stream, _ => failure));
        foreach (string stream in streams) // the core answers for all or for none
            await AskAsync([stream]);
        return (found, problems);

        async Task<bool> AskAsync(IReadOnlyList<string> some)
        {
            try
            {
                var entries = await jellyfin.CapturePlaylistAsync(some);
                for (int i = 0; i < some.Count; i++)
                {
                    if (entries[i] is { } entry)
                        found[some[i]] = entry;
                    else
                        problems[some[i]] = JellyfinUncheckedSong;
                }
                return true;
            }
            catch (Exception e) when (e is JellyfinException or OperationCanceledException)
            {
                failure = e is JellyfinException ? e.Message : null;
                if (some.Count == 1 && e is JellyfinException { Kind: JellyfinFailureKind.Failed }
                    && e.Message != JellyfinRequests.Refused)
                    problems[some[0]] = e.Message; // a title of another account, for one
                return false;
            }
        }
    }
}
