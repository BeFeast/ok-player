using System;

namespace OkPlayer.Core;

/// <summary>What an address typed, pasted or dropped into the player means for YouTube playback.</summary>
public enum YouTubeLinkKind
{
    /// <summary>Not a YouTube address: the engine opens it as before.</summary>
    NotYouTube,

    /// <summary>One YouTube video.</summary>
    Video,

    /// <summary>A YouTube address that is not one unambiguous video (a playlist, a channel, a malformed or
    /// unsafe link). It must reach neither yt-dlp nor the engine.</summary>
    Refused,
}

/// <summary>A recognized YouTube video link. Only the 11-character video id survives from the user's text:
/// <see cref="WatchUrl"/> is rebuilt from it, so tracking parameters are dropped and nothing the user pasted
/// can reach a yt-dlp command line.</summary>
public sealed record YouTubeLink
{
    private const int VideoIdLength = 11;

    // Never valid unescaped in a web address. The legal punctuation ' ( ) ! * $ ; stays allowed: channel names
    // carry it in parameters that are dropped anyway, and in the id itself it is refused.
    private const string UnsafeCharacters = "\"`<>|{}[]^\\";

    private YouTubeLink(string videoId, bool accountVideo) => (VideoId, AccountVideo) = (videoId, accountVideo);

    public string VideoId { get; }

    /// <summary>Whether the address as the viewer gave it may be opened with their YouTube sign-in. The rule is
    /// the shared core's (<c>okp_core::youtube_access::is_account_video</c>): an ordinary <c>https</c> link on
    /// one of the five playback hosts. A privacy embed, a plain <c>http</c> link, another subdomain or a port
    /// cannot, although the same video is played.</summary>
    public bool AccountVideo { get; }

    public string WatchUrl => "https://www.youtube.com/watch?v=" + VideoId;

    /// <summary>Classify <paramref name="text"/>; <paramref name="link"/> is set only for
    /// <see cref="YouTubeLinkKind.Video"/>.</summary>
    public static YouTubeLinkKind Classify(string? text, out YouTubeLink? link)
    {
        link = null;
        string raw = text?.Trim() ?? string.Empty;
        if (!Uri.TryCreate(raw, UriKind.Absolute, out Uri? uri) || !IsYouTubeHost(uri.Host))
            return YouTubeLinkKind.NotYouTube;
        // Judge the text itself, not Uri's normalized copy, which already unescapes and folds separators.
        if (!IsSafeWebAddress(raw, uri) || VideoIdOf(raw, uri) is not { } id)
            return YouTubeLinkKind.Refused;
        link = new YouTubeLink(id, IsAccountAddress(raw));
        return YouTubeLinkKind.Video;
    }

    /// <summary>The text of a dropped link. <see cref="Uri.ToString"/> unescapes it, and a space or a quote from
    /// another parameter would then make a good YouTube link look unsafe.</summary>
    public static string DroppedAddress(Uri uri)
        => uri.IsAbsoluteUri && IsYouTubeHost(uri.Host) ? uri.AbsoluteUri : uri.ToString();

    private static readonly string[] AccountHosts =
        { "youtube.com", "www.youtube.com", "m.youtube.com", "music.youtube.com", "youtu.be" };

    // Judged on the text itself: Uri drops a default port and a trailing dot, and both rule an address out.
    private static bool IsAccountAddress(string raw)
    {
        const string scheme = "https://";
        if (!raw.StartsWith(scheme, StringComparison.OrdinalIgnoreCase) || raw.Contains('\\') || raw.Contains('\0'))
            return false;
        string rest = raw[scheme.Length..];
        int end = rest.IndexOfAny(new[] { '/', '?', '#' });
        string authority = end < 0 ? rest : rest[..end];
        foreach (string host in AccountHosts)
            if (authority.Equals(host, StringComparison.OrdinalIgnoreCase))
                return true;
        return false;
    }

    private static bool IsYouTubeHost(string host)
    {
        host = host.TrimEnd('.');
        foreach (string domain in new[] { "youtube.com", "youtu.be", "youtube-nocookie.com" })
            if (host.Equals(domain, StringComparison.OrdinalIgnoreCase)
                || host.EndsWith("." + domain, StringComparison.OrdinalIgnoreCase)) // a real label boundary
                return true;
        return false;
    }

    private static bool IsSafeWebAddress(string raw, Uri uri)
    {
        if (uri.Scheme != Uri.UriSchemeHttp && uri.Scheme != Uri.UriSchemeHttps)
            return false;
        if (!uri.IsDefaultPort || uri.UserInfo.Length > 0)
            return false;
        foreach (char c in raw)
            if (char.IsControl(c) || char.IsWhiteSpace(c) || UnsafeCharacters.Contains(c))
                return false;
        return true;
    }

    private static string? VideoIdOf(string raw, Uri uri)
    {
        string page = raw.Split('#', 2)[0];
        string[] parts = page.Split('?', 2);
        string? queryId = null;
        if (parts.Length == 2)
        {
            foreach (string pair in parts[1].Split('&'))
            {
                string[] entry = pair.Split('=', 2);
                if (entry[0].Contains('%'))
                    return null; // an encoded key could be a second spelling of "v"
                if (entry[0] != "v")
                    continue;
                if (queryId is not null)
                    return null; // two ids: ambiguous
                queryId = entry.Length == 2 ? entry[1] : string.Empty;
            }
        }

        string afterScheme = parts[0][(parts[0].IndexOf("://", StringComparison.Ordinal) + 3)..];
        string[] segments = afterScheme.Split('/', StringSplitOptions.RemoveEmptyEntries)[1..];
        string? id = uri.Host.TrimEnd('.').EndsWith("youtu.be", StringComparison.OrdinalIgnoreCase)
            ? segments is [var shortId] ? shortId : null
            : segments switch
            {
                ["watch"] => queryId,
                ["shorts" or "live" or "embed" or "v", var pathId] => pathId,
                _ => null,
            };
        return id is not null && IsVideoId(id) ? id : null;
    }

    private static bool IsVideoId(string value)
    {
        if (value.Length != VideoIdLength)
            return false;
        foreach (char c in value)
            if (!char.IsAsciiLetterOrDigit(c) && c is not ('-' or '_'))
                return false;
        return true;
    }
}
