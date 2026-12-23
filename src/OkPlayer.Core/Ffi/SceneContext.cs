using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>One subtitle line, in seconds of the video.</summary>
/// <param name="EndSeconds">Null for lyrics, which only say when a line starts.</param>
/// <param name="SeekSeconds">Where to seek to hear the line.</param>
public sealed record SceneLine(double StartSeconds, double? EndSeconds, double SeekSeconds, string Text);

public enum SceneMatch
{
    /// <summary>The words of the query in their order.</summary>
    Phrase,

    /// <summary>The words of the query in another order.</summary>
    Words,

    /// <summary>Picked for a recap.</summary>
    Quote,
}

/// <summary>Lines worth showing: <paramref name="First"/> to <paramref name="Last"/> in
/// <see cref="SceneExcerpt.Lines"/>.</summary>
public sealed record ScenePick(int First, int Last, SceneMatch Kind);

/// <param name="Truncated">Older lines did not fit.</param>
/// <param name="Lyrics">Read from lyrics rather than subtitles.</param>
public sealed record SceneExcerpt(
    IReadOnlyList<SceneLine> Lines, IReadOnlyList<ScenePick> Picks, bool Truncated, bool Lyrics);

/// <summary>What was said so far (<c>okp_core::scene_context</c>). Nothing after the position is read out.</summary>
public static class SceneContext
{
    /// <summary>Search a local subtitle file up to a position, or sum up the last two minutes. Reads the file, so
    /// stay off the UI thread. Never log the result.</summary>
    /// <param name="path">Absolute.</param>
    /// <param name="position">Seconds.</param>
    /// <param name="delay">The subtitle delay; positive shows them later.</param>
    /// <param name="since">The earliest second to look at.</param>
    /// <param name="query">What to search for; null for a recap.</param>
    /// <returns>Null when the file is not readable subtitles, the times make no sense, or the query is blank or
    /// longer than 2048 bytes.</returns>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe SceneExcerpt? Read(
        string path, double position, double delay = 0, double since = 0, string? query = null)
    {
        fixed (byte* file = Utf8Text.EncodeAbsolutePath(path, nameof(path)),
               words = query is null ? null : Utf8Text.Encode(query, nameof(query)))
        {
            OkpCore.EnsureLiveMpv();
            using var reply = LiveMpvMethods.okp_scene_context(file, position, delay, since, words);
            return reply.IsInvalid ? null : CoreJson.Decode(reply.Read(), SceneJson.Default.SceneExcerpt);
        }
    }
}

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(SnakeCaseEnumConverter<SceneMatch>)])]
[JsonSerializable(typeof(SceneExcerpt))]
internal sealed partial class SceneJson : JsonSerializerContext;
