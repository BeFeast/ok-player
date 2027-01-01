using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Jellyfin;

/// <summary>The requests of <c>okp_core::jellyfin</c> this app sends. The core refuses unknown fields.</summary>
internal static class JellyfinRequests
{
    /// <summary>The core takes at most this many posters at once.</summary>
    public const int ArtworkBatch = 6;

    /// <summary>What the core answers to a request it cannot follow, such as one to play what it has not listed.</summary>
    public const string Refused = "Check the Jellyfin request and try again.";

    public const string Credential = """{"action":"credential"}""";
    public static string Logout(bool explicitSignOut = false, string? directory = null)
    {
        var request = new JsonObject { ["action"] = "logout", ["explicit"] = explicitSignOut };
        if (explicitSignOut && directory is not null)
            request["directory"] = directory;
        return request.ToJsonString();
    }
    public const string Resume = """{"action":"resume","browse":true}""";
    public const string Recent = """{"action":"recent","browse":true}""";
    public const string History = """{"action":"history"}""";
    public const string ClearViewing = """{"action":"clearviewing"}""";

    public static string Login(string server, string username, string password) => new JsonObject
    {
        ["action"] = "login", ["server"] = server, ["username"] = username, ["password"] = password,
    }.ToJsonString();

    public static string Restore(JellyfinSavedSession saved) => new JsonObject
    {
        ["action"] = "restore", ["server"] = saved.Server, ["credential"] = saved.Credential,
    }.ToJsonString();

    /// <summary>The content policy. The core browses a restored sign-in only after it, and lists the libraries.</summary>
    /// <param name="directory">Where the core keeps the viewing history, or null for none.</param>
    /// <param name="retentionDays">0 keeps it forever.</param>
    public static string Visibility(bool privateSession, string? directory = null, int retentionDays = 0)
    {
        var request = new JsonObject
        {
            ["action"] = "visibility", ["show_adult"] = false, ["private_libraries"] = new JsonArray(),
            ["private_session"] = privateSession, ["libraries"] = true,
        };
        if (directory is not null && !privateSession)
            request["viewing"] = new JsonObject { ["directory"] = directory, ["retention_days"] = retentionDays };
        return request.ToJsonString();
    }

    /// <summary>What the player does with an open stream.</summary>
    public static string Observe(string stream, double position, double duration, bool playing, bool stopped, bool finished) =>
        new JsonObject
        {
            ["action"] = "observe", ["stream"] = stream, ["position"] = position, ["duration"] = duration,
            ["playing"] = playing, ["stopped"] = stopped, ["finished"] = finished,
        }.ToJsonString();

    /// <summary>The same request with the number the core gave it.</summary>
    public static string Numbered(string request, ulong ask)
    {
        JsonObject numbered = JsonNode.Parse(request)!.AsObject();
        numbered["ask"] = ask;
        return numbered.ToJsonString();
    }

    // ---- events of a film, for JellyfinClient.FilmEvent ----

    /// <summary>The film begins anew: the viewer opened it, or its turn in the queue came.</summary>
    public static string FilmBegins(string stream) => FilmEvent("begins", stream).ToJsonString();

    /// <summary>It is open, and no private session is on.</summary>
    public static string FilmInPublic(string stream) => FilmEvent("public", stream).ToJsonString();

    /// <summary>It is open in a private session.</summary>
    public static string FilmInPrivate(string stream, double position, bool playing)
    {
        JsonObject film = FilmEvent("private", stream);
        (film["position"], film["playing"]) = (position, playing);
        return film.ToJsonString();
    }

    /// <summary>The viewer cleared the history.</summary>
    /// <param name="directory">Where the places are, or null when none are kept.</param>
    /// <param name="films">The locations that are loaded or parked.</param>
    /// <param name="signedIn">Whoever is signed in keeps the answer whether the server may be told.</param>
    public static string PlacesCleared(string? directory, IEnumerable<string> films, bool signedIn) =>
        new JsonObject
        {
            ["event"] = "cleared", ["directory"] = directory, ["signed_in"] = signedIn,
            ["streams"] = new JsonArray([.. films.Select(film => (JsonNode)film)]),
        }.ToJsonString();

