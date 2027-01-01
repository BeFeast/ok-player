using System.Text.Json;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>Where a saved playlist entry plays from: a stable identity, never a stream address.</summary>
[JsonPolymorphic(TypeDiscriminatorPropertyName = "kind")]
[JsonDerivedType(typeof(Local), "local")]
[JsonDerivedType(typeof(YouTube), "youtube")]
[JsonDerivedType(typeof(Jellyfin), "jellyfin")]
public abstract record PlaylistSource
{
    private PlaylistSource() { }

    public sealed record Local(string Path) : PlaylistSource;

    public sealed record YouTube(string Url) : PlaylistSource;

    /// <param name="Profile">The viewing profile's SHA-256 identity.</param>
    /// <param name="Edition">The media source ID.</param>
    public sealed record Jellyfin(string Profile, Guid Item, string Edition) : PlaylistSource;
}

public sealed record PlaylistEntry(string Label, PlaylistSource Source);

[JsonPolymorphic(TypeDiscriminatorPropertyName = "kind")]
[JsonDerivedType(typeof(Original), "original")]
[JsonDerivedType(typeof(Snapshot), "snapshot")]
public abstract record PlaylistContent
{
    private PlaylistContent() { }

    /// <summary>The author's playlist page, read again each time.</summary>
    public sealed record Original(string Url) : PlaylistContent;

    /// <summary>A copy of the queue.</summary>
    public sealed record Snapshot(IReadOnlyList<PlaylistEntry> Entries) : PlaylistContent;
}

public sealed record SavedPlaylist(Guid Id, string Label, PlaylistContent Content);

public enum PlaylistLibraryError
{
    /// <summary>The core refused the label, an entry, or an edit that does not fit the playlist.</summary>
    InvalidInput,

    /// <summary>The saved library is damaged or newer than this version. No edit is possible.</summary>
    InvalidData,

    /// <summary>There is no playlist with this ID.</summary>
    Missing,

    /// <summary>The library cannot be read or written now, or another window is writing it.</summary>
    Unavailable,
}

/// <summary>The core did not carry out a playlist library request.</summary>
public sealed class PlaylistLibraryException : Exception
{
    public PlaylistLibraryException(PlaylistLibraryError error)
        : base($"The playlist library request failed: {error}.") => Error = error;

    public PlaylistLibraryError Error { get; }
}

/// <summary>What the saved playlists offer. Every call may touch the disk, so stay off the UI thread.</summary>
public interface IPlaylistLibrary
{
    IReadOnlyList<SavedPlaylist> Load();

    Guid SaveOriginal(string label, string url);

    Guid SaveSnapshot(string label, IReadOnlyList<PlaylistEntry> entries);

    void ReplaceSnapshot(Guid id, IReadOnlyList<PlaylistEntry> entries);

    void Rename(Guid id, string label);

    void Remove(Guid id);

    IReadOnlyList<int> RefusedEntries(IReadOnlyList<PlaylistEntry> entries);
}

/// <summary>
/// The saved playlists of one profile (<c>okp_core::playlist_library</c>). Every call reads or writes the
/// disk, so stay off the UI thread. Edits from several windows do not overwrite each other: a busy library
/// fails with <see cref="PlaylistLibraryError.Unavailable"/>.
/// </summary>
public sealed class PlaylistLibrary : IPlaylistLibrary
{
    private readonly byte[] _directory;

    /// <param name="profileDirectory">The profile's absolute directory.</param>
    public PlaylistLibrary(string profileDirectory) =>
        _directory = Utf8Text.EncodeAbsolutePath(profileDirectory, nameof(profileDirectory));

    /// <summary>The saved playlists in creation order.</summary>
    /// <exception cref="PlaylistLibraryException">The core refused or could not do it.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public IReadOnlyList<SavedPlaylist> Load() =>
        CoreJson.Decode(Request(new LoadPlaylists(), "request"), PlaylistJson.Default.IReadOnlyListSavedPlaylist);

    /// <summary>Save a YouTube playlist page; returns the new playlist's ID.</summary>
    /// <exception cref="PlaylistLibraryException">The core refused or could not do it.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public Guid SaveOriginal(string label, string url)
    {
        ArgumentNullException.ThrowIfNull(label);
        ArgumentNullException.ThrowIfNull(url);
        return CoreJson.Decode(Request(new SaveOriginalPlaylist(label, url), nameof(label)), PlaylistJson.Default.Guid);
    }

