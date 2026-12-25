using System;
using System.Collections.Generic;
using System.Linq;
using System.Text.RegularExpressions;

namespace OkPlayer.Core;

public enum YouTubeErrorKind
{
    ToolMissing,
    ToolBlocked,
    RuntimeMissing,
    BotCheck,
    SignInRequired,
    PrivateVideo,
    Unavailable,
    Network,
    TimedOut,
    Outdated,
    BadMetadata,
    Failed,
}

/// <summary>Why a YouTube link could not be opened. <see cref="Exception.Message"/> is fixed wording for the
/// user and never quotes yt-dlp: its stderr names the video and can carry cookies, signed addresses and local
/// paths. The exception does not keep that text, so it cannot reach a log either.</summary>
public sealed class YouTubeResolveException : Exception
{
    public YouTubeResolveException(YouTubeErrorKind kind, YouTubeSignInOffer offer = YouTubeSignInOffer.Unavailable)
        : base(YouTubeErrors.Message(kind, offer)) => (Kind, Offer) = (kind, offer);

    public YouTubeErrorKind Kind { get; }

    /// <summary>What signing in to YouTube could do about it.</summary>
    public YouTubeSignInOffer Offer { get; }

    public string Title => YouTubeErrors.Title(Kind, Offer);
}

/// <summary>Classifies yt-dlp failures and keeps private data out of messages and logs.</summary>
public static class YouTubeErrors
{
    // Checked top to bottom: a private video also says "sign in", and yt-dlp appends its update advice to
    // many unrelated errors, so the specific verdicts come first.
    private static readonly (YouTubeErrorKind Kind, string[] Needles)[] Verdicts =
    {
        (YouTubeErrorKind.BotCheck, new[] { "not a bot", "http error 429", "too many requests" }),
        (YouTubeErrorKind.PrivateVideo, new[] { "private video", "video is private" }),
        (YouTubeErrorKind.SignInRequired, new[]
        {
            "confirm your age", "age-restricted", "age restricted", "need to log in", "login required",
            "log in to", "login to view", "logged-in", "members-only", "members only", "join this channel",
            "requires authentication", "authentication is required", "only available to registered users",
            "only available for registered users", "account cookies",
        }),
        (YouTubeErrorKind.Network, new[]
        {
            "getaddrinfo failed", "name resolution", "failed to resolve", "timed out", "connection refused",
            "connection reset", "connection aborted", "network is unreachable", "certificate verify failed",
            "unable to connect to proxy",
        }),
        (YouTubeErrorKind.Unavailable, new[]
        {
            "video unavailable", "video is unavailable", "video is not available", "not available in your country",
            "has been removed", "has been terminated", "no longer available", "this live event will begin",
            "premieres in",
        }),
        (YouTubeErrorKind.RuntimeMissing, new[]
        {
            "requested format is not available", "no video formats found",
        }),
        (YouTubeErrorKind.Outdated, new[]
        {
            "nsig extraction failed", "unable to extract", "sabr", "http error 403", "requested format is not available",
            "update yt-dlp", "yt-dlp -u", "no such option",
        }),
        (YouTubeErrorKind.Unavailable, new[] { "no video formats found" }),
    };

    /// <param name="hasRuntime">Whether yt-dlp had a JavaScript runtime. Without one it cannot unlock the
    /// formats of many videos, and missing formats then say nothing about the video or the yt-dlp version.</param>
    public static YouTubeResolveException FromStderr(string stderr, bool hasRuntime)
    {
        string[] lines = stderr.Split('\n', StringSplitOptions.TrimEntries | StringSplitOptions.RemoveEmptyEntries);
        // Only yt-dlp's own verdict counts: a warning about age-restricted formats is not a sign-in gate.
        string[] errors = lines.Where(l => l.StartsWith("ERROR:", StringComparison.Ordinal)).ToArray();
        string verdict = string.Join('\n', errors.Length > 0 ? errors : lines);
        YouTubeErrorKind kind = Verdicts
            .Where(v => !(hasRuntime && v.Kind == YouTubeErrorKind.RuntimeMissing))
            .Where(v => v.Needles.Any(n => verdict.Contains(n, StringComparison.OrdinalIgnoreCase)))
            .Select(v => (YouTubeErrorKind?)v.Kind)
            .FirstOrDefault() ?? YouTubeErrorKind.Failed;
        return new YouTubeResolveException(kind);
    }

    /// <summary>The title of a refusal that signing in has to do with.</summary>
    public static string Title(YouTubeErrorKind kind, YouTubeSignInOffer offer) => offer switch
    {
        YouTubeSignInOffer.Offered => "Sign in to YouTube to play this video",
        YouTubeSignInOffer.AlreadySignedIn => "YouTube refused your sign-in",
        _ => Title(kind),
    };