    private static JsonObject FilmEvent(string name, string stream) => new() { ["event"] = name, ["stream"] = stream };

    /// <summary>Whether the core may tell the server about viewing. The core keeps the answer for each account.</summary>
    public static string Consent(bool enabled) =>
        new JsonObject { ["action"] = "consent", ["enabled"] = enabled }.ToJsonString();

    /// <summary>What the core has to find again to play these open streams another day.</summary>
    public static string CapturePlaylist(IEnumerable<string> streams) => new JsonObject
    {
        ["action"] = "captureplaylist", ["streams"] = new JsonArray([.. streams.Select(stream => (JsonNode)stream)]),
    }.ToJsonString();

    public static string PreparePlaylist(IReadOnlyList<PlaylistSource> sources) => new JsonObject
    {
        ["action"] = "prepareplaylist",
        ["sources"] = JsonSerializer.SerializeToNode(sources, PlaylistJson.Default.IReadOnlyListPlaylistSource),
    }.ToJsonString();

    public static string ActivatePlaylist(Guid batch) =>
        new JsonObject { ["action"] = "activateplaylist", ["batch"] = batch }.ToJsonString();

    public static string RetainViewing(int days) =>
        new JsonObject { ["action"] = "retainviewing", ["days"] = days }.ToJsonString();

    /// <param name="music">Of a Music library: its albums, or all songs of one of them by disc and number. The core
    /// allows it nowhere else.</param>
    public static string Children(string root, string parent, long offset, bool music = false)
    {
        var request = new JsonObject
        {
            ["action"] = "children", ["root"] = root, ["parent"] = parent, ["offset"] = offset,
        };
        if (music)
            request["music"] = true;
        return request.ToJsonString();
    }

    /// <summary>Locations for songs of a folder the core has listed to its end.</summary>
    public static string QueueMusic(string root, string parent, IEnumerable<string> ids) => new JsonObject
    {
        ["action"] = "queuemusic", ["root"] = root, ["parent"] = parent,
        ["ids"] = new JsonArray([.. ids.Select(id => (JsonNode)id)]),
    }.ToJsonString();

    public static string Search(string query) => new JsonObject
    {
        ["action"] = "search", ["query"] = query, ["browse"] = true,
    }.ToJsonString();

    public static string Artworks(IEnumerable<string> ids) => new JsonObject
    {
        ["action"] = "artworks", ["ids"] = new JsonArray([.. ids.Select(id => (JsonNode)id)]),
    }.ToJsonString();

    /// <param name="edition">Where the place of the row was kept. The core uses it when no version is chosen.</param>
    public static string Play(string id, string? version, string? edition = null)
    {
        var request = new JsonObject { ["action"] = "play", ["id"] = id };
        if (version is not null)
            request["version"] = version;
        else if (edition is not null)
            request["edition"] = edition;
        return request.ToJsonString();
    }
}

/// <summary>A film, an episode or another video.</summary>
/// <param name="Position">Where the viewer stopped, in seconds; 0 in a private session.</param>
/// <param name="Progress">From 0 to 1.</param>
/// <param name="Edition">Of a title with several editions, the one the place was kept in on this computer. Opaque.</param>
public sealed record JellyfinVideo(
    string Id, string Title, string Kind, long? Year = null, string? Series = null, long? Season = null,
    long? Episode = null, string? Overview = null, double Duration = 0, double Position = 0, double Progress = 0,
    bool Artwork = false, bool Played = false, string? Edition = null);

