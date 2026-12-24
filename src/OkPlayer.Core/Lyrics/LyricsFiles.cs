using System;
using System.IO;
using System.Text;

namespace OkPlayer.Core.Lyrics;

/// <summary>The lyrics on this PC: an .lrc file next to the song, then an answer of LRCLIB kept from before.</summary>
/// <param name="cacheFolder">Where the answers are kept.</param>
internal sealed class LyricsFiles(string cacheFolder)
{
    private const long MaxBytes = 1024 * 1024;
    private const string InstrumentalMark = "[okplayer:instrumental]";

    /// <summary>Never asks the network and never throws.</summary>
    public LyricsResult Find(LyricsTrack track) => NextTo(track) ?? Kept(track) ?? LyricsResult.Missing;

    private static LyricsResult? NextTo(LyricsTrack track)
    {
        if (track.IsStream)
            return null;
        try
        {
            string? folder = Path.GetDirectoryName(track.Path);
            if (string.IsNullOrEmpty(folder))
                return null;
            string lrc = Path.Combine(folder, Path.GetFileNameWithoutExtension(track.Path) + ".lrc");
            return File.Exists(lrc) ? LyricsResult.FromText(Read(lrc), LyricsOrigin.File) ?? LyricsResult.Invalid : null;
        }
        catch (Exception)
        {
            return LyricsResult.Invalid; // locked, on a share that went away, not text
        }
    }

    private LyricsResult? Kept(LyricsTrack track)
    {
        try
        {
            if (track.CacheKey is not { } key || !File.Exists(PathOf(key)))
                return null;
            string text = Read(PathOf(key));
            return text == InstrumentalMark
                ? LyricsResult.Instrumental(LyricsOrigin.Cache)
                : LyricsResult.FromText(text, LyricsOrigin.Cache);
        }
        catch (Exception)
        {
            return null; // as if it was never kept
        }
    }

    /// <summary>Keep an answer with lyrics, or that the song has none to sing. Best effort.</summary>
    public void Keep(LyricsTrack track, LyricsResult result)
    {
        string? text = result.State == LyricsState.Instrumental ? InstrumentalMark : result.Text;
        if (track.CacheKey is not { } key || text is null)
            return;
        string part = PathOf(key) + "." + Guid.NewGuid().ToString("N") + ".part";
        try
        {
            Directory.CreateDirectory(cacheFolder);
            File.WriteAllText(part, text);
            File.Move(part, PathOf(key), overwrite: true);
        }
        catch (Exception)
        {
            try { File.Delete(part); } catch (Exception) { /* a leftover in the temporary folder */ }
        }
    }

    private string PathOf(string key) => Path.Combine(cacheFolder, key + ".lrc");

    private static string Read(string path)
    {
        using var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        if (file.Length > MaxBytes)
            throw new InvalidDataException("Too large for lyrics.");
        using var reader = new StreamReader(file, new UTF8Encoding(false, throwOnInvalidBytes: true));
        return reader.ReadToEnd();
    }
}
