using System;
using System.Collections.Generic;
using System.Globalization;
using System.Linq;
using System.Text;
using System.Text.Json;

namespace OkPlayer.Core;

/// <summary>One section of a video. A missing title stays null.</summary>
public sealed record YouTubeChapter(double Start, string? Title);

/// <summary>A resolved YouTube video: the stream addresses for the engine and the public facts of its page.
/// The stream addresses are signed, so they must never be shown, copied or stored.</summary>
public sealed record YouTubeVideo
{
    public required string WatchUrl { get; init; }

    /// <summary>The video stream, the combined stream, or the audio stream of an audio-only video.</summary>
    public required string MediaUrl { get; init; }

    /// <summary>The separate audio stream, when the video stream has no sound.</summary>
    public string? AudioUrl { get; init; }

    public string? UserAgent { get; init; }
    public string? Referrer { get; init; }
    public string? Title { get; init; }
    public string? Channel { get; init; }
    public string? Description { get; init; }
    public DateOnly? Published { get; init; }
    public double? Duration { get; init; }
    public bool IsLive { get; init; }

    /// <summary>YouTube gave another video than the one asked for, such as the trailer of a paid film.</summary>
    public bool IsSubstitute { get; init; }

    /// <summary>A place in it means something the next time.</summary>
    public bool CanResume => !IsLive && !IsSubstitute;

    public long? Views { get; init; }
    public long? Likes { get; init; }
    public string? ThumbnailUrl { get; init; }
    public IReadOnlyList<YouTubeChapter> Chapters { get; init; } = Array.Empty<YouTubeChapter>();

    // The records' generated ToString would print the signed addresses into any log line.
    public override string ToString() => WatchUrl;
}

/// <summary>Reads the JSON of <c>yt-dlp --dump-single-json</c>. Optional fields may be missing or have an
/// unexpected type; only a playable stream is required.</summary>
public static class YouTubeMetadata
{
    private const int MaxLabelLength = 300;
    private const double MaxDuration = 366 * 24 * 3600; // a longer one is not real, and would overflow a TimeSpan
    private const int MaxDescriptionLength = 5000; // YouTube's own limit

    private static readonly HashSet<string> NonMediaExtensions = new(StringComparer.OrdinalIgnoreCase)
    {
        "mhtml", "html", "htm", "jpg", "jpeg", "png", "webp", "gif", "svg", "vtt", "srt", "json",
    };

    /// <exception cref="YouTubeResolveException">The text is not JSON or has no playable stream.</exception>
    public static YouTubeVideo Parse(string json, YouTubeLink link)
    {
        try
        {
            using JsonDocument document = JsonDocument.Parse(json);
            return Read(Entry(document.RootElement), link);
        }
        catch (Exception ex) when (ex is JsonException or InvalidOperationException)
        {
            throw new YouTubeResolveException(YouTubeErrorKind.BadMetadata);
        }
    }

    private static JsonElement Entry(JsonElement root)
        => Items(root, "entries").Cast<JsonElement?>().FirstOrDefault() ?? root;

    private static YouTubeVideo Read(JsonElement entry, YouTubeLink link)
    {
        Streams streams = PickStreams(entry)
            ?? throw new YouTubeResolveException(YouTubeErrorKind.BadMetadata);
        bool live = Bool(entry, "is_live") || Text(entry, "live_status") == "is_live";
        var video = new YouTubeVideo
        {
            WatchUrl = link.WatchUrl,
            MediaUrl = streams.Media,
            AudioUrl = streams.Audio,
            UserAgent = Header(streams.Source, "User-Agent") ?? Header(entry, "User-Agent"),
            Referrer = Header(streams.Source, "Referer") ?? Header(entry, "Referer"),
            Title = Label(Text(entry, "title")),
            Duration = !live && Number(entry, "duration") is double d and > 0 and <= MaxDuration ? d : null,
            IsLive = live,
        };
        // yt-dlp may answer with another video (a trailer in place of a paid film). It plays, but its page
        // facts must not be shown under the link the user opened.
        if (Text(entry, "id") is { } id && id != link.VideoId)
            return video with { IsSubstitute = true };
        return video with
        {
            Channel = Label(Text(entry, "channel")) ?? Label(Text(entry, "uploader")),
            Description = Description(Text(entry, "description")),
            Published = Date(Text(entry, "upload_date")) ?? Date(Text(entry, "release_date")),
            Views = Count(entry, "view_count"),
            Likes = Count(entry, "like_count"),
            ThumbnailUrl = WebAddress(Text(entry, "thumbnail")),
            Chapters = live ? Array.Empty<YouTubeChapter>() : ReadChapters(entry),
        };
    }