/// <summary>A row of a library: a folder, a video, a song, or something this app cannot open, such as a photo.</summary>
/// <param name="Artists">Of a song or an album.</param>
/// <param name="Year">Of a song or an album.</param>
/// <param name="Duration">Of a song, in seconds.</param>
public sealed record JellyfinEntry(
    string Id, string Title, string Kind, bool Folder = false, string? Collection = null, bool Artwork = false,
    JellyfinVideo? Video = null, IReadOnlyList<string>? Artists = null, long? Year = null, double? Duration = null)
{
    /// <summary>It plays in the music queue.</summary>
    public bool IsSong => !Folder && Video is null && Kind is "Audio" or "AudioBook";

    /// <summary>A Music library, which is shown as its albums.</summary>
    internal bool IsMusicLibrary => string.Equals(Collection, "music", StringComparison.OrdinalIgnoreCase);

    internal static JellyfinEntry Of(JellyfinVideo video) =>
        new(video.Id, video.Title, video.Kind, Artwork: video.Artwork, Video: video);
}

/// <summary>One edition of a title that has several.</summary>
/// <param name="Label">Container, height, length and size.</param>
public sealed record JellyfinVersion(string Id, string Label);

internal sealed record JellyfinUserReply(string User);

/// <param name="Viewing">The core keeps a viewing history for this account.</param>
/// <param name="Writable">It can be saved.</param>
/// <param name="Sync">The viewer agreed to tell the server.</param>
/// <param name="RevokePending">The viewer took that back, but it could not be saved.</param>
/// <param name="PlaylistProfile">Whose titles a saved playlist may hold now, or null for nobody's.</param>
internal sealed record JellyfinLibrariesReply(
    IReadOnlyList<JellyfinEntry> Libraries, bool Viewing = false, bool Writable = false, bool Sync = false,
    bool RevokePending = false, string? PlaylistProfile = null);

internal sealed record JellyfinItemsReply(IReadOnlyList<JellyfinVideo> Items);

/// <summary>The shelves of the home page with the places kept on this computer.</summary>
public sealed record JellyfinHome(IReadOnlyList<JellyfinVideo> Continuing, IReadOnlyList<JellyfinVideo> Recent);

internal sealed record JellyfinHistoryReply(JellyfinHome Home);

/// <param name="Reported">False when the server was not told, because the file or its place there changed.</param>
/// <param name="Watching">With an error: this place was not saved, but the core still follows the film.</param>
/// <param name="Unknown">With an error: the core does not follow this stream any more, as after a new content policy or once
/// its place was cleared. That is no failure.</param>
internal sealed record JellyfinObserveReply(
    bool Saved = false, bool? Reported = null, bool Watching = false, bool Unknown = false);

internal sealed record JellyfinConsentReply(bool Sync = false, bool RevokePending = false);

/// <param name="NextOffset">Where the next page starts, or null after the last one.</param>
internal sealed record JellyfinChildrenReply(IReadOnlyList<JellyfinEntry> Entries, long? NextOffset = null);

internal sealed record JellyfinStreamsReply(IReadOnlyList<string> Streams)
{
    public override string ToString() => nameof(JellyfinStreamsReply);
}

internal sealed record JellyfinImagesReply(IReadOnlyDictionary<string, byte[]> Images);

internal sealed record JellyfinCredentialReply(string Server, string Credential)
{
    public override string ToString() => nameof(JellyfinCredentialReply);
}

/// <param name="ResumeAt">Where the viewer stopped in this very file, in seconds. The core sets it when it keeps a
/// viewing history.</param>
/// <param name="Version">The version it found for the edition that was asked for.</param>
internal sealed record JellyfinPlayReply(
    string? Stream = null, bool CanResume = false, IReadOnlyList<JellyfinVersion>? Versions = null,
    double? ResumeAt = null, string? Version = null)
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
[JsonSerializable(typeof(JellyfinStreamsReply))]
[JsonSerializable(typeof(JellyfinImagesReply))]
[JsonSerializable(typeof(JellyfinCredentialReply))]
[JsonSerializable(typeof(JellyfinPlayReply))]
[JsonSerializable(typeof(JellyfinHistoryReply))]
[JsonSerializable(typeof(JellyfinObserveReply))]
[JsonSerializable(typeof(JellyfinConsentReply))]
[JsonSerializable(typeof(JellyfinSavedSession))]
internal sealed partial class JellyfinContract : JsonSerializerContext;