    /// <summary>Save a copy of the queue, 1 to 10,000 entries; returns the new playlist's ID.</summary>
    /// <exception cref="PlaylistLibraryException">The core refused or could not do it.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public Guid SaveSnapshot(string label, IReadOnlyList<PlaylistEntry> entries)
    {
        ArgumentNullException.ThrowIfNull(label);
        ArgumentNullException.ThrowIfNull(entries);
        return CoreJson.Decode(
            Request(new SavePlaylistSnapshot(label, entries), nameof(entries)), PlaylistJson.Default.Guid);
    }

    /// <summary>Replace the entries of a saved copy.</summary>
    /// <exception cref="PlaylistLibraryException">The core refused or could not do it.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public void ReplaceSnapshot(Guid id, IReadOnlyList<PlaylistEntry> entries)
    {
        ArgumentNullException.ThrowIfNull(entries);
        Confirm(Request(new ReplacePlaylistSnapshot(id, entries), nameof(entries)));
    }

    /// <summary>Give a saved playlist another name. Its ID, its place and its content stay.</summary>
    /// <exception cref="PlaylistLibraryException">The core refused or could not do it.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public void Rename(Guid id, string label)
    {
        ArgumentNullException.ThrowIfNull(label);
        Confirm(Request(new RenamePlaylist(id, label), nameof(label)));
    }

    /// <summary>The positions of the entries that would make the core refuse a whole save. Reads and writes no
    /// file.</summary>
    /// <exception cref="PlaylistLibraryException">The core could not do it.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public IReadOnlyList<int> RefusedEntries(IReadOnlyList<PlaylistEntry> entries)
    {
        ArgumentNullException.ThrowIfNull(entries);
        return CoreJson.Decode(
            Request(new CheckPlaylistEntries(entries), nameof(entries)), PlaylistJson.Default.IReadOnlyListInt32);
    }

    /// <summary>Forget a saved playlist. Its media stay.</summary>
    /// <exception cref="PlaylistLibraryException">The core refused or could not do it.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public void Remove(Guid id) => Confirm(Request(new RemovePlaylist(id), nameof(id)));

    private unsafe JsonElement Request(PlaylistRequest request, string parameter)
    {
        OkpCore.EnsureLoaded();
        fixed (byte* directory = _directory,
               json = CoreJson.Encode(request, PlaylistJson.Default.PlaylistRequest, parameter))
        {
            using var reply = NativeMethods.okp_playlist_library_request(directory, json);
            // Null means a directory the core does not accept; the constructor checked it.
            var result = CoreJson.Decode(reply.Read(), PlaylistJson.Default.JsonElement);
            if (result.ValueKind != JsonValueKind.Object)
                return result;
            throw new PlaylistLibraryException(
                CoreJson.Decode(result, PlaylistJson.Default.PlaylistFailurePlaylistLibraryError).Error);
        }
    }

    private static void Confirm(JsonElement reply)
    {
        if (reply.ValueKind != JsonValueKind.True)
            throw CoreJson.Unreadable();
    }
}

public enum PlaylistPreviewError
{
    /// <summary>Not the address of a YouTube playlist page.</summary>
    InvalidInput,

    /// <summary>yt-dlp is not installed.</summary>
    ResolverMissing,

    PlaylistUnavailable,
    PlaylistTooLong,
}

/// <summary>The current entries of a playlist page could not be read.</summary>
public sealed class PlaylistPreviewException : Exception
{
    public PlaylistPreviewException(PlaylistPreviewError error)
        : base($"The playlist preview failed: {error}.") => Error = error;

    public PlaylistPreviewError Error { get; }
}

/// <summary>Reads a public or unlisted YouTube playlist without playing or saving it.</summary>
public static class PlaylistPreview
{
    /// <summary>The current entries. Runs yt-dlp and waits for it, so stay off the UI thread.</summary>
    /// <param name="dataDirectory">The app's absolute session data directory.</param>
    /// <exception cref="PlaylistPreviewException">The entries could not be read.</exception>
    /// <exception cref="OperationCanceledException">Cancelled.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe IReadOnlyList<PlaylistEntry> Read(
        string dataDirectory, string url, CancellationToken cancellation = default)
    {
        var directoryText = Utf8Text.EncodeAbsolutePath(dataDirectory, nameof(dataDirectory));
        var urlText = Utf8Text.Encode(url, nameof(url));
        OkpCore.EnsureLoaded();

        using var preview = NativeMethods.okp_playlist_preview_new();
        // Disposed before the handle, and that waits for a callback already running.
        using var registration = cancellation.Register(() => NativeMethods.okp_playlist_preview_cancel(preview));
        fixed (byte* directory = directoryText, page = urlText)
        {
            using var reply = NativeMethods.okp_playlist_preview_request(preview, directory, page);
            var result = reply.IsInvalid
                ? default
                : CoreJson.Decode(reply.Read(), PlaylistJson.Default.JsonElement);
            if (result.ValueKind == JsonValueKind.Array)
                return CoreJson.Decode(result, PlaylistJson.Default.IReadOnlyListPlaylistEntry);

            // A cancelled lookup gives no reply, or reports the playlist as unavailable.
            cancellation.ThrowIfCancellationRequested();
            if (result.ValueKind != JsonValueKind.Object)
                throw CoreJson.Unreadable();
            throw new PlaylistPreviewException(
                CoreJson.Decode(result, PlaylistJson.Default.PlaylistFailurePlaylistPreviewError).Error);
        }
    }
}

