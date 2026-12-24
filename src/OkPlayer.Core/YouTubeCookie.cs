using System;
using System.Collections.Generic;
using System.Linq;
using System.Text;

namespace OkPlayer.Core;

/// <summary>One cookie of the YouTube sign-in made in the player's own window. It is an account credential:
/// <see cref="ToString"/> never prints <see cref="Value"/>, so that formatting one into a message or a log
/// cannot copy it there.</summary>
/// <param name="Domain">As the store reports it: a leading dot covers subdomains.</param>
/// <param name="Expires">Unix seconds; null for a session cookie.</param>
public sealed record YouTubeCookie(
    string Name, string Value, string Domain, string Path, bool Secure, bool HttpOnly, long? Expires)
{
    public override string ToString() =>
        $"YouTubeCookie {{ Name = {Name}, Domain = {Domain}, Value = {(Value.Length == 0 ? "" : "<redacted>")} }}";
}

/// <summary>What the failure of an open may offer about the YouTube sign-in. The rule is the shared core's
/// (<c>okp_core::youtube_access::SignInOffer</c>).</summary>
public enum YouTubeSignInOffer
{
    /// <summary>Signing in would not help, or cannot be done here.</summary>
    Unavailable,

    /// <summary>A private session never uses the sign-in.</summary>
    PrivateSession,

    /// <summary>Not signed in yet: the viewer is offered to.</summary>
    Offered,

    /// <summary>The sign-in was used and YouTube still refused.</summary>
    AlreadySignedIn,
}

/// <summary>The rules of the YouTube sign-in, the same as in the shared core
/// (<c>okp_core::youtube_access</c>): which cookies belong to it, when it counts as live, and the cookies file
/// yt-dlp reads.</summary>
public static class YouTubeCookies
{
    /// <summary>The cookie domains a YouTube sign-in uses. Only these leave the sign-in window.</summary>
    private static readonly string[] AccountDomains = { "youtube.com", "google.com" };

    private const string HttpOnlyPrefix = "#HttpOnly_";

    internal static bool HostMatches(string host, string domain) =>
        host == domain || host.EndsWith("." + domain, StringComparison.Ordinal);

    private static string Host(string domain) => domain.Trim().TrimStart('.').TrimEnd('.').ToLowerInvariant();

    /// <summary>True for <c>youtube.com</c>, <c>google.com</c> and their subdomains.</summary>
    public static bool IsAccountDomain(string domain)
    {
        string host = Host(domain);
        return AccountDomains.Any(account => HostMatches(host, account));
    }

    /// <summary>Whether a request to this address may carry the cookie.</summary>
    public static bool BelongsTo(YouTubeCookie cookie, string host, string path)
    {
        string scope = cookie.Path.Length == 0 ? "/" : cookie.Path;
        return HostMatches(host, Host(cookie.Domain))
            && (path == scope || path.StartsWith(scope.EndsWith('/') ? scope : scope + "/", StringComparison.Ordinal));
    }

    private static bool FieldOk(string value) => value.IndexOfAny(new[] { '\t', '\n', '\r' }) < 0;

    /// <summary>Whether the cookie may be written to a cookies file at all.</summary>
    public static bool IsAccountCookie(YouTubeCookie cookie) =>
        IsAccountDomain(cookie.Domain) && cookie.Name.Length > 0
        && FieldOk(cookie.Name) && FieldOk(cookie.Value) && FieldOk(cookie.Domain) && FieldOk(cookie.Path);

    /// <summary>Whether the cookies hold a live YouTube sign-in. A consent or preferences cookie alone is none.</summary>
    /// <param name="now">Unix seconds.</param>
    public static bool HasSignIn(IEnumerable<YouTubeCookie> cookies, long now) => cookies.Any(cookie =>
        cookie.Name is "SAPISID" or "__Secure-3PAPISID" or "LOGIN_INFO"
        && IsAccountCookie(cookie) && cookie.Secure && cookie.Value.Length > 0
        && (cookie.Expires is not { } expires || (expires > 0 && expires > now))
        && HostMatches(Host(cookie.Domain), "youtube.com"));

