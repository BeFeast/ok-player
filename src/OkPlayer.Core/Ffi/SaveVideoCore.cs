using System.Collections.Generic;
using System.Globalization;
using System.Linq;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>The core's Save Video coordinator (<c>okp_session::save_video</c>): one save at a time. It decides what
/// can be saved, checks the destination, downloads next to it and publishes the finished file. A call may wait for
/// the disk and for another call, never for the network. Never log a request or a reply: both carry the address.
/// </summary>
internal sealed class SaveVideoCore : IDisposable
{
    private readonly SaveVideoHandle _handle;

    /// <summary>Also removes what an interrupted save left behind.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public unsafe SaveVideoCore(string directory)
    {
        fixed (byte* path = Utf8Text.EncodeAbsolutePath(directory, nameof(directory)))
        {
            OkpCore.EnsureLoaded();
            _handle = NativeMethods.okp_save_video_new(path, privateSession: false); // a start is never private
        }
        if (_handle.IsInvalid)
            throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned no Save Video coordinator.");
    }

    public unsafe SaveVideoReply Ask(SaveVideoRequest request)
    {
        fixed (byte* json = CoreJson.Encode(request, SaveVideoJson.Default.SaveVideoRequest, nameof(request)))
        {
            using var reply = NativeMethods.okp_save_video_request(_handle, json);
            return CoreJson.Decode(reply.Read(), SaveVideoJson.Default.SaveVideoReply);
        }
    }

    /// <summary>Tell the core what playback has read about a page, so that a save writes its chapters without asking
    /// the site again.</summary>
    public static unsafe void Remember(SavePage page)
    {
        fixed (byte* json = CoreJson.Encode(page, SaveVideoJson.Default.SavePage, nameof(page)))
            NativeMethods.okp_save_video_page(json);
    }

    public void Dispose() => _handle.Dispose();
}

[JsonPolymorphic(TypeDiscriminatorPropertyName = "op")]
[JsonDerivedType(typeof(PrepareSave), "prepare")]
[JsonDerivedType(typeof(ConfirmSave), "confirm")]
[JsonDerivedType(typeof(DismissSave), "dismiss")]
[JsonDerivedType(typeof(CancelSave), "cancel")]
[JsonDerivedType(typeof(PollSave), "poll")]
[JsonDerivedType(typeof(CloseSave), "close")]
internal abstract record SaveVideoRequest;

internal sealed record PrepareSave(string Url, string? Title, bool Live, bool Private, bool YtDlp) : SaveVideoRequest;

internal sealed record ConfirmSave(ulong JobId, string Path, string? YtDlp, string? Deno, string? Ffmpeg) : SaveVideoRequest;

internal sealed record DismissSave(ulong JobId) : SaveVideoRequest;

internal sealed record CancelSave(ulong JobId) : SaveVideoRequest;

internal sealed record PollSave(bool Private) : SaveVideoRequest;

internal sealed record CloseSave : SaveVideoRequest;

/// <summary>The public facts of a page. Never a stream address.</summary>
/// <param name="Published">As <c>yyyy-MM-dd</c>.</param>
/// <param name="ChaptersKnown">An empty list means that the video has no chapters.</param>
internal sealed record SavePage(
    string Url, string? Title, string? Channel, string? Published, string? Description, string? ThumbnailUrl,
    IReadOnlyList<SavePageChapter> Chapters, bool ChaptersKnown)
{
    /// <summary>Null for a video whose page says nothing about it: a live stream, or another one that YouTube gave in
    /// its place.</summary>
    public static SavePage? From(YouTubeVideo? video) => video is null or { IsLive: true } or { IsSubstitute: true }
        ? null
        : new SavePage(
            video.WatchUrl, video.Title, video.Channel,
            video.Published?.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture), video.Description, video.ThumbnailUrl,
            video.Chapters.Select(chapter => new SavePageChapter(chapter.Start, chapter.Title)).ToArray(),
            ChaptersKnown: true);
}

internal sealed record SavePageChapter(double Start, string? Title);

/// <summary>What a step returned and what happened since the last one.</summary>
internal sealed record SaveVideoReply(SaveVideoResult? Result, IReadOnlyList<SaveVideoEvent> Events);

/// <summary>One of these is set, or none when there is nothing to do.</summary>
internal sealed record SaveVideoResult(
    SaveDestination? Prepared = null, SaveDestination? ChooseAgain = null, SaveNote? Unavailable = null);

/// <summary>One of these is set, or none for an event the shell need not know.</summary>
internal sealed record SaveVideoEvent(
    SaveProgress? Progress = null, SaveDestination? ChooseAgain = null, SavedFile? Saved = null,
    SaveNote? Canceled = null, SaveNote? Failed = null);

/// <summary>Ask the viewer for a file. <see cref="Message"/> says why the last one would not do.</summary>
internal sealed record SaveDestination(
    ulong JobId, string SuggestedFilename, string RequiredExtension, string? Message = null);

internal sealed record SaveNote(string Message);

internal sealed record SavedFile(string Path, string Notice);

internal sealed record SaveProgress(string TargetPath, string StageLabel, double? ProgressFraction, bool CanCancel);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(StrictStringConverter)])]
[JsonSerializable(typeof(SaveVideoRequest))]
[JsonSerializable(typeof(SaveVideoReply))]
[JsonSerializable(typeof(SavePage))]
internal sealed partial class SaveVideoJson : JsonSerializerContext;
