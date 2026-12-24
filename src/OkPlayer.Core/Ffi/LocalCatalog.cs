using System.Text.Json;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

public enum LocalVideoKind
{
    Movie,
    Episode,

    /// <summary>The name does not say.</summary>
    File,
}

/// <summary>A folder the viewer chose. Nothing is said about whether it is there.</summary>
public sealed record ChosenFolder(string Path, bool Online);

/// <summary>Which folders are chosen. Reads and writes the settings file, so stay off the UI thread.</summary>
public interface IChosenFolders : IDisposable
{
    /// <exception cref="LocalCatalogException">The list cannot be read. The file stays as it is.</exception>
    IReadOnlyList<ChosenFolder> Folders();

    /// <summary>Add a folder that does not overlap another.</summary>
    /// <returns>The list as it is now.</returns>
    /// <exception cref="LocalCatalogException">The core refused it.</exception>
    IReadOnlyList<ChosenFolder> Choose(string path);

    /// <summary>Take a folder off the list. Its files stay.</summary>
    /// <param name="path">As <see cref="ChosenFolder.Path"/> has it.</param>
    /// <returns>The list as it is now.</returns>
    /// <exception cref="LocalCatalogException">The core refused it.</exception>
    IReadOnlyList<ChosenFolder> Forget(string path);

    /// <summary>In a private session the list can be read but not changed.</summary>
    void SetPrivate(bool enabled);
}

/// <param name="Online">Whether descriptions for its files may be looked up online.</param>
/// <param name="Available">It is there now, and still the folder that was added.</param>
/// <param name="Partial">Some of it could not be read.</param>
public sealed record LocalFolder(string Path, bool Online, bool Available, bool Partial);

/// <param name="LookupTitle">What <see cref="LocalCatalog.Details"/> would send; null when it may not.</param>
/// <param name="FilmHint">Equal for files that may be editions of one film.</param>
public sealed record LocalVideo(
    string Path, string Filename, string Title, LocalVideoKind Kind, int? Year, string? LookupTitle, string? FilmHint);

/// <param name="Items">The videos of every folder, in natural title order.</param>
public sealed record LocalVideos(IReadOnlyList<LocalFolder> Folders, IReadOnlyList<LocalVideo> Items, bool Partial);

/// <param name="Poster">A JPEG.</param>
public sealed record LocalVideoDetails(string Overview, IReadOnlyList<string> Cast, byte[]? Poster = null);

/// <summary>The core did not carry out a catalog request. The message is meant for the viewer.</summary>
public sealed class LocalCatalogException(string message) : Exception(message);

/// <summary>
/// The video folders of one profile (<c>okp_core::local_catalog</c>). It starts private: until
/// <see cref="SetPrivate"/> says otherwise it only scans and checks. Requests wait for each other and read the
/// disk, so stay off the UI thread.
/// </summary>
public sealed class LocalCatalog : IChosenFolders
{
    private readonly LocalCatalogHandle _handle;
    private readonly Lock _gate = new();
    private readonly Lock _privacyGate = new();

    /// <param name="configDirectory">The profile's absolute settings directory.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public unsafe LocalCatalog(string configDirectory)
    {
        fixed (byte* directory = Utf8Text.EncodeAbsolutePath(configDirectory, nameof(configDirectory)))
        {
            OkpCore.EnsureLiveMpv();
            _handle = LiveMpvMethods.okp_local_catalog_new(directory);
        }
        if (_handle.IsInvalid)
            throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned no local catalog.");
    }

    /// <summary>Whether the file name marks an episode, such as S01E02 or 1x02.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe bool IsEpisode(string path)
    {
        fixed (byte* text = Utf8Text.Encode(path, nameof(path)))
        {
            OkpCore.EnsureLiveMpv();
            return LiveMpvMethods.okp_is_episode_path(text);
        }
    }

    /// <summary>Start or end a private session. Does not wait for a running request, which then fails unless it
    /// only reads.</summary>
    public void SetPrivate(bool enabled)
    {
        lock (_privacyGate)
            LiveMpvMethods.okp_local_catalog_set_private(_handle, enabled);
    }

    public IReadOnlyList<ChosenFolder> Folders() => Chosen(new ListFolders());

    public IReadOnlyList<ChosenFolder> Choose(string path) => Chosen(new ChooseFolder(path));

    public IReadOnlyList<ChosenFolder> Forget(string path) => Chosen(new ForgetFolder(path));

    /// <exception cref="LocalCatalogException">The folder list cannot be read.</exception>
    public LocalVideos Scan() => Videos(new ScanCatalog());

    /// <summary>Add a folder that does not overlap another, and scan.</summary>
    /// <exception cref="LocalCatalogException">The core refused it.</exception>
    public LocalVideos Add(string path, bool online) => Videos(new AddFolder(path, online));

