using System.Text.Json;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>The core's answer to a <see cref="SubtitleServices"/> request. It holds viewing data, so never log
/// it.</summary>
/// <param name="Body">The whole reply; its fields depend on the action.</param>
/// <param name="Error">Set when the action failed: a message for the viewer.</param>
public sealed record SubtitleServicesReply(JsonElement Body, string? Error)
{
    /// <summary>Names no value, so a stray log line cannot leak one.</summary>
    public override string ToString() => $"{nameof(SubtitleServicesReply)} {{ Failed = {Error is not null} }}";
}

/// <summary>
/// One subtitle window (<c>okp_core::subtitle_services</c>): finds, previews and saves subtitles, and has Scribe
/// transcribe the audio. It holds one preview. Requests wait for each other.
/// </summary>
public sealed class SubtitleServices : IDisposable
{
    private readonly SubtitleServicesHandle _handle;
    private readonly TranscriptionCancelHandle _cancel;
    private readonly Lock _gate = new();

    /// <summary>For local files; each request names its file.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public SubtitleServices() : this(New()) { }

    private SubtitleServices(SubtitleServicesHandle handle)
    {
        _handle = handle;
        _cancel = LiveMpvMethods.okp_subtitle_services_cancel_token(handle);
        if (_cancel.IsInvalid)
            throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned no subtitle services.");
    }

    /// <summary>For the Jellyfin stream that plays.</summary>
    /// <param name="location">Its address, which grants access, so never log it.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe SubtitleServices ForStream(string location)
    {
        fixed (byte* text = Utf8Text.Encode(location, nameof(location)))
        {
            OkpCore.EnsureLiveMpv();
            return new SubtitleServices(LiveMpvMethods.okp_subtitle_services_for_stream(text));
        }
    }

    /// <summary>For the YouTube video that plays, to transcribe it. Its audio is fetched without cookies or a
    /// sign-in. Null for anything but the page of one public video.</summary>
    /// <param name="session">Used during this call only.</param>
    /// <param name="title">Becomes the name of the uploaded file.</param>
    public static unsafe SubtitleServices? ForYouTube(Session session, string page, string? title = null)
    {
        ArgumentNullException.ThrowIfNull(session);
        fixed (byte* pageText = Utf8Text.Encode(page, nameof(page)),
               titleText = title is null ? null : Utf8Text.Encode(title, nameof(title)))
        {
            var handle = LiveMpvMethods.okp_subtitle_services_for_youtube(session.Handle, pageText, titleText);
            return handle.IsInvalid ? null : new SubtitleServices(handle);
        }
    }

    /// <summary>Carry out one action and wait for it, the network included, so stay off the UI thread. A failure
    /// is part of the reply: see <see cref="SubtitleServicesReply.Error"/>.</summary>
    /// <param name="request">A JSON object with an <c>action</c>, its fields and the video it is about, as
    /// <c>okp_core::subtitle_services</c> defines them. It may hold a token, so never log it.</param>
    /// <exception cref="OkpCoreException">The core gave no readable reply.</exception>
    public unsafe SubtitleServicesReply Request(string request)
    {
        fixed (byte* json = Utf8Text.Encode(request, nameof(request)))
        {
            string text;
            lock (_gate)
            {
                using var reply = LiveMpvMethods.okp_subtitle_services_request(_handle, json);
                text = reply.Read();
            }
            var body = CoreJson.Decode(text, SubtitleServicesJson.Default.JsonElement);
            return new SubtitleServicesReply(
                body, CoreJson.Decode(body, SubtitleServicesJson.Default.SubtitleServicesFailure).Error);
        }
    }

    /// <summary>Stop fetching or uploading audio, now and until the next <c>prepare</c> action. Any thread may call
    /// it while a request runs.</summary>
    public void CancelTranscription() => LiveMpvMethods.okp_transcription_cancel(_cancel);

    /// <summary>Drop the preview. A request still running finishes first; <see cref="CancelTranscription"/>
    /// shortens that.</summary>
    public void Dispose()
    {
        _cancel.Dispose();
        _handle.Dispose();
    }

    private static SubtitleServicesHandle New()
    {
        OkpCore.EnsureLiveMpv();
        return LiveMpvMethods.okp_subtitle_services_new();
    }
}

internal sealed record SubtitleServicesFailure(string? Error = null);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower, GenerationMode = JsonSourceGenerationMode.Metadata)]
[JsonSerializable(typeof(JsonElement))]
[JsonSerializable(typeof(SubtitleServicesFailure))]
internal sealed partial class SubtitleServicesJson : JsonSerializerContext;
