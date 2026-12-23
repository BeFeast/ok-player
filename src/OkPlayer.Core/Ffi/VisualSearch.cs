using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>What the platform saw in one sampled frame.</summary>
/// <param name="Time">Seconds.</param>
/// <param name="Text">Text read from the picture.</param>
/// <param name="Labels">What the picture shows, in words.</param>
/// <param name="Distance">How far it is from the reference picture; null when not measured.</param>
public sealed record PictureObservation(double Time, string Text, string Labels, double? Distance = null);

/// <summary>Search in pictures (<c>okp_core::visual_search</c>). The core picks the frames and ranks what the
/// platform found in them.</summary>
public static class VisualSearch
{
    /// <summary>The most frames one search looks at.</summary>
    public const int MaxFrames = 120;

    /// <summary>The seconds to sample, latest first.</summary>
    /// <param name="through">The playback position; nothing after it is sampled.</param>
    /// <param name="recent">Only the last two minutes.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static IReadOnlyList<double> FrameTimes(double through, bool recent)
    {
        OkpCore.EnsureLiveMpv();
        using var reply = LiveMpvMethods.okp_picture_times(through, recent);
        return CoreJson.Decode(reply.Read(), PictureJson.Default.IReadOnlyListDouble);
    }

    /// <summary>Frames with every word of the query, best first.</summary>
    /// <returns>Positions in <paramref name="frames"/>, at most 24.</returns>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static IReadOnlyList<int> Find(string query, double through, IReadOnlyList<PictureObservation> frames)
    {
        ArgumentNullException.ThrowIfNull(query);
        return Results(new PictureSearch(through, query, false, frames));
    }

    /// <summary>Frames that look like the picture at <paramref name="through"/>, closest first.</summary>
    /// <returns>Positions in <paramref name="frames"/>, at most 24.</returns>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static IReadOnlyList<int> FindSimilar(double through, IReadOnlyList<PictureObservation> frames) =>
        Results(new PictureSearch(through, "", true, frames));

    private static unsafe IReadOnlyList<int> Results(PictureSearch search)
    {
        ArgumentNullException.ThrowIfNull(search.Frames, "frames");
        // The core would answer as if nothing matched.
        ArgumentOutOfRangeException.ThrowIfGreaterThan(search.Frames.Count, MaxFrames, "frames");
        fixed (byte* json = CoreJson.Encode(search, PictureJson.Default.PictureSearch, "frames"))
        {
            OkpCore.EnsureLiveMpv();
            using var reply = LiveMpvMethods.okp_picture_results(json);
            // The request is well-formed, so its size is all that is left to refuse.
            return reply.IsInvalid ? throw new ArgumentException("The search is larger than 2 MiB.", "frames")
                : CoreJson.Decode(reply.Read(), PictureJson.Default.IReadOnlyListInt32);
        }
    }
}

internal sealed record PictureSearch(
    double Through, string Query, bool Similar, IReadOnlyList<PictureObservation> Frames);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(StrictStringConverter)])]
[JsonSerializable(typeof(PictureSearch))]
[JsonSerializable(typeof(IReadOnlyList<double>))]
[JsonSerializable(typeof(IReadOnlyList<int>))]
internal sealed partial class PictureJson : JsonSerializerContext;
