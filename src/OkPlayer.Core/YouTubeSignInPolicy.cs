using System;
using System.Linq;

namespace OkPlayer.Core;

/// <summary>Where an address asked for in the sign-in window goes.</summary>
public enum YouTubeSignInRoute
{
    /// <summary>It belongs to the sign-in and loads in the window.</summary>
    Window,

    /// <summary>An ordinary web page that is not part of the sign-in: the viewer's own browser opens it.</summary>
    Browser,

    /// <summary>Nothing opens it.</summary>
    Refused,
}

/// <summary>What the YouTube sign-in window may load. The window exists for one thing, so it reaches only the
/// Google and YouTube addresses a sign-in needs.</summary>
public static class YouTubeSignInPolicy
{
    /// <summary>Google's sign-in for YouTube, which ends on YouTube itself.</summary>
    public const string Start =
        "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2F";

    /// <summary>The page shown for a cookie lookup of YouTube.</summary>
    public const string YouTubeOrigin = "https://www.youtube.com/";

    /// <summary>The page shown for a cookie lookup of the Google account.</summary>
    public const string GoogleOrigin = "https://accounts.google.com/";

    // The pages of a sign-in: the account forms, the hand-over to YouTube, and the consent pages before it.
    private static readonly string[] Pages =
    {
        "accounts.google.com", "accounts.youtube.com", "gds.google.com", "consent.google.com", "consent.youtube.com",
        "www.youtube.com", "m.youtube.com", "youtube.com",
    };

    // Frames inside those pages, the "not a robot" check among them.
    private static readonly string[] FrameDomains = { "google.com", "youtube.com" };

    // Scripts, styles, fonts and pictures of those pages.
    private static readonly string[] ResourceDomains =
    {
        "google.com", "youtube.com", "gstatic.com", "googleusercontent.com", "googleapis.com", "ytimg.com", "ggpht.com",
    };

    /// <summary>Where a page the window is asked to show goes.</summary>
    public static YouTubeSignInRoute Page(string? address)
    {
        if (IsBlank(address))
            return YouTubeSignInRoute.Window;
        if (SecureHost(address) is { } host && Pages.Contains(host))
            return YouTubeSignInRoute.Window;
        return IsWebPage(address) ? YouTubeSignInRoute.Browser : YouTubeSignInRoute.Refused;
    }

    /// <summary>Whether a frame inside a page may load. A refused one opens nowhere.</summary>
    public static bool Frame(string? address) =>
        IsBlank(address) || address == "about:srcdoc"
        || (SecureHost(address) is { } host && FrameDomains.Any(domain => YouTubeCookies.HostMatches(host, domain)));

    /// <summary>Whether a page may fetch this.</summary>
    public static bool Resource(string? address)
    {
        if (address is null)
            return false;
        if (address.StartsWith("data:", StringComparison.OrdinalIgnoreCase)
            || address.StartsWith("blob:https://", StringComparison.OrdinalIgnoreCase)
            || address.StartsWith("about:", StringComparison.OrdinalIgnoreCase))
            return true;
        return SecureHost(address) is { } host && ResourceDomains.Any(domain => YouTubeCookies.HostMatches(host, domain));
    }

    /// <summary>Whether the window has arrived on YouTube, where a finished sign-in shows in the cookies.</summary>
    public static bool IsYouTubePage(string? address) =>
        SecureHost(address) is "www.youtube.com" or "m.youtube.com" or "youtube.com";

    private static bool IsBlank(string? address) => address == "about:blank";

    /// <summary>The host of an ordinary https address: no user name, no port of its own.</summary>
    private static string? SecureHost(string? address)
    {
        if (address is null || address.Contains('\\') || address.Any(char.IsControl)
            || !Uri.TryCreate(address, UriKind.Absolute, out Uri? uri))
            return null;
        return uri.Scheme == Uri.UriSchemeHttps && uri.UserInfo.Length == 0 && uri.IsDefaultPort
            ? uri.IdnHost.TrimEnd('.').ToLowerInvariant()
            : null;
    }

    private static bool IsWebPage(string? address) =>
        address is not null && !address.Contains('\\') && !address.Any(char.IsControl)
        && Uri.TryCreate(address, UriKind.Absolute, out Uri? uri)
        && (uri.Scheme == Uri.UriSchemeHttps || uri.Scheme == Uri.UriSchemeHttp)
        && uri.UserInfo.Length == 0 && uri.Host.Length > 0;
}
