namespace OkPlayer.App;

/// <summary>Resolve the current Up Next image again after a tab, privacy or artwork change.</summary>
internal static class UpNextPoster
{
    public static T? Select<T>(bool privateSession, string? currentPath, Func<string, T?> recentPoster,
        string? audioArtPath, T? audioArt) where T : class
    {
        if (privateSession || currentPath is null) return null;
        return recentPoster(currentPath) ?? (audioArtPath == currentPath ? audioArt : null);
    }
}
