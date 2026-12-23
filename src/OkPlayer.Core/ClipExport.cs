using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;

namespace OkPlayer.Core;

public enum ClipFormat { Video, Gif }

/// <summary>A checked stretch of the media, in seconds.</summary>
public readonly record struct ClipRange(double Start, double End)
{
    public double Duration => End - Start;
}

/// <summary>The outcome of checking a start and an end: a range to export, or why there is none.</summary>
public readonly record struct ClipCheck(ClipRange? Range, string Problem);

/// <summary>
/// The rules of Export Clip: which media and range qualify, the file name, the ffmpeg arguments and what its
/// progress lines mean. Limits, naming, encoding and tolerances follow <c>okp_core::clip_export</c>.
/// </summary>
public static class ClipExport
{
    public const double MinSeconds = 1;
    public const double MaxSeconds = 300;
    private const double DefaultSpanSeconds = 10;

    /// <summary>An end this far past the duration is the end of the file: containers round their duration.</summary>
    private const double EndSlackSeconds = 0.05;

    /// <summary>Subtracting two typed times can lose a few last digits at a limit.</summary>
    private const double Roundoff = 1e-9;

    /// <summary>True for a path on this machine or a share; false for a stream address.</summary>
    public static bool IsLocalFile(string? path)
        => !string.IsNullOrWhiteSpace(path) && !path.Contains("://", StringComparison.Ordinal);

    /// <summary>Why nothing can be exported from this media, or null when a range can be chosen.</summary>
    public static string? SourceProblem(string? path, double duration, bool ffmpegAvailable)
    {
        if (string.IsNullOrWhiteSpace(path))
            return "Open a local media file to export a clip.";
        if (!IsLocalFile(path))
            return "Network streams cannot be exported as clips. Open a local file instead.";
        if (!double.IsFinite(duration) || duration <= 0)
            return "Cannot export a clip from media with an unknown duration.";
        if (duration < MinSeconds)
            return "Media is shorter than the 1 second minimum clip duration.";
        return ffmpegAvailable ? null : "FFmpeg is missing. Reinstall OK Player to export clips.";
    }

    /// <summary>The range to offer first: the A-B loop, ten seconds next to its only point, or ten seconds from
    /// the playhead.</summary>
    public static ClipRange DefaultRange(double? a, double? b, double position, double duration)
    {
        a = Usable(a);
        b = Usable(b);
        if (a is { } first && b is { } second)
            return new ClipRange(Math.Min(first, second), Math.Max(first, second)); // mpv loops either order
        if (a is null && b is { } end)
            return new ClipRange(Math.Max(0, end - DefaultSpanSeconds), end);
        double start = Math.Min(a ?? Usable(position) ?? 0, Math.Max(0, duration - MinSeconds));
        return new ClipRange(start, Math.Min(start + DefaultSpanSeconds, duration));
    }

    private static double? Usable(double? value) => value is { } v && double.IsFinite(v) && v >= 0 ? v : null;

    /// <summary>Check typed times: seconds, <c>M:SS</c> or <c>H:MM:SS</c>, with an optional fraction.</summary>
    public static ClipCheck CheckText(string? start, string? end, double duration)
    {
        if (Usable(TimeCode.Parse(start)) is not { } from)
            return new ClipCheck(null, "Enter a valid start time");
        if (Usable(TimeCode.Parse(end)) is not { } to)
            return new ClipCheck(null, "Enter a valid end time");
        return Check(from, to, duration);
    }

    public static ClipCheck Check(double start, double end, double duration)
    {
        if (!double.IsFinite(duration) || duration <= 0)
            return new ClipCheck(null, "Cannot export a clip from media with an unknown duration.");
        if (!double.IsFinite(start) || !double.IsFinite(end) || start < 0 || end <= start)
            return new ClipCheck(null, "End time must be after start time");
        if (end > duration + EndSlackSeconds)
            return new ClipCheck(null, $"End time exceeds media duration ({FormatTime(duration)})");

        var range = new ClipRange(start, Math.Min(end, duration));
        if (range.Duration < MinSeconds - Roundoff)
            return new ClipCheck(null, "Select at least 1 second");
        if (range.Duration > MaxSeconds + Roundoff)
            return new ClipCheck(null, "Select 5 minutes or less");
        return new ClipCheck(range, "");
    }

    /// <summary>A time the fields can show and read back: <c>MM:SS</c> or <c>HH:MM:SS</c>, to the microsecond.</summary>
    public static string FormatTime(double seconds)
    {
        if (!double.IsFinite(seconds) || seconds <= 0)
            return "00:00";
        long micros = (long)Math.Round(seconds * 1_000_000);
        long total = micros / 1_000_000, fraction = micros % 1_000_000;
        string text = total >= 3600
            ? string.Create(CultureInfo.InvariantCulture, $"{total / 3600:00}:{total / 60 % 60:00}:{total % 60:00}")
            : string.Create(CultureInfo.InvariantCulture, $"{total / 60:00}:{total % 60:00}");
        return fraction == 0
            ? text
            : string.Create(CultureInfo.InvariantCulture, $"{text}.{fraction:000000}").TrimEnd('0');
    }

