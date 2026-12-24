using System;
using System.Security.Cryptography;
using System.Text;

namespace OkPlayer.Core.Lyrics;

/// <summary>The song lyrics are wanted for: its file, and the tags a lookup online would send. Only real tags count.
/// A file name is never sent in place of a missing title, as on Linux and macOS.</summary>
public sealed record LyricsTrack
{
    public LyricsTrack(string path, string? title, string? artist, string? album, double durationSeconds)
    {
        Path = path;
        Title = Clean(title);
        Artist = Clean(artist);
        Album = Clean(album);
        Seconds = double.IsFinite(durationSeconds) && durationSeconds is > 0 and < int.MaxValue
            ? (int)Math.Round(durationSeconds) : 0;
    }

    public string Path { get; }
    public string? Title { get; }
    public string? Artist { get; }
    public string? Album { get; }

    /// <summary>The length in whole seconds, 0 when it is not known.</summary>
    public int Seconds { get; }

    /// <summary>LRCLIB can be asked about it: a title is enough.</summary>
    public bool CanLookUp => Title is not null;

    public bool IsStream => Path.Contains("://", StringComparison.Ordinal);

    /// <summary>A file is one song, whatever tags arrive late. A stream goes from song to song under one address, so
    /// there other tags are another song.</summary>
    public bool IsSameSong(LyricsTrack other)
        => Path == other.Path && (!IsStream || (Title == other.Title && Artist == other.Artist));

    /// <summary>What an earlier answer is kept under on this PC. Null without a title.</summary>
    internal string? CacheKey
    {
        get
        {
            if (Title is null)
                return null;
            string raw = $"{Artist}|{Title}|{Album}|{Seconds}".ToLowerInvariant();
            return Convert.ToHexString(SHA1.HashData(Encoding.UTF8.GetBytes(raw)))[..16].ToLowerInvariant();
        }
    }

    private static string? Clean(string? tag) => string.IsNullOrWhiteSpace(tag) ? null : tag.Trim();
}