    /// <summary>The Netscape cookies file <c>yt-dlp --cookies</c> reads, with the account cookies only.</summary>
    public static string NetscapeText(IEnumerable<YouTubeCookie> cookies)
    {
        var text = new StringBuilder("# Netscape HTTP Cookie File\n");
        foreach (YouTubeCookie cookie in cookies.Where(IsAccountCookie))
        {
            string domain = cookie.Domain.Trim();
            text.Append(cookie.HttpOnly ? HttpOnlyPrefix : "")
                .Append(domain).Append('\t')
                .Append(domain.StartsWith('.') ? "TRUE" : "FALSE").Append('\t')
                .Append(cookie.Path.Length == 0 ? "/" : cookie.Path).Append('\t')
                .Append(cookie.Secure ? "TRUE" : "FALSE").Append('\t')
                .Append(Math.Max(cookie.Expires ?? 0, 0)).Append('\t')
                .Append(cookie.Name).Append('\t')
                .Append(cookie.Value).Append('\n');
        }
        return text.ToString();
    }

    /// <summary>Read a Netscape cookies file back: yt-dlp rewrites it when it ends.</summary>
    public static IReadOnlyList<YouTubeCookie> ParseNetscape(string text)
    {
        var cookies = new List<YouTubeCookie>();
        foreach (string raw in text.Split('\n'))
        {
            string line = raw.TrimEnd('\r');
            bool httpOnly = line.StartsWith(HttpOnlyPrefix, StringComparison.Ordinal);
            if (httpOnly)
                line = line[HttpOnlyPrefix.Length..];
            else if (line.StartsWith('#') || line.Trim().Length == 0)
                continue;
            string[] fields = line.Split('\t');
            if (fields.Length != 7)
                continue;
            long? expires = long.TryParse(fields[4].Trim(), out long seconds) && seconds > 0 ? seconds : null;
            cookies.Add(new YouTubeCookie(
                fields[5], fields[6], fields[0], fields[2],
                fields[3].Equals("TRUE", StringComparison.OrdinalIgnoreCase), httpOnly, expires));
        }
        return cookies;
    }

    private static (string, string, string) Key(YouTubeCookie cookie) =>
        (cookie.Domain.TrimStart('.').ToLowerInvariant(), cookie.Path, cookie.Name);

    /// <summary>The account cookies yt-dlp changed or added during a lookup. They are written back, so that a
    /// rotation by YouTube does not leave the saved sign-in stale.</summary>
    public static IReadOnlyList<YouTubeCookie> Rotated(
        IReadOnlyList<YouTubeCookie> before, IReadOnlyList<YouTubeCookie> after)
    {
        var earlier = new Dictionary<(string, string, string), YouTubeCookie>();
        foreach (YouTubeCookie cookie in before)
            earlier[Key(cookie)] = cookie;
        return after.Where(IsAccountCookie).Where(cookie =>
            !earlier.TryGetValue(Key(cookie), out YouTubeCookie? previous)
            || previous.Value != cookie.Value || (previous.Expires ?? 0) != (cookie.Expires ?? 0)).ToList();
    }

    /// <summary>The saved cookies with the rotated ones in place of their earlier values. A cookie that somebody else
    /// changed since is newer and stays as it is.</summary>
    /// <param name="started">The cookies as the run that brings the rotated ones was given them.</param>
    public static IReadOnlyList<YouTubeCookie> Merge(
        IReadOnlyList<YouTubeCookie> saved, IReadOnlyList<YouTubeCookie> rotated, IReadOnlyList<YouTubeCookie> started)
    {
        var merged = saved.ToList();
        // A request of several answers can bring the same cookie more than once: the last one counts.
        foreach (YouTubeCookie cookie in rotated.Where(IsAccountCookie).GroupBy(Key).Select(same => same.Last()))
        {
            int at = merged.FindIndex(known => Key(known) == Key(cookie));
            string? now = at < 0 ? null : merged[at].Value;
            if (now != started.FirstOrDefault(known => Key(known) == Key(cookie))?.Value)
                continue;
            if (at < 0)
                merged.Add(cookie);
            else
                merged[at] = cookie;
        }
        return merged;
    }

    /// <summary>What a refused open says about signing in.</summary>
    /// <param name="canSignIn">The player has a sign-in window of its own.</param>
    /// <param name="ownTool">The yt-dlp that ran is the player's own copy. No other ever gets the cookies.</param>
    /// <param name="usedSignIn">The sign-in was used for this open.</param>
    public static YouTubeSignInOffer Offer(bool canSignIn, bool privateSession, bool ownTool, bool usedSignIn)
    {
        if (!canSignIn)
            return YouTubeSignInOffer.Unavailable;
        if (privateSession)
            return YouTubeSignInOffer.PrivateSession;
        if (usedSignIn)
            return YouTubeSignInOffer.AlreadySignedIn;
        return ownTool ? YouTubeSignInOffer.Offered : YouTubeSignInOffer.Unavailable;
    }
}