    private sealed record Streams(string Media, string? Audio, JsonElement Source);

    private static Streams? PickStreams(JsonElement entry)
    {
        List<JsonElement> requested = Items(entry, "requested_formats").Where(IsPlayable).ToList();
        if (requested.Count == 0)
            return IsPlayable(entry) ? new Streams(StreamAddress(entry)!, null, entry) : null;

        JsonElement? video = requested.Cast<JsonElement?>().FirstOrDefault(f => HasCodec(f!.Value, "vcodec"));
        JsonElement? audio = requested.Cast<JsonElement?>()
            .FirstOrDefault(f => !HasCodec(f!.Value, "vcodec") && HasCodec(f.Value, "acodec"));
        if (video is not { } v)
            return audio is { } only ? new Streams(StreamAddress(only)!, null, only) : null;

        // The engine sends one User-Agent for both streams, and YouTube refuses a stream bound to another
        // client's agent (the video would play silently). Prefer an audio stream of the video's own client.
        string? agent = Header(v, "User-Agent");
        if (audio is { } a && agent is not null && Header(a, "User-Agent") != agent)
        {
            audio = Items(entry, "formats")
                .Where(f => IsPlayable(f) && !HasCodec(f, "vcodec") && HasCodec(f, "acodec")
                            && Header(f, "User-Agent") == agent)
                .OrderByDescending(f => Number(f, "abr") ?? Number(f, "tbr") ?? 0)
                .Cast<JsonElement?>().FirstOrDefault() ?? audio;
        }
        return new Streams(StreamAddress(v)!, audio is { } sound ? StreamAddress(sound) : null, v);
    }

    private static bool IsPlayable(JsonElement format)
        => StreamAddress(format) is not null
           && !(Text(format, "ext") is { } ext && NonMediaExtensions.Contains(ext))
           && (HasCodec(format, "vcodec") || HasCodec(format, "acodec"));

    // yt-dlp omits the codecs of some combined streams: absent means present, only "none" means none.
    private static bool HasCodec(JsonElement format, string name)
        => !string.Equals(Text(format, name), "none", StringComparison.OrdinalIgnoreCase);

    private static string? StreamAddress(JsonElement format) => WebAddress(Text(format, "url"));

    private static string? WebAddress(string? value)
        => value is not null && !value.Any(c => char.IsWhiteSpace(c) || char.IsControl(c))
           && Uri.TryCreate(value, UriKind.Absolute, out Uri? uri)
           && (uri.Scheme == Uri.UriSchemeHttp || uri.Scheme == Uri.UriSchemeHttps)
            ? value : null;

    private static IReadOnlyList<YouTubeChapter> ReadChapters(JsonElement entry)
        => Items(entry, "chapters")
            .Select(c => (Start: Number(c, "start_time"), Title: Label(Text(c, "title"))))
            .Where(c => c.Start is >= 0)
            .OrderBy(c => c.Start)
            .DistinctBy(c => c.Start)
            .Select(c => new YouTubeChapter(c.Start!.Value, c.Title))
            .ToArray();

    // ---- lenient field access ----

    private static JsonElement? Field(JsonElement owner, string name)
        => owner.ValueKind == JsonValueKind.Object && owner.TryGetProperty(name, out JsonElement value) ? value : null;

    private static IEnumerable<JsonElement> Items(JsonElement owner, string name)
        => Field(owner, name) is { ValueKind: JsonValueKind.Array } array
            ? array.EnumerateArray().Where(i => i.ValueKind == JsonValueKind.Object)
            : Enumerable.Empty<JsonElement>();

    private static string? Text(JsonElement owner, string name)
    {
        if (Field(owner, name) is not { ValueKind: JsonValueKind.String } value)
            return null;
        try { return value.GetString()?.Trim() is { Length: > 0 } text ? text : null; }
        catch (InvalidOperationException) { return null; } // half of a surrogate pair, e.g. a title cut inside an emoji
    }

    private static double? Number(JsonElement owner, string name)
        => Field(owner, name) is { ValueKind: JsonValueKind.Number } value && value.TryGetDouble(out double number)
           && double.IsFinite(number) ? number : null;

