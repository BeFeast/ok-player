using System.Text.Json;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

public enum YouTubeViewMode { List, Grid }

public enum YouTubeLiveMode { Separate, Hide, Inline }

public enum YouTubeStatusFilter { Unwatched, InProgress, Viewed, All }

public enum YouTubeSortMode { ForMe, Newest, Oldest, DurationAsc, DurationDesc, Viewed }

public enum YouTubeDurationFilter
{
    Any,
    [JsonStringEnumMemberName("quick_under10m")] QuickUnder10M,
    [JsonStringEnumMemberName("standard10_to30m")] Standard10To30M,
    [JsonStringEnumMemberName("deep_dive_over30m")] DeepDiveOver30M,
}

/// <summary>What the viewer can do with a video. All but <see cref="Hide"/> switch between on and off.</summary>
public enum YouTubeMark { Later, Star, Viewed, More, Less, Hide }

public enum YouTubeChannelAction { Pin, Mute }

/// <summary>How the lists are filtered and sorted. The core keeps it.</summary>
public sealed record YouTubePrefs(
    YouTubeViewMode ViewMode, bool RailVisible, bool HideShorts, YouTubeLiveMode LiveMode,
    YouTubeDurationFilter DurationFilter, YouTubeStatusFilter StatusFilter, YouTubeSortMode SortMode, long UpdatedAtUnix);

/// <summary>One video, ready to draw. Ranking, filters and marks belong to the core.</summary>
/// <param name="Duration">In seconds.</param>
/// <param name="Percent">How much was watched, when it was started and not finished.</param>
/// <param name="Taste">1 for more like this, -1 for less.</param>
public sealed record YouTubeCard(
    string Id, string Url, string Title, string? ChannelId, string? Channel, string? Thumbnail, string? Published,
    string? Views, int? Duration, bool Live, bool Premiere, bool Short, bool Viewed, int? Percent, string? Reason,
    bool Later, bool Starred, int Taste, bool Pinned = false, bool Muted = false, IReadOnlyList<string>? Groups = null);

/// <summary>A row of the side list.</summary>
/// <param name="Section"><c>feeds</c>, <c>groups</c>, <c>topics</c>, <c>pinned</c> or <c>channels</c>.</param>
/// <param name="Id">The feed it opens.</param>
/// <param name="Count">Videos not watched yet.</param>
public sealed record YouTubeFeedLink(string Section, string Id, string Title, int Count);

/// <param name="Live">Live videos and premieres, when they are listed apart.</param>
/// <param name="Total">All videos that match, also beyond the limit asked for.</param>
/// <param name="Damaged">The saved lists cannot be read. They are left alone.</param>
/// <param name="Writable">Marks can be changed.</param>
/// <param name="HasMore">YouTube has another page.</param>
/// <param name="Loaded">The list was read from YouTube at some time.</param>
/// <param name="ChannelsFresh">The channels the account subscribes to were read not long ago.</param>
/// <param name="AccountNote">What the viewer should know about whose subscriptions these are.</param>
public sealed record YouTubeFeed(
    string Title, IReadOnlyList<YouTubeCard> Items, IReadOnlyList<YouTubeCard> Live, int Total,
    IReadOnlyList<YouTubeFeedLink> Navigation, YouTubePrefs Prefs, bool Private, bool Damaged, bool Writable,
    bool CanUndo, bool HasMore, bool Loaded, bool SavedTopic, bool ChannelsFresh = false,
    string? AccountNote = null);

/// <param name="Error">Why it failed, for the viewer.</param>
/// <param name="Toast">What was done, for the viewer.</param>
/// <param name="Changed">What was watched makes a difference to the lists.</param>
/// <param name="SignedOut">YouTube did not accept the account, or it is none for a list of subscriptions.</param>
/// <param name="Rotated">Cookies of the account that YouTube replaced. They belong into its store.</param>
/// <param name="AccountChannel">Which channel of the account its lists are of, when the request did not say it. It
/// belongs into the same store, and only the core reads it. Account data, so it is never printed.</param>
public sealed record YouTubeReply(
    string? Error = null, string? Toast = null, bool Changed = false, bool SignedOut = false,
    IReadOnlyList<YouTubeCookie>? Rotated = null,
    [property: JsonPropertyName("channel")] string? AccountChannel = null)
{
    public override string ToString() => $"{nameof(YouTubeReply)} {{ Error = {Error}, Toast = {Toast} }}";
}

/// <summary>The core's YouTube page. Every call may wait for the disk, and <see cref="Fetch"/> for the network.</summary>
public interface IYouTubePage : IDisposable
{
    /// <summary>Everything to draw for a feed, from what is saved.</summary>
    /// <param name="feed"><c>for_me</c>, <c>watch_later</c>, <c>favorites</c>, <c>group:</c>, <c>channel:</c> or
    /// <c>search:</c> with its id or words.</param>
    /// <param name="text">Only videos with this text.</param>
    /// <param name="hour">The local hour, 0 to 23.</param>
    YouTubeFeed View(string feed, string text, int hour, int limit);