    /// <summary>Forget a folder, and scan. Its files stay.</summary>
    /// <param name="path">As <see cref="LocalFolder.Path"/> has it.</param>
    /// <exception cref="LocalCatalogException">The core refused it.</exception>
    public LocalVideos Remove(string path) => Videos(new RemoveFolder(path));

    /// <summary>Allow or forbid online descriptions for a folder, and scan.</summary>
    /// <param name="path">As <see cref="LocalFolder.Path"/> has it.</param>
    /// <exception cref="LocalCatalogException">The core refused it.</exception>
    public LocalVideos SetOnline(string path, bool online) => Videos(new SetFolderPermission(path, online));

    /// <summary>Look a video up online by its <see cref="LocalVideo.LookupTitle"/>.</summary>
    /// <exception cref="LocalCatalogException">Not allowed, not found, or no connection.</exception>
    public LocalVideoDetails Details(string path) =>
        CoreJson.Decode(Request(new GetVideoDetails(path), nameof(path)), LocalCatalogJson.Default.LocalDetailsReply).Details;

    /// <summary>Make sure a video is still there and in one of the folders.</summary>
    /// <exception cref="LocalCatalogException">It is not.</exception>
    public void Check(string path)
    {
        if (!CoreJson.Decode(Request(new CheckVideo(path), nameof(path)), LocalCatalogJson.Default.LocalCheckReply).Available)
            throw CoreJson.Unreadable();
    }

    /// <summary>A request still running finishes before the core frees the catalog.</summary>
    public void Dispose() => _handle.Dispose();

    private IReadOnlyList<ChosenFolder> Chosen(LocalCatalogRequest request) =>
        CoreJson.Decode(Request(request, "path"), LocalCatalogJson.Default.ChosenFoldersReply).Folders;

    private LocalVideos Videos(LocalCatalogRequest request) =>
        CoreJson.Decode(Request(request, "path"), LocalCatalogJson.Default.LocalVideos);

    private unsafe JsonElement Request(LocalCatalogRequest request, string parameter)
    {
        fixed (byte* json = CoreJson.Encode(request, LocalCatalogJson.Default.LocalCatalogRequest, parameter))
        {
            string text;
            lock (_gate)
            {
                using var reply = LiveMpvMethods.okp_local_catalog_request(_handle, json);
                text = reply.Read();
            }
            var result = CoreJson.Decode(text, LocalCatalogJson.Default.JsonElement);
            if (CoreJson.Decode(result, LocalCatalogJson.Default.LocalCatalogFailure).Error is { } error)
                throw new LocalCatalogException(error);
            return result;
        }
    }
}

// The core refuses unknown fields, so each request has exactly its own.
[JsonPolymorphic(TypeDiscriminatorPropertyName = "action")]
[JsonDerivedType(typeof(ScanCatalog), "scan")]
[JsonDerivedType(typeof(AddFolder), "add")]
[JsonDerivedType(typeof(RemoveFolder), "remove")]
[JsonDerivedType(typeof(SetFolderPermission), "permission")]
[JsonDerivedType(typeof(GetVideoDetails), "details")]
[JsonDerivedType(typeof(CheckVideo), "check")]
[JsonDerivedType(typeof(ListFolders), "folders")]
[JsonDerivedType(typeof(ChooseFolder), "choose")]
[JsonDerivedType(typeof(ForgetFolder), "forget")]
internal abstract record LocalCatalogRequest;

internal sealed record ScanCatalog : LocalCatalogRequest;

internal sealed record AddFolder(string Path, bool Online) : LocalCatalogRequest;

internal sealed record RemoveFolder(string Path) : LocalCatalogRequest;

internal sealed record SetFolderPermission(string Path, bool Online) : LocalCatalogRequest;

internal sealed record GetVideoDetails(string Path) : LocalCatalogRequest;

internal sealed record CheckVideo(string Path) : LocalCatalogRequest;

internal sealed record ListFolders : LocalCatalogRequest;

internal sealed record ChooseFolder(string Path) : LocalCatalogRequest;

internal sealed record ForgetFolder(string Path) : LocalCatalogRequest;

internal sealed record ChosenFoldersReply(IReadOnlyList<ChosenFolder> Folders);

internal sealed record LocalCatalogFailure(string? Error = null);

internal sealed record LocalDetailsReply(LocalVideoDetails Details);

internal sealed record LocalCheckReply(bool Available);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(StrictStringConverter), typeof(SnakeCaseEnumConverter<LocalVideoKind>)])]
[JsonSerializable(typeof(JsonElement))]
[JsonSerializable(typeof(LocalCatalogRequest))]
[JsonSerializable(typeof(LocalCatalogFailure))]
[JsonSerializable(typeof(LocalVideos))]
[JsonSerializable(typeof(ChosenFoldersReply))]
[JsonSerializable(typeof(LocalDetailsReply))]
[JsonSerializable(typeof(LocalCheckReply))]
internal sealed partial class LocalCatalogJson : JsonSerializerContext;
