using System.IO;
using OkPlayer.Core.Lyrics;

namespace OkPlayer.App.Services;

/// <summary>The lyrics of this app: where answers of LRCLIB are kept, and the version it names itself with. What is
/// looked up, and when, is decided by <see cref="LyricsSession"/>.</summary>
public static class LyricsService
{
    public static LyricsSession CreateSession() => new(
        Path.Combine(Path.GetTempPath(), "OkPlayer", "lyrics"),
        typeof(LyricsService).Assembly.GetName().Version?.ToString() ?? "0");
}
