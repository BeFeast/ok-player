using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Playlists;

/// <summary>Something could not be done with a playlist. The message is for the viewer.</summary>
public sealed class PlaylistProblem(string message) : Exception(message);

/// <summary>What the Playlists window calls things.</summary>
public static class PlaylistText
{
    public static string SourceName(PlaylistSource source) => source switch
    {
        PlaylistSource.YouTube => "YouTube",
        PlaylistSource.Jellyfin => "Jellyfin",
        _ => "This PC",
    };

    /// <summary>Where the entries come from, each source once, in the order they appear.</summary>
    public static IReadOnlyList<string> Sources(SavedPlaylist playlist) => playlist.Content is PlaylistContent.Snapshot copy
        ? [.. copy.Entries.Select(entry => SourceName(entry.Source)).Distinct()]
        : ["YouTube"];

    /// <summary>"Mixed · 12 items".</summary>
    public static string Caption(SavedPlaylist playlist)
    {
        if (playlist.Content is not PlaylistContent.Snapshot copy)
            return "YouTube \u00B7 Original";
        var sources = Sources(playlist);
        return $"{(sources.Count == 1 ? sources[0] : "Mixed")} \u00B7 {Items(copy.Entries.Count)}";
    }

    public static string Items(int count) => count == 1 ? "1 item" : $"{count} items";

    /// <summary>What is wrong with an entry, or an empty text.</summary>
    public static string StateName(EntryState state) => state switch
    {
        EntryState.Missing => "File not found",
        EntryState.DriveAway => "Drive not connected",
        _ => "",
    };

    /// <summary>The name, the kind of source and the entries count.</summary>
    public static bool Matches(SavedPlaylist playlist, string text)
    {
        return Has(playlist.Label) || Has(Caption(playlist))
            || (playlist.Content is PlaylistContent.Snapshot copy
                && copy.Entries.Any(entry => Has(entry.Label) || Has(SourceName(entry.Source))));

        bool Has(string value) => value.Contains(text, StringComparison.OrdinalIgnoreCase);
    }

    /// <summary>Whether reading the playlists again may end the problem.</summary>
    internal static bool ReloadHelps(Exception? error) =>
        error is PlaylistPreviewException or PlaylistLibraryException { Error: not PlaylistLibraryError.InvalidInput };

    /// <summary>Why something failed, or null for an error nobody expected.</summary>
    internal static string? Explain(Exception error) => error switch
    {
        PlaylistProblem => error.Message,
        PlaylistLibraryException { Error: PlaylistLibraryError.InvalidInput } =>
            "This name cannot be used. Choose one of up to 512 characters without an address in it.",
        PlaylistLibraryException { Error: PlaylistLibraryError.InvalidData } =>
            "The saved playlists could not be read. The file is damaged or from a newer OK Player. It was left unchanged.",
        PlaylistLibraryException { Error: PlaylistLibraryError.Missing } => "This playlist is no longer in your library.",
        PlaylistLibraryException => "The saved playlists cannot be used right now. Nothing was changed. Try again.",
        PlaylistPreviewException { Error: PlaylistPreviewError.InvalidInput } =>
            "This is not the link of a YouTube playlist. It looks like youtube.com/playlist?list=\u2026",
        PlaylistPreviewException { Error: PlaylistPreviewError.ResolverMissing } =>
            "YouTube playlists need yt-dlp, which is not available.",
        PlaylistPreviewException { Error: PlaylistPreviewError.PlaylistTooLong } =>
            "This playlist has more than 500 entries. Choose a shorter one.",
        PlaylistPreviewException => "Could not read this playlist. Check your connection, and that the playlist is public or unlisted.",
        OkpCoreException => $"Playlists need {OkpCore.LibraryFileName}, which is missing or does not work here. Reinstall OK Player.",
        ArgumentException => "This text cannot be saved.", // not valid Unicode
        _ => null,
    };
}