    /// <summary>A length for people: <c>3.0 s</c> or <c>1m 05s</c>.</summary>
    public static string FormatDuration(double seconds)
    {
        if (seconds < 60)
            return string.Create(CultureInfo.InvariantCulture, $"{seconds:0.0} s");
        long total = (long)Math.Round(seconds);
        return string.Create(CultureInfo.InvariantCulture, $"{total / 60}m {total % 60:00}s");
    }

    public static string Extension(ClipFormat format) => format == ClipFormat.Gif ? "gif" : "mp4";

    /// <summary>The file name to offer: <c>Film 00-02 to 00-05.mp4</c>.</summary>
    public static string SuggestedName(string title, ClipRange range, ClipFormat format)
    {
        var stem = new StringBuilder();
        int length = 0;
        foreach (Rune rune in title.EnumerateRunes())
        {
            bool blank = Rune.IsWhiteSpace(rune) || Rune.IsControl(rune) || "<>:\"/\\|?*".Contains(rune.ToString());
            if (blank && (length == 0 || stem[^1] == ' '))
                continue;
            stem.Append(blank ? " " : rune.ToString());
            if (++length == 80)
                break;
        }
        string name = stem.ToString().Trim(' ', '.');
        return $"{(name.Length == 0 ? "clip" : name)} {Clock(range.Start)} to {Clock(range.End)}.{Extension(format)}";

        static string Clock(double seconds) => FormatTime(Math.Floor(seconds)).Replace(':', '-');
    }

    /// <summary>Why a clip cannot be written there, or null. An existing file is never replaced.</summary>
    public static string? DestinationProblem(string source, string destination, ClipFormat format)
    {
        if (!Path.IsPathFullyQualified(destination) || Path.GetFileName(destination).Length == 0)
            return "Choose a file name in a local folder.";
        if (!Path.GetExtension(destination).Equals("." + Extension(format), StringComparison.OrdinalIgnoreCase))
            return $"The file name must end with .{Extension(format)}.";
        if (Path.GetFullPath(source).Equals(Path.GetFullPath(destination), StringComparison.OrdinalIgnoreCase))
            return "A clip cannot replace the media it is cut from.";
        if (!Directory.Exists(Path.GetDirectoryName(destination)))
            return "That folder does not exist.";
        return Path.Exists(destination) ? ExistsMessage : null;
    }

    internal const string ExistsMessage = "A file with that name already exists. Choose another name.";

    /// <summary>
    /// ffmpeg arguments that cut <paramref name="range"/> into <paramref name="output"/>. The clip is encoded
    /// anew, because copied streams can only start at a keyframe. Titles, chapters and location are left out, and
    /// a playlist posing as media cannot open anything but files. The caller passes them as a list, so no
    /// character in a path needs quoting.
    /// </summary>
    public static IReadOnlyList<string> EncodeArguments(
        string source, ClipRange range, ClipFormat format, bool audio, string output)
    {
        var args = new List<string>
        {
            "-nostdin", "-hide_banner", "-loglevel", "error", "-progress", "pipe:1", "-nostats", "-y",
            "-ss", Seconds(range.Start), "-protocol_whitelist", "file", "-i", source, "-t", Seconds(range.Duration),
            "-map_metadata", "-1", "-map_metadata:s", "-1", "-map_chapters", "-1",
        };
        // "V" is a video stream that is not cover art.
        if (format == ClipFormat.Gif)
        {
            args.AddRange(["-map", "0:V:0", "-an", "-vf",
                "fps=12,scale=min(640\\,iw):-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse",
                "-loop", "0", "-f", "gif"]);
        }
        else
        {
            args.AddRange(["-map", audio ? "0:V:0?" : "0:V:0"]);
            args.AddRange(audio ? ["-map", "0:a:0?", "-c:a", "aac", "-b:a", "128k"] : ["-an"]);
            // yuv420p needs even sides.
            args.AddRange(["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2",
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
                "-movflags", "+faststart", "-f", "mp4"]);
        }
        args.Add(output);
        return args;

        static string Seconds(double value) => value.ToString("0.000###", CultureInfo.InvariantCulture);
    }

    /// <summary>ffmpeg arguments that decode a finished clip; the last progress line tells its real length.</summary>
    public static IReadOnlyList<string> ProbeArguments(string clip) =>
    [
        "-nostdin", "-hide_banner", "-loglevel", "error", "-progress", "pipe:1", "-nostats",
        "-protocol_whitelist", "file", "-i", clip, "-f", "null", "-",
    ];

    /// <summary>Seconds of output written so far, from one line of <c>-progress</c>; null for any other line.</summary>
    public static double? ProgressSeconds(string line)
    {
        const string key = "out_time_us=";
        return line.StartsWith(key, StringComparison.Ordinal)
            && long.TryParse(line.AsSpan(key.Length).Trim(), NumberStyles.None, CultureInfo.InvariantCulture, out long us)
            ? us / 1_000_000.0
            : null;
    }

    /// <summary>Whether a clip came out as long as asked, allowing for whole frames.</summary>
    public static bool IsExpectedDuration(double requested, double actual)
        => actual > 0 && Math.Abs(actual - requested) <= Math.Clamp(requested * 0.15, 0.5, 1.5);
}