    /// <summary>The words of a refusal that signing in has to do with. The wording follows the shared core's.</summary>
    public static string Message(YouTubeErrorKind kind, YouTubeSignInOffer offer) => (offer, kind) switch
    {
        (YouTubeSignInOffer.Offered, YouTubeErrorKind.BotCheck) =>
            "YouTube asked OK Player to confirm it is not a bot. Sign in to YouTube in OK Player once to play this video. OK Player opens its own sign-in window and reads no browser of yours.",
        (YouTubeSignInOffer.Offered, _) =>
            "YouTube plays this video only for a signed-in account. Sign in to YouTube in OK Player to play it. OK Player opens its own sign-in window and reads no browser of yours.",
        (YouTubeSignInOffer.PrivateSession, YouTubeErrorKind.BotCheck) =>
            "YouTube asked OK Player to confirm it is not a bot. A private session does not use your YouTube sign-in; turn Private session off and try again.",
        (YouTubeSignInOffer.PrivateSession, _) =>
            "YouTube plays this video only for a signed-in account. A private session does not use your YouTube sign-in; turn Private session off and try again.",
        (YouTubeSignInOffer.AlreadySignedIn, _) =>
            "YouTube refused this video even with your sign-in. Try again later, or sign in again in Settings \u2192 Integration \u2192 YouTube.",
        _ => Message(kind),
    };

    /// <summary>What to tell the viewer. The private session the video was chosen in may be over by now.</summary>
    public static string Message(YouTubeResolveException refusal, bool privateSession) =>
        refusal.Offer != YouTubeSignInOffer.PrivateSession || privateSession ? refusal.Message
        : "YouTube asks for a sign-in to play this video. It was chosen in a private session, which does not use yours, also when it is over. Open the video again from its link or the YouTube window to use your sign-in.";

    public static string Title(YouTubeErrorKind kind) => kind switch
    {
        YouTubeErrorKind.ToolMissing => "yt-dlp is not installed",
        YouTubeErrorKind.ToolBlocked => "yt-dlp could not start",
        YouTubeErrorKind.RuntimeMissing => "Deno is not installed",
        YouTubeErrorKind.BotCheck => "YouTube asked for a bot check",
        YouTubeErrorKind.SignInRequired => "Sign-in required",
        YouTubeErrorKind.PrivateVideo => "Private video",
        YouTubeErrorKind.Unavailable => "Video unavailable",
        YouTubeErrorKind.Network => "Couldn't reach YouTube",
        YouTubeErrorKind.TimedOut => "YouTube lookup timed out",
        YouTubeErrorKind.Outdated => "Update yt-dlp",
        _ => "Couldn't open this YouTube video",
    };

    public static string Message(YouTubeErrorKind kind) => kind switch
    {
        YouTubeErrorKind.ToolMissing =>
            @"YouTube links need yt-dlp, and many videos also need Deno. Put yt-dlp.exe and deno.exe in %LOCALAPPDATA%\OkPlayer\tools or add them to PATH, then try again.",
        YouTubeErrorKind.ToolBlocked =>
            "Windows did not let yt-dlp run. Check that the file is complete and not blocked by security software.",
        YouTubeErrorKind.RuntimeMissing =>
            @"yt-dlp needs Deno, a JavaScript runtime, to read this YouTube video. Put deno.exe in %LOCALAPPDATA%\OkPlayer\tools or add it to PATH, then try again.",
        YouTubeErrorKind.BotCheck =>
            "YouTube wants to confirm that this network is not a bot. Try again later.",
        YouTubeErrorKind.SignInRequired =>
            "YouTube plays this video only for a signed-in account.",
        YouTubeErrorKind.PrivateVideo => "The owner made this video private.",
        YouTubeErrorKind.Unavailable =>
            "The video was removed, has not started yet, or is not available in your region.",
        YouTubeErrorKind.Network => "Check the internet connection and try again.",
        YouTubeErrorKind.TimedOut => "yt-dlp took too long to answer. Check the internet connection and try again.",
        YouTubeErrorKind.Outdated => "This version of yt-dlp could not read the video. Update yt-dlp and try again.",
        YouTubeErrorKind.BadMetadata => "yt-dlp did not return a playable video. Update yt-dlp and try again.",
        _ => "yt-dlp could not open this video. Try again, or update yt-dlp.",
    };

    /// <summary>What a failed open leaves in the application log: the kind of failure and nothing else. Any
    /// detail could name the video, also in a private session, or quote a signed address.</summary>
    public static string LogLine(Exception error)
        => "youtube open failed: " + (error is YouTubeResolveException known ? known.Kind.ToString() : error.GetType().Name);

    /// <summary>Hide signed stream addresses in an engine log line; everything else stays readable.</summary>
    public static string RedactStreamAddresses(string text) => StreamAddress.Replace(text, "[stream address]");

    private static readonly Regex StreamAddress = new(
        @"edl://.*|https?://[^\s/]*googlevideo\.com\S*",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant | RegexOptions.Singleline);
}
