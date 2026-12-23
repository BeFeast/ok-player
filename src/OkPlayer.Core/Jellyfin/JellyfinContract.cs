using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Jellyfin;

/// <summary>The requests of <c>okp_core::jellyfin</c> this app sends. The core refuses unknown fields.</summary>
internal static class JellyfinRequests
{
    /// <summary>The core takes at most this many posters at once.</summary>
    public const int ArtworkBatch = 6;

    public const string Credential = """{"action":"credential"}""";
    public const string Logout = """{"action":"logout"}""";
    public const string Resume = """{"action":"resume","browse":true}""";
    public const string Recent = """{"action":"recent","browse":true}""";

    public static string Login(string server, string username, string password) => new JsonObject
    {
        ["action"] = "login", ["server"] = server, ["username"] = username, ["password"] = password,
    }.ToJsonString();

    public static string Restore(JellyfinSavedSession saved) => new JsonObject
    {
        ["action"] = "restore", ["server"] = saved.Server, ["credential"] = saved.Credential,
    }.ToJsonString();

    /// <summary>The content policy. The core browses a restored sign-in only after it, and lists the libraries.</summary>
    public static string Visibility(bool privateSession) => new JsonObject
    {
        ["action"] = "visibility", ["show_adult"] = false, ["private_libraries"] = new JsonArray(),
        ["private_session"] = privateSession, ["libraries"] = true,
    }.ToJsonString();

    public static string Children(string root, string parent, long offset) => new JsonObject
    {
        ["action"] = "children", ["root"] = root, ["parent"] = parent, ["offset"] = offset,
    }.ToJsonString();

    public static string Search(string query) => new JsonObject
    {
        ["action"] = "search", ["query"] = query, ["browse"] = true,
    }.ToJsonString();

    public static string Artworks(IEnumerable<string> ids) => new JsonObject
    {
        ["action"] = "artworks", ["ids"] = new JsonArray([.. ids.Select(id => (JsonNode)id)]),
    }.ToJsonString();

    public static string Play(string id, string? version)
    {
        var request = new JsonObject { ["action"] = "play", ["id"] = id };
        if (version is not null)
            request["version"] = version;
        return request.ToJsonString();
    }
}

/// <summary>A film, an episode or another video.</summary>
/// <param name="Position">Where the viewer stopped, in seconds; 0 in a private session.</param>
/// <param name="Progress">From 0 to 1.</param>
public sealed record JellyfinVideo(
    string Id, string Title, string Kind, long? Year = null, string? Series = null, long? Season = null,
    long? Episode = null, string? Overview = null, double Duration = 0, double Position = 0, double Progress = 0,
    bool Artwork = false, bool Played = false);

/// <summary>A row of a library: a folder, a video, or something this app cannot open yet, such as a song.</summary>
public sealed record JellyfinEntry(
    string Id, string Title, string Kind, bool Folder = false, string? Collection = null, bool Artwork = false,
    JellyfinVideo? Video = null)
{
    internal static JellyfinEntry Of(JellyfinVideo video) =>
        new(video.Id, video.Title, video.Kind, Artwork: video.Artwork, Video: video);
}

/// <summary>One edition of a title that has several.</summary>
/// <param name="Label">Container, height, length and size.</param>
public sealed record JellyfinVersion(string Id, string Label);

internal sealed record JellyfinUserReply(string User);

internal sealed record JellyfinLibrariesReply(IReadOnlyList<JellyfinEntry> Libraries);

internal sealed record JellyfinItemsReply(IReadOnlyList<JellyfinVideo> Items);

/// <param name="NextOffset">Where the next page starts, or null after the last one.</param>
internal sealed record JellyfinChildrenReply(IReadOnlyList<JellyfinEntry> Entries, long? NextOffset = null);

internal sealed record JellyfinImagesReply(IReadOnlyDictionary<string, byte[]> Images);

internal sealed record JellyfinCredentialReply(string Server, string Credential)
{
    public override string ToString() => nameof(JellyfinCredentialReply);
}

internal sealed record JellyfinPlayReply(
    string? Stream = null, bool CanResume = false, IReadOnlyList<JellyfinVersion>? Versions = null)
{
    public override string ToString() => nameof(JellyfinPlayReply);
}

/// <summary>A sign-in kept for the next start. Only the core reads <paramref name="Credential"/>.</summary>
public sealed record JellyfinSavedSession(string Server, string Credential)
{
    /// <summary>Names no value, so a stray log line cannot leak one.</summary>
    public override string ToString() => nameof(JellyfinSavedSession);

    internal bool IsValid => Credential is { Length: > 0 } && Uri.TryCreate(Server, UriKind.Absolute, out var uri)
        && uri.Scheme == Uri.UriSchemeHttps && uri.Host.Length > 0
        && uri.UserInfo.Length == 0 && uri.Query.Length == 0 && uri.Fragment.Length == 0;
}

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true)]
[JsonSerializable(typeof(JellyfinUserReply))]
[JsonSerializable(typeof(JellyfinLibrariesReply))]
[JsonSerializable(typeof(JellyfinItemsReply))]
[JsonSerializable(typeof(JellyfinChildrenReply))]
[JsonSerializable(typeof(JellyfinImagesReply))]
[JsonSerializable(typeof(JellyfinCredentialReply))]
[JsonSerializable(typeof(JellyfinPlayReply))]
[JsonSerializable(typeof(JellyfinSavedSession))]
internal sealed partial class JellyfinContract : JsonSerializerContext;
