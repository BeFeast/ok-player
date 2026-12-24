using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>The core's karaoke coordinator (<c>okp_session::karaoke</c>): the separation service, the kept songs, what
/// the viewer may do, and which commands the engine has to carry out. Only <see cref="CloseKaraoke"/> waits for the
/// network; others may wait for the disk. Never log a request: it may carry the token.</summary>
internal sealed class KaraokeCore : IDisposable
{
    private readonly KaraokeHandle _handle;

    /// <param name="directory">Keeps the address of the service, its token and the level of the voice.</param>
    /// <param name="cacheDirectory">Keeps the songs.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public unsafe KaraokeCore(string directory, string cacheDirectory, string? ffmpeg)
    {
        fixed (byte* settings = Utf8Text.EncodeAbsolutePath(directory, nameof(directory)))
        fixed (byte* cache = Utf8Text.EncodeAbsolutePath(cacheDirectory, nameof(cacheDirectory)))
        fixed (byte* tool = ffmpeg is null ? null : Utf8Text.Encode(ffmpeg, nameof(ffmpeg)))
        {
            OkpCore.EnsureLoaded();
            _handle = NativeMethods.okp_karaoke_new(settings, cache, tool);
        }
        if (_handle.IsInvalid)
            throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned no karaoke coordinator.");
    }

    /// <param name="tracks">mpv's <c>track-list</c> for the song that plays. Without it there are no commands.</param>
    public unsafe KaraokeReply Ask(KaraokeRequest request, string? tracks = null)
    {
        fixed (byte* json = CoreJson.Encode(request, KaraokeJson.Default.KaraokeRequest, nameof(request)))
        fixed (byte* list = tracks is null ? null : Utf8Text.Encode(tracks, nameof(tracks)))
        {
            using var reply = NativeMethods.okp_karaoke_request(_handle, json, list);
            return CoreJson.Decode(reply.Read(), KaraokeJson.Default.KaraokeReply);
        }
    }

    public void Dispose() => _handle.Dispose();
}

[JsonPolymorphic(TypeDiscriminatorPropertyName = "op")]
[JsonDerivedType(typeof(LeaveSong), "leave")]
[JsonDerivedType(typeof(ObserveSong), "observe")]
[JsonDerivedType(typeof(KaraokePrivate), "private")]
[JsonDerivedType(typeof(StartKaraoke), "start")]
[JsonDerivedType(typeof(CancelKaraoke), "cancel")]
[JsonDerivedType(typeof(SetKaraokeMode), "set_mode")]
[JsonDerivedType(typeof(SetVocalLevel), "set_vocal_level")]
[JsonDerivedType(typeof(PollKaraoke), "poll")]
[JsonDerivedType(typeof(KaraokeEngineLog), "engine_log")]
[JsonDerivedType(typeof(SaveKaraokeService), "save_service")]
[JsonDerivedType(typeof(TestKaraokeService), "test_connection")]
[JsonDerivedType(typeof(CachedSongs), "cached")]
[JsonDerivedType(typeof(ClearKaraokeCache), "clear_cache")]
[JsonDerivedType(typeof(CloseKaraoke), "close")]
internal abstract record KaraokeRequest;

internal sealed record LeaveSong : KaraokeRequest;

internal sealed record ObserveSong(string? Path, string? Title, bool Private) : KaraokeRequest;

internal sealed record KaraokePrivate(bool Private) : KaraokeRequest;

internal sealed record StartKaraoke : KaraokeRequest;

internal sealed record CancelKaraoke : KaraokeRequest;

internal sealed record SetKaraokeMode(KaraokeMode Mode) : KaraokeRequest;

internal sealed record SetVocalLevel(int Level) : KaraokeRequest;

internal sealed record PollKaraoke : KaraokeRequest;

internal sealed record KaraokeEngineLog(string Line) : KaraokeRequest;

internal sealed record SaveKaraokeService(string ServiceUrl, string? Token, bool RemoveToken) : KaraokeRequest
{
    /// <summary>Without the token.</summary>
    public override string ToString() => nameof(SaveKaraokeService);
}

internal sealed record TestKaraokeService : KaraokeRequest;

internal sealed record CachedSongs(IReadOnlyList<string> Paths) : KaraokeRequest;

internal sealed record ClearKaraokeCache : KaraokeRequest;

internal sealed record CloseKaraoke(ulong LimitMs) : KaraokeRequest;

/// <param name="Commands">For mpv, at once and in this order.</param>
/// <param name="Pending">Ask again soon.</param>
/// <param name="Notice">Why the request was refused, or what it has done.</param>
/// <param name="Cached">The answer to <see cref="CachedSongs"/>, one for each path.</param>
internal sealed record KaraokeReply(
    KaraokeView View, KaraokeService Service, IReadOnlyList<IReadOnlyList<string>> Commands, bool Pending,
    string? LyricsFile, string? Notice, bool Refused, IReadOnlyList<bool> Cached);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(StrictStringConverter), typeof(SnakeCaseEnumConverter<KaraokeState>),
        typeof(SnakeCaseEnumConverter<KaraokeMode>), typeof(SnakeCaseEnumConverter<KaraokeConnection>)])]
[JsonSerializable(typeof(KaraokeRequest))]
[JsonSerializable(typeof(KaraokeReply))]
internal sealed partial class KaraokeJson : JsonSerializerContext;