// The core counts the fields of a request, so each one has exactly its own.
[JsonPolymorphic(TypeDiscriminatorPropertyName = "op")]
[JsonDerivedType(typeof(LoadPlaylists), "load")]
[JsonDerivedType(typeof(SaveOriginalPlaylist), "saveOriginal")]
[JsonDerivedType(typeof(SavePlaylistSnapshot), "saveSnapshot")]
[JsonDerivedType(typeof(ReplacePlaylistSnapshot), "replaceSnapshot")]
[JsonDerivedType(typeof(RenamePlaylist), "rename")]
[JsonDerivedType(typeof(CheckPlaylistEntries), "refusedEntries")]
[JsonDerivedType(typeof(RemovePlaylist), "remove")]
internal abstract record PlaylistRequest;

internal sealed record LoadPlaylists : PlaylistRequest;

internal sealed record SaveOriginalPlaylist(string Label, string Url) : PlaylistRequest;

internal sealed record SavePlaylistSnapshot(string Label, IReadOnlyList<PlaylistEntry> Entries) : PlaylistRequest;

internal sealed record ReplacePlaylistSnapshot(Guid Id, IReadOnlyList<PlaylistEntry> Entries) : PlaylistRequest;

internal sealed record RenamePlaylist(Guid Id, string Label) : PlaylistRequest;

internal sealed record CheckPlaylistEntries(IReadOnlyList<PlaylistEntry> Entries) : PlaylistRequest;

internal sealed record RemovePlaylist(Guid Id) : PlaylistRequest;

/// <summary>The entries for streams that were open (<c>captureplaylist</c>).</summary>
internal sealed record JellyfinCapturedReply(IReadOnlyList<PlaylistEntry> PlaylistEntries, IReadOnlyList<int>? PlaylistOmitted = null);

/// <summary>Streams for saved entries (<c>prepareplaylist</c>).</summary>
internal sealed record JellyfinPreparedReply(Guid PlaylistBatch, IReadOnlyList<string> PlaylistStreams)
{
    public override string ToString() => nameof(JellyfinPreparedReply);
}

internal sealed record PlaylistFailure<T>(T Error) where T : struct, Enum;

/// <summary>Error codes are camelCase names. A number is not one of them.</summary>
internal sealed class PlaylistErrorConverter<T>()
    : JsonStringEnumConverter<T>(JsonNamingPolicy.CamelCase, allowIntegerValues: false) where T : struct, Enum;

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    AllowOutOfOrderMetadataProperties = true, // the Jellyfin replies sort their fields, so "kind" is not the first
    Converters = [
        typeof(StrictStringConverter),
        typeof(PlaylistErrorConverter<PlaylistLibraryError>),
        typeof(PlaylistErrorConverter<PlaylistPreviewError>),
    ])]
[JsonSerializable(typeof(PlaylistRequest))]
[JsonSerializable(typeof(JsonElement))]
[JsonSerializable(typeof(Guid))]
[JsonSerializable(typeof(IReadOnlyList<int>))]
[JsonSerializable(typeof(IReadOnlyList<PlaylistSource>))]
[JsonSerializable(typeof(IReadOnlyList<SavedPlaylist>))]
[JsonSerializable(typeof(IReadOnlyList<PlaylistEntry>))]
[JsonSerializable(typeof(JellyfinCapturedReply))]
[JsonSerializable(typeof(JellyfinPreparedReply))]
[JsonSerializable(typeof(PlaylistFailure<PlaylistLibraryError>))]
[JsonSerializable(typeof(PlaylistFailure<PlaylistPreviewError>))]
internal sealed partial class PlaylistJson : JsonSerializerContext;