    /// <summary>Read a channel, a search or, with an account, <c>subscriptions</c> or their <c>channels</c> from
    /// YouTube.</summary>
    /// <param name="more">The next page of it.</param>
    /// <param name="session">The number of <see cref="SetSession"/>. The core drops a request of an earlier one.</param>
    /// <param name="account">The cookies of the sign-in for this one request, or none. The core sends those of
    /// youtube.com to www.youtube.com only, keeps none, and uses none for a search or in a private session.</param>
    /// <param name="channel">The <see cref="YouTubeReply.AccountChannel"/> kept with these cookies. Without one the
    /// core asks YouTube.</param>
    YouTubeReply Fetch(string feed, bool more, ulong session, IReadOnlyList<YouTubeCookie> account, string? channel = null);

    /// <summary>The account was signed out or replaced: drop every list, here and on the disk, and what is still being
    /// read. The marks of the viewer stay.</summary>
    /// <param name="session">The number from now on, as for <see cref="SetSession"/>.</param>
    YouTubeReply Forget(ulong session);

    /// <summary>Enter or leave a private session.</summary>
    YouTubeReply SetSession(bool privateSession, ulong session);

    YouTubeReply SetPrefs(YouTubePrefs prefs);

    YouTubeReply Mark(string videoId, YouTubeMark mark);

    YouTubeReply Channel(string channelId, YouTubeChannelAction action);

    /// <summary>Put a channel into a group, or take it out.</summary>
    YouTubeReply ToggleGroup(string channelId, string groupId);

    YouTubeReply HideKeyword(string keyword);

    /// <summary>Save a search as a topic, or remove the saved one.</summary>
    YouTubeReply ToggleTopic(string query);

    YouTubeReply Undo();

    /// <summary>The watch history was cleared: forget how far each video got and what was marked viewed, here and on
    /// the disk, also in a private session. The lists of the viewer stay.</summary>
    YouTubeReply ClearWatched();

    /// <summary>A video was watched up to a place. It is kept here only; YouTube is not told.</summary>
    YouTubeReply Progress(string url, double position, double duration, bool finished);
}

/// <summary>
/// The YouTube page of one profile (<c>okp_core::youtube_page</c>). Calls may overlap: a <see cref="Fetch"/>
/// does not hold up the others. Never log a request or a reply.
/// </summary>
public sealed class YouTubePage : IYouTubePage
{
    private readonly YouTubePageHandle _handle;

    /// <param name="directory">The absolute directory with the viewer's lists.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public unsafe YouTubePage(string directory, bool privateSession)
    {
        fixed (byte* path = Utf8Text.EncodeAbsolutePath(directory, nameof(directory)))
        {
            OkpCore.EnsureLoaded();
            _handle = NativeMethods.okp_youtube_new(path, privateSession);
        }
        if (_handle.IsInvalid)
            throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned no YouTube page.");
    }

    public YouTubeFeed View(string feed, string text, int hour, int limit)
    {
        var reply = Request(new ViewRequest(feed, text, hour, limit), nameof(feed));
        return CoreJson.Decode(reply, YouTubeJson.Default.YouTubeFeed);
    }

    public YouTubeReply Fetch(
        string feed, bool more, ulong session, IReadOnlyList<YouTubeCookie> account, string? channel = null) =>
        Send(new FetchRequest(feed, more, session, account, channel), nameof(feed));

    public YouTubeReply Forget(ulong session) => Send(new ForgetRequest(session), nameof(session));

    /// <summary><see cref="IYouTubePage.Forget"/>, again for a while when the file is held, as by a virus scanner. Not
    /// for the UI thread.</summary>
    internal static YouTubeReply Forget(IYouTubePage page, ulong session) => Insist(() => page.Forget(session));

    /// <summary><see cref="IYouTubePage.ClearWatched"/> in the same way.</summary>
    internal static YouTubeReply ClearWatched(IYouTubePage page) => Insist(page.ClearWatched);

    private static YouTubeReply Insist(Func<YouTubeReply> ask)
    {
        for (int attempt = 0; ; attempt++)
        {
            var reply = ask();
            if (reply.Error is null || attempt == 10)
                return reply;
            Thread.Sleep(30);
        }
    }

    /// <summary>Drop the lists saved in a directory, for when no page of it is open.</summary>
    /// <param name="open">Opens the page; the argument says whether the session is private.</param>
    /// <returns>False when they may still be there.</returns>
    public static bool ForgetSaved(Func<bool, IYouTubePage> open)
    {
        try
        {
            using var page = open(true); // which reads no list first
            return Forget(page, 0).Error is null;
        }
        catch (Exception e) when (e is OkpCoreException or ArgumentException)
        {
            return false;
        }
    }

    public YouTubeReply SetSession(bool privateSession, ulong session) =>
        Send(new SessionRequest(privateSession, session), nameof(session));

