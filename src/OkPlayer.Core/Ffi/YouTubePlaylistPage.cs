using System.Text.Json;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <param name="Url">The address the player opens for this video.</param>
/// <param name="Title">Null when YouTube gave none that can be shown.</param>
public sealed record YouTubePlaylistEntry(string Url, string? Title);

/// <summary>The videos of a playlist that can play, in its order. A video can be there twice.</summary>
/// <param name="Truncated">The playlist is longer than <paramref name="Limit"/>, and only its beginning was
/// read.</param>
public sealed record YouTubePlaylist(
    string? Title, IReadOnlyList<YouTubePlaylistEntry> Entries, bool Truncated, int Limit);

/// <summary>Why a playlist could not be read. <see cref="Exception.Message"/> is for the viewer. It must not be
/// logged: only <see cref="Class"/> says nothing about the playlist.</summary>
/// <param name="class">The core's name of the kind of failure, such as <c>tool-missing</c>.</param>
/// <param name="reason">What yt-dlp said, without private data.</param>
public sealed class YouTubePlaylistException(string @class, string title, string message, string? reason = null)
    : Exception(message)
{
    public string Class => @class;
    public string Title => title;
    public string? Reason => reason;
}

/// <summary>YouTube playlist pages (<c>okp_core::url_resolver::youtube_playlist</c>). The core decides which address
/// is one, which of its videos can play, and how many are read.</summary>
public static class YouTubePlaylistPage
{
    /// <summary>The canonical address of the playlist page <paramref name="text"/> names, or null when it names
    /// something else, also one video opened from a playlist. This asks nobody.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    /// <exception cref="ArgumentException">The text is not valid Unicode or contains NUL.</exception>
    public static unsafe string? Of(string text)
    {
        var url = Utf8Text.Encode(text.Trim(), nameof(text));
        OkpCore.EnsureLoaded();
        fixed (byte* address = url)
        {
            using var page = NativeMethods.okp_youtube_playlist_page(address);
            return page.IsInvalid ? null : page.Read();
        }
    }

    /// <summary>Read the playlist. Runs yt-dlp and waits for it, so stay off the UI thread.</summary>
    /// <param name="page">From <see cref="Of"/>.</param>
    /// <param name="tools">The yt-dlp programs, the best first.</param>
    /// <param name="limit">The time for all of them together.</param>
    /// <exception cref="YouTubePlaylistException">It could not be read.</exception>
    /// <exception cref="OperationCanceledException">Cancelled.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe YouTubePlaylist Read(
        string page, IReadOnlyList<string> tools, TimeSpan limit, CancellationToken cancellation = default)
    {
        var request = CoreJson.Encode(new YouTubePlaylistRequest(page, tools, (uint)limit.TotalMilliseconds),
            YouTubePlaylistJson.Default.YouTubePlaylistRequest, nameof(page));
        OkpCore.EnsureLoaded();

        using var lookup = NativeMethods.okp_playlist_preview_new();
        // Disposed before the handle, and that waits for a callback already running.
        using var registration = cancellation.Register(() => NativeMethods.okp_playlist_preview_cancel(lookup));
        fixed (byte* json = request)
        {
            using var reply = NativeMethods.okp_youtube_playlist_request(lookup, json);
            cancellation.ThrowIfCancellationRequested(); // then there is no reply
            var result = CoreJson.Decode(reply.Read(), YouTubePlaylistJson.Default.JsonElement);
            if (result.ValueKind == JsonValueKind.Object && result.TryGetProperty("error", out var error))
            {
                var failure = CoreJson.Decode(error, YouTubePlaylistJson.Default.YouTubePlaylistFailure);
                throw new YouTubePlaylistException(failure.Class, failure.Title, failure.Message, failure.Reason);
            }
            return CoreJson.Decode(result, YouTubePlaylistJson.Default.YouTubePlaylist);
        }
    }
}

internal sealed record YouTubePlaylistRequest(string Url, IReadOnlyList<string> Tools, uint TimeoutMs);

internal sealed record YouTubePlaylistFailure(string Class, string Title, string Message, string? Reason);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(StrictStringConverter)])]
[JsonSerializable(typeof(YouTubePlaylistRequest))]
[JsonSerializable(typeof(YouTubePlaylist))]
[JsonSerializable(typeof(YouTubePlaylistFailure))]
[JsonSerializable(typeof(JsonElement))]
internal sealed partial class YouTubePlaylistJson : JsonSerializerContext;
