using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Core.Playlists;

/// <param name="Path">What the player opens.</param>
/// <param name="Jellyfin">The title on the server, or null when it is not from Jellyfin.</param>
public sealed record PlaylistItem(string Path, string Title, Guid? Jellyfin = null);

/// <summary>A saved playlist as a queue: what can be opened now, in the saved order.</summary>
/// <param name="Start">The place of the first one to play.</param>
/// <param name="Jellyfin">Set when it has titles from Jellyfin; see
/// <see cref="JellyfinService.ActivatePlaylistAsync"/>.</param>
/// <param name="Notice">What had to be left out, for the viewer, or null.</param>
public sealed record PlaylistToPlay(
    string Label, IReadOnlyList<PlaylistItem> Items, int Start, JellyfinPlaylist? Jellyfin, string? Notice)
{
    public PlaylistItem First => Items[Start];

    public Playlist ToPlaylist() => new(Items.Select(item => item.Path), First.Path, sort: false);

    /// <param name="states">Of the entries, from <see cref="PlaylistFiles"/>.</param>
    /// <param name="jellyfin">A location for each Jellyfin entry, or null when there is none for any.</param>
    /// <param name="jellyfinProblem">Why there is none.</param>
    /// <param name="start">The entry the viewer chose. Null plays from the top.</param>
    /// <exception cref="PlaylistProblem">The chosen entry, or every one, cannot be opened.</exception>
    internal static PlaylistToPlay Of(string label, IReadOnlyList<PlaylistEntry> entries, IReadOnlyList<EntryState> states,
        JellyfinPlaylist? jellyfin, string? jellyfinProblem, int? start)
    {
        // The queue finds its place by the path, so an entry that is in the playlist twice would send it back to the
        // first one for ever.
        var places = new Dictionary<string, int>(MediaPathComparer.Instance);
        var items = new List<PlaylistItem>();
        int stream = 0, files = 0, titles = 0, first = 0;
        for (int i = 0; i < entries.Count; i++)
        {
            string? path = entries[i].Source switch
            {
                PlaylistSource.Local file => states[i] == EntryState.Present ? file.Path : null,
                PlaylistSource.YouTube video => video.Url,
                _ => jellyfin?.Streams[stream++] is { } given && !JellyfinPlaylist.IsUnavailable(given) ? given : null,
            };
            if (path is null)
            {
                if (i == start)
                    throw new PlaylistProblem($"\u201C{entries[i].Label}\u201D cannot be opened. "
                        + (entries[i].Source is PlaylistSource.Local ? Why(states[i]) : jellyfinProblem ?? TitleGone));
                if (entries[i].Source is PlaylistSource.Local)
                    files++;
                else
                    titles++;
                continue;
            }
            if (!places.TryGetValue(path, out int place))
            {
                places[path] = place = items.Count;
                items.Add(new PlaylistItem(path, entries[i].Label, (entries[i].Source as PlaylistSource.Jellyfin)?.Item));
            }
            if (i == start)
                first = place;
        }

        if (items.Count == 0)
            throw new PlaylistProblem(files > 0
                ? "Nothing in this playlist can be opened now. Its drive may be away, or the files were moved."
                : jellyfinProblem ?? "Nothing in this playlist can be opened now.");
        string notice = string.Join(" ", new[]
        {
            files > 0 ? $"Skipped {Files(files)} that cannot be found now." : null,
            titles > 0 ? $"Skipped {Titles(titles)} from Jellyfin. {jellyfinProblem ?? TitleGone}" : null,
        }.OfType<string>());
        return new PlaylistToPlay(label, items, first, jellyfin, notice.Length > 0 ? notice : null);
    }

    private const string TitleGone = "The server does not offer it any more.";

    private static string Why(EntryState state) => state == EntryState.DriveAway
        ? "Its drive or network share is not connected." : "The file was moved or deleted.";

    private static string Files(int count) => count == 1 ? "1 file" : $"{count} files";

    private static string Titles(int count) => count == 1 ? "1 title" : $"{count} titles";
}
