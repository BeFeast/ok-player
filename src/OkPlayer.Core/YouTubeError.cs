using System;
using System.Collections.Generic;
using System.Linq;
using System.Text.RegularExpressions;

namespace OkPlayer.Core;

public enum YouTubeErrorKind
{
    ToolMissing,
    ToolBlocked,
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
/// user and never quotes yt-dlp: its stderr can carry cookies, signed addresses and local paths.
/// <see cref="LogDetail"/> is the redacted reason for the application log.</summary>
public sealed class YouTubeResolveException : Exception
{
    public YouTubeResolveException(YouTubeErrorKind kind, string? extractorText = null)
        : base(YouTubeErrors.Message(kind))
    {
        Kind = kind;
        LogDetail = YouTubeErrors.Redact(extractorText);
    }

    public YouTubeErrorKind Kind { get; }
    public string Title => YouTubeErrors.Title(Kind);
    public string LogDetail { get; }
}

/// <summary>Classifies yt-dlp failures and keeps private data out of messages and logs.</summary>
public static class YouTubeErrors
{
    private const int MaxDetailLength = 200;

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
            "premieres in", "no video formats found",
        }),
        (YouTubeErrorKind.Outdated, new[]
        {
            "nsig extraction failed", "unable to extract", "sabr", "http error 403", "requested format is not available",
            "update yt-dlp", "yt-dlp -u",
        }),
    };

    public static YouTubeResolveException FromStderr(string stderr)
    {
        string[] lines = stderr.Split('\n', StringSplitOptions.TrimEntries | StringSplitOptions.RemoveEmptyEntries);
        // Only yt-dlp's own verdict counts: a warning about age-restricted formats is not a sign-in gate.
        string[] errors = lines.Where(l => l.StartsWith("ERROR:", StringComparison.Ordinal)).ToArray();
        string verdict = string.Join('\n', errors.Length > 0 ? errors : lines);
        YouTubeErrorKind kind = Verdicts
            .Where(v => v.Needles.Any(n => verdict.Contains(n, StringComparison.OrdinalIgnoreCase)))
            .Select(v => (YouTubeErrorKind?)v.Kind)
            .FirstOrDefault() ?? YouTubeErrorKind.Failed;
        return new YouTubeResolveException(kind, errors.FirstOrDefault() ?? lines.FirstOrDefault());
    }

    public static string Title(YouTubeErrorKind kind) => kind switch
    {
        YouTubeErrorKind.ToolMissing => "yt-dlp is not installed",
        YouTubeErrorKind.ToolBlocked => "yt-dlp could not start",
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
            @"YouTube links need yt-dlp. Put yt-dlp.exe in %LOCALAPPDATA%\OkPlayer\tools or add it to PATH, then try again.",
        YouTubeErrorKind.ToolBlocked =>
            "Windows did not let yt-dlp run. Check that the file is complete and not blocked by security software.",
        YouTubeErrorKind.BotCheck =>
            "YouTube wants to confirm that this network is not a bot. Try again later.",
        YouTubeErrorKind.SignInRequired =>
            "YouTube plays this video only for a signed-in account. OK Player for Windows cannot sign in to YouTube yet.",
        YouTubeErrorKind.PrivateVideo => "The owner made this video private.",
        YouTubeErrorKind.Unavailable =>
            "The video was removed, has not started yet, or is not available in your region.",
        YouTubeErrorKind.Network => "Check the internet connection and try again.",
        YouTubeErrorKind.TimedOut => "yt-dlp took too long to answer. Check the internet connection and try again.",
        YouTubeErrorKind.Outdated => "This version of yt-dlp could not read the video. Update yt-dlp and try again.",
        YouTubeErrorKind.BadMetadata => "yt-dlp did not return a playable video. Update yt-dlp and try again.",
        _ => "yt-dlp could not open this video. Try again, or update yt-dlp.",
    };

    /// <summary>The first line of extractor text without anything private. Deliberately blunt: everything from
    /// a private header, an option or a local path to the end of the line is cut, because values may contain
    /// spaces; addresses, <c>key=value</c> pairs and long tokens are replaced.</summary>
    public static string Redact(string? text)
    {
        string line = (text ?? string.Empty).Split('\n', '\r')[0].Trim();
        if (line.StartsWith("ERROR:", StringComparison.Ordinal))
            line = line["ERROR:".Length..].Trim();
        line = Address.Replace(line, "[address]");
        Match tail = PrivateTail.Match(line);
        if (tail.Success)
            line = line[..tail.Index] + "[redacted]";
        line = string.Join(' ', line.Split(' ', StringSplitOptions.RemoveEmptyEntries).Select(RedactWord));
        return line.Length <= MaxDetailLength ? line : line[..MaxDetailLength] + "…";
    }

    /// <summary>Hide signed stream addresses in an engine log line; everything else stays readable.</summary>
    public static string RedactStreamAddresses(string text) => StreamAddress.Replace(text, "[stream address]");

    private static string RedactWord(string word)
        => word.Contains('=') || word.Contains('\\') || (word.Length >= 24 && word.Any(char.IsAsciiDigit)) ? "[redacted]" : word;

    private static readonly Regex Address = new(@"\b[a-z][a-z0-9+.\-]*://[^\s""'<>]+",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);

    private static readonly Regex PrivateTail = new(
        @"[""']?\b(?:set-cookie|cookie|(?:proxy-)?authorization|x-goog-[a-z\-]+|x-youtube-[a-z\-]+)[""']?\s*:"
        + @"|\b(?:bearer|basic)\s+\S"
        + @"|--[a-z]"
        + @"|[""'(]*(?:[a-z]:[\\/]|\\\\|~[\\/]|%[a-z]+%|(?<![^\s""'(=])/[a-z])",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);

    private static readonly Regex StreamAddress = new(
        @"edl://.*|https?://[^\s/]*googlevideo\.com\S*",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant | RegexOptions.Singleline);
}