    public YouTubeReply SetPrefs(YouTubePrefs prefs) => Send(new PrefsRequest(prefs), nameof(prefs));

    public YouTubeReply Mark(string videoId, YouTubeMark mark) => Send(new TriageRequest(mark, videoId), nameof(videoId));

    public YouTubeReply Channel(string channelId, YouTubeChannelAction action) =>
        Send(new ChannelRequest(action == YouTubeChannelAction.Pin ? "pin" : "mute", channelId), nameof(channelId));

    public YouTubeReply ToggleGroup(string channelId, string groupId) =>
        Send(new ChannelRequest("group", channelId, groupId), nameof(channelId));

    public YouTubeReply HideKeyword(string keyword) => Send(new HideKeywordRequest(keyword), nameof(keyword));

    public YouTubeReply ToggleTopic(string query) => Send(new TopicRequest(query), nameof(query));

    public YouTubeReply Undo() => Send(new UndoRequest(), "request");

    public YouTubeReply ClearWatched() => Send(new ClearWatchedRequest(), "request");

    public YouTubeReply Progress(string url, double position, double duration, bool finished) =>
        Send(new ProgressRequest(url, position, duration, finished), nameof(url));

    /// <summary>A request still running finishes before the core frees the page.</summary>
    public void Dispose() => _handle.Dispose();

    private YouTubeReply Send(YouTubeRequest request, string parameter) =>
        CoreJson.Decode(Request(request, parameter), YouTubeJson.Default.YouTubeReply);

    private unsafe string Request(YouTubeRequest request, string parameter)
    {
        fixed (byte* json = CoreJson.Encode(request, YouTubeJson.Default.YouTubeRequest, parameter))
        {
            using var reply = NativeMethods.okp_youtube_request(_handle, json);
            return reply.Read();
        }
    }
}

[JsonPolymorphic(TypeDiscriminatorPropertyName = "op")]
[JsonDerivedType(typeof(SessionRequest), "session")]
[JsonDerivedType(typeof(ViewRequest), "view")]
[JsonDerivedType(typeof(FetchRequest), "fetch")]
[JsonDerivedType(typeof(ForgetRequest), "forget")]
[JsonDerivedType(typeof(PrefsRequest), "prefs")]
[JsonDerivedType(typeof(TriageRequest), "triage")]
[JsonDerivedType(typeof(ChannelRequest), "channel")]
[JsonDerivedType(typeof(HideKeywordRequest), "hide_keyword")]
[JsonDerivedType(typeof(TopicRequest), "topic")]
[JsonDerivedType(typeof(UndoRequest), "undo")]
[JsonDerivedType(typeof(ClearWatchedRequest), "clear_watched")]
[JsonDerivedType(typeof(ProgressRequest), "progress")]
internal abstract record YouTubeRequest;

internal sealed record SessionRequest(bool Private, ulong Session) : YouTubeRequest;

internal sealed record ViewRequest(string Feed, string Text, int Hour, int Limit) : YouTubeRequest;

internal sealed record FetchRequest(
    string Feed, bool More, ulong Session, IReadOnlyList<YouTubeCookie> Cookies,
    [property: JsonPropertyName("channel"), JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)]
    string? AccountChannel = null) : YouTubeRequest
{
    public override string ToString() => $"{nameof(FetchRequest)} {{ Feed = {Feed} }}";
}

internal sealed record ForgetRequest(ulong Session) : YouTubeRequest;

internal sealed record PrefsRequest(YouTubePrefs Prefs) : YouTubeRequest;

internal sealed record TriageRequest(YouTubeMark Action, string VideoId) : YouTubeRequest;

internal sealed record ChannelRequest(string Action, string ChannelId, string? GroupId = null) : YouTubeRequest;

internal sealed record HideKeywordRequest(string Keyword) : YouTubeRequest;

internal sealed record TopicRequest(string Query) : YouTubeRequest;

internal sealed record UndoRequest : YouTubeRequest;

internal sealed record ClearWatchedRequest : YouTubeRequest;

internal sealed record ProgressRequest(string Url, double Position, double Duration, bool Finished) : YouTubeRequest;

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [
        typeof(StrictStringConverter),
        typeof(SnakeCaseEnumConverter<YouTubeViewMode>),
        typeof(SnakeCaseEnumConverter<YouTubeLiveMode>),
        typeof(SnakeCaseEnumConverter<YouTubeStatusFilter>),
        typeof(SnakeCaseEnumConverter<YouTubeSortMode>),
        typeof(SnakeCaseEnumConverter<YouTubeDurationFilter>),
        typeof(SnakeCaseEnumConverter<YouTubeMark>),
    ])]
[JsonSerializable(typeof(YouTubeRequest))]
[JsonSerializable(typeof(YouTubeFeed))]
[JsonSerializable(typeof(YouTubeReply))]
internal sealed partial class YouTubeJson : JsonSerializerContext;
