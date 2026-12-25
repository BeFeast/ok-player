using System.Collections.Concurrent;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Tests.YouTube;

/// <summary>Stands in for the core's page. It notes what it is asked and can hold a fetch back.</summary>
internal sealed class FakeYouTubePage : IYouTubePage
{
    public static readonly YouTubePrefs Prefs = new(YouTubeViewMode.List, true, true, YouTubeLiveMode.Separate,
        YouTubeDurationFilter.Any, YouTubeStatusFilter.Unwatched, YouTubeSortMode.ForMe, 0);

    public readonly ConcurrentQueue<string> Asked = new();
    public readonly ConcurrentDictionary<string, YouTubeFeed> Feeds = new();
    public Func<string, bool, YouTubeReply> OnFetch = (_, _) => new YouTubeReply();
    public readonly ConcurrentQueue<(string Feed, IReadOnlyList<YouTubeCookie> Account)> Sent = new();
    public readonly ConcurrentQueue<string?> Channels = new();
    public Func<YouTubeReply> OnChange = () => new YouTubeReply();
    public YouTubePrefs Saved = Prefs;
    public volatile bool Disposed;

    public string[] Fetches => [.. Asked.Where(line => line.StartsWith("fetch", StringComparison.Ordinal))];

    public static YouTubeCard Video(string id) => new(id, "https://www.youtube.com/watch?v=" + id, "Video " + id, "UC1",
        "Channel", null, "2 days ago", "1K views", 125, false, false, false, false, null, null, false, false, 0);

    public static YouTubeFeed Of(params string[] ids) => new("Title", [.. ids.Select(Video)], [], ids.Length,
        [new("feeds", "for_me", "For Me", 0), new("feeds", "subscriptions", "Subscriptions", 0),
         new("feeds", "watch_later", "Watch Later", 0), new("groups", "group:news", "News", 0)],
        Prefs, false, false, true, false, false, true, false);

    public YouTubeFeed View(string feed, string text, int hour, int limit)
    {
        Asked.Enqueue($"view {feed} '{text}' {limit}");
        var page = Feeds.GetValueOrDefault(feed) ?? Of() with { Loaded = false };
        return page with { Items = [.. page.Items.Take(limit)], Prefs = Saved };
    }

    public YouTubeReply Fetch(string feed, bool more, ulong session, IReadOnlyList<YouTubeCookie> account, string? channel = null)
    {
        Channels.Enqueue(channel);
        Sent.Enqueue((feed, account));
        Asked.Enqueue($"fetch {feed}{(more ? " more" : "")} #{session}");
        return OnFetch(feed, more);
    }

    public YouTubeReply Forget(ulong session)
    {
        Feeds.Clear();
        return Change($"forget #{session}");
    }

    public YouTubeReply SetSession(bool privateSession, ulong session) => Change($"session {privateSession} #{session}");

    public YouTubeReply SetPrefs(YouTubePrefs prefs)
    {
        Saved = prefs;
        return Change("prefs");
    }

    public YouTubeReply Mark(string videoId, YouTubeMark mark) => Change($"mark {videoId} {mark}");
    public YouTubeReply Channel(string channelId, YouTubeChannelAction action) => Change($"channel {channelId} {action}");
    public YouTubeReply ToggleGroup(string channelId, string groupId) => Change($"group {channelId} {groupId}");
    public YouTubeReply HideKeyword(string keyword) => Change($"hide {keyword}");
    public YouTubeReply ToggleTopic(string query) => Change($"topic {query}");
    public YouTubeReply Undo() => Change("undo");
    public YouTubeReply ClearWatched() => Change("clear watched");
    public YouTubeReply Progress(string url, double position, double duration, bool finished) =>
        Change($"progress {url[^1]} {position}/{duration}{(finished ? " finished" : "")}");
    public void Dispose() => Disposed = true;

    private YouTubeReply Change(string line)
    {
        Asked.Enqueue(line);
        return OnChange();
    }
}