    private static long? Count(JsonElement owner, string name)
        => Field(owner, name) is { ValueKind: JsonValueKind.Number } value && value.TryGetInt64(out long number)
           && number >= 0 ? number : null;

    private static bool Bool(JsonElement owner, string name)
        => Field(owner, name) is { ValueKind: JsonValueKind.True };

    private static string? Header(JsonElement owner, string name)
        => Field(owner, "http_headers") is { } headers && Text(headers, name) is { } value && !value.Any(char.IsControl)
            ? value : null;

    private static string? Label(string? text)
    {
        if (text is null)
            return null;
        string line = string.Join(' ', new string(text.Select(c => char.IsControl(c) ? ' ' : c).ToArray())
            .Split(' ', StringSplitOptions.RemoveEmptyEntries));
        return line.Length == 0 ? null : Cut(line, MaxLabelLength);
    }

    private static string? Description(string? text)
    {
        if (text is null)
            return null;
        string plain = new string(text.ReplaceLineEndings("\n").Where(c => c == '\n' || !char.IsControl(c)).ToArray()).Trim();
        return plain.Length == 0 ? null : Cut(plain, MaxDescriptionLength);
    }

    private static string Cut(string text, int limit)
    {
        if (text.Length <= limit)
            return text;
        return text[..(char.IsHighSurrogate(text[limit - 1]) ? limit - 1 : limit)];
    }

    private static DateOnly? Date(string? text)
        => DateOnly.TryParseExact(text, "yyyyMMdd", CultureInfo.InvariantCulture, DateTimeStyles.None, out DateOnly date)
            ? date : null;
}

/// <summary>Builds the libmpv command that plays a resolved video.</summary>
public static class YouTubeLoad
{
    /// <summary>A <c>loadfile</c> with file-local options, so the title, headers and chapters of this video
    /// cannot carry over to the next file.</summary>
    public static string[] Command(YouTubeVideo video)
    {
        var options = new List<(string Name, string Value)>
        {
            // Always set: without it the engine would show the signed address as the title.
            ("force-media-title", video.Title ?? "YouTube"),
        };
        if (video.UserAgent is { } agent) options.Add(("user-agent", agent));
        if (video.Referrer is { } referrer) options.Add(("referrer", referrer));
        if (ChapterFile(video) is { } chapters) options.Add(("chapters-file", "memory://" + chapters));

        string target = video.MediaUrl;
        if (video.AudioUrl is { } audio)
        {
            // Two streams on one timeline demuxer: with audio-file the video cache can be full while the
            // separate audio stalls. A live manifest has no fixed length for EDL to use.
            if (video.IsLive)
                options.Add(("audio-file", audio));
            else
                target = $"edl://!no_clip;!no_chapters;{Quote(video.MediaUrl)};!new_stream;!no_clip;!no_chapters;{Quote(audio)}";
        }
        return new[]
        {
            "loadfile", target, "replace", "-1",
            string.Join(',', options.Select(o => $"{o.Name}={Quote(o.Value)}")),
        };
    }

    // mpv's %length%value form; the length counts UTF-8 bytes, so no character of the value is syntax.
    private static string Quote(string value) => $"%{Encoding.UTF8.GetByteCount(value)}%{value}";

    /// <summary>The page's chapters as an ffmetadata document: the stream itself carries none.</summary>
    private static string? ChapterFile(YouTubeVideo video)
    {
        if (video.Duration is not { } duration)
            return null;
        List<YouTubeChapter> chapters = video.Chapters.Where(c => c.Start < duration).ToList();
        if (chapters.Count == 0)
            return null;
        var text = new StringBuilder(";FFMETADATA1\n");
        for (int i = 0; i < chapters.Count; i++)
        {
            double end = i + 1 < chapters.Count ? chapters[i + 1].Start : duration;
            text.Append(CultureInfo.InvariantCulture,
                $"[CHAPTER]\nTIMEBASE=1/1000\nSTART={Milliseconds(chapters[i].Start)}\nEND={Milliseconds(end)}\n");
            if (chapters[i].Title is { } title)
                text.Append("title=").Append(Escape(title)).Append('\n');
        }
        return text.ToString();
    }

    private static long Milliseconds(double seconds) => (long)Math.Round(seconds * 1000);

    private static string Escape(string title)
    {
        var escaped = new StringBuilder(title.Length);
        foreach (char c in title)
        {
            if (c is '=' or ';' or '#' or '\\')
                escaped.Append('\\');
            escaped.Append(c);
        }
        return escaped.ToString();
    }
}
