using OkPlayer.Core;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>The YouTube page of the real core. Nothing here reaches the network: the C ABI has no other address
/// for YouTube. None of these needs <c>live-mpv</c>, which the Windows core is built without.</summary>
public sealed class YouTubePageTests : IDisposable
{
    private const string Channel = "UC_x5XG1OV2P6uZZ5FSM9Ttw";
    private readonly string _profile = Directory.CreateTempSubdirectory("okp-youtube-").FullName;

    public void Dispose() => Directory.Delete(_profile, recursive: true);

    private YouTubePage Open(bool isPrivate = false) => new(_profile, isPrivate);

    private static YouTubeFeed View(YouTubePage page, string feed = "for_me") => page.View(feed, "", 12, 60);

    [Fact]
    public void A_new_page_answers_without_live_mpv()
    {
        using var page = Open();
        Assert.Equal(new YouTubeReply(), page.SetSession(privateSession: false, session: 1));

        var feed = View(page);

        Assert.Equal("For Me", feed.Title);
        Assert.Equal(["for_me", "subscriptions", "watch_later", "favorites"],
            feed.Navigation.Where(link => link.Section == "feeds").Select(link => link.Id));
        Assert.Equal((0, true, false, false), (feed.Total, feed.Writable, feed.Private, feed.Loaded));
        Assert.Equal(YouTubeStatusFilter.Unwatched, feed.Prefs.StatusFilter);
    }

    [Fact]
    public void Every_choice_of_filter_and_order_is_kept()
    {
        using var page = Open();
        var prefs = View(page).Prefs;
        var choices = Enum.GetValues<YouTubeDurationFilter>().Select(value => prefs with { DurationFilter = value })
            .Concat(Enum.GetValues<YouTubeStatusFilter>().Select(value => prefs with { StatusFilter = value }))
            .Concat(Enum.GetValues<YouTubeSortMode>().Select(value => prefs with { SortMode = value }))
            .Concat(Enum.GetValues<YouTubeLiveMode>().Select(value => prefs with { LiveMode = value }))
            .Concat(Enum.GetValues<YouTubeViewMode>().Select(value => prefs with { ViewMode = value }))
            .Append(prefs with { HideShorts = false, RailVisible = false });
        foreach (var choice in choices)
        {
            Assert.Null(page.SetPrefs(choice).Error);
            using var next = Open();
            Assert.Equal(choice with { UpdatedAtUnix = 0 }, View(next).Prefs with { UpdatedAtUnix = 0 });
        }
    }

    [Fact]
    public void Topics_and_channels_are_kept_and_undone()
    {
        using (var page = Open())
        {
            Assert.Null(page.ToggleTopic("Джаз 🎷").Error);
            Assert.NotNull(page.Channel(Channel, YouTubeChannelAction.Pin).Toast);
            Assert.NotNull(page.Channel(Channel, YouTubeChannelAction.Mute).Toast);
            Assert.True(View(page).CanUndo);
            Assert.Equal("Undone", page.Undo().Toast);
        }

        using var next = Open();
        var feed = View(next, "search:Джаз 🎷");
        Assert.True(feed.SavedTopic);
        Assert.Contains(feed.Navigation, link => link is { Section: "topics", Title: "джаз 🎷" });
        Assert.Contains(feed.Navigation, link => link.Section == "pinned" && link.Id == "channel:" + Channel);
        string group = feed.Navigation.First(link => link.Section == "groups").Id["group:".Length..];
        Assert.Null(next.ToggleGroup(Channel, group).Error);
        Assert.NotNull(next.ToggleGroup(Channel, "no such group").Error);
        Assert.NotNull(next.HideKeyword("spoiler").Toast);
    }

    [Fact]
    public void A_private_session_writes_nothing()
    {
        using var page = Open(isPrivate: true);
        page.SetPrefs(View(page).Prefs with { HideShorts = false });
        page.ToggleTopic("jazz");
        page.Channel(Channel, YouTubeChannelAction.Pin);

        Assert.True(View(page) is { Private: true, Writable: false, Prefs.HideShorts: false });
        Assert.Empty(Directory.GetFileSystemEntries(_profile));

        page.SetSession(privateSession: false, session: 1);
        Assert.True(View(page) is { Private: false, Writable: true, Prefs.HideShorts: true });
    }

    /// <summary>A search the viewer made before going private must not start after it.</summary>
    [Fact]
    public void A_fetch_of_an_earlier_session_never_starts()
    {
        using var page = Open(isPrivate: true);
        page.SetSession(privateSession: true, session: 2);
        Assert.Equal(new YouTubeReply(), page.Fetch("search:secret", more: false, session: 1, []));
    }

    /// <summary>The core refuses a request it cannot read, so an empty answer also says that it knew the cookies.</summary>
    [Fact]
    public void The_core_reads_the_cookies_of_a_request()
    {
        using var page = Open();
        page.SetSession(privateSession: false, session: 2);
        YouTubeCookie[] account =
        [
            new("SAPISID", "fixture", ".youtube.com", "/", Secure: true, HttpOnly: false, Expires: 4_102_444_800),
            new("LOGIN_INFO", "fixture", ".youtube.com", "/", Secure: true, HttpOnly: true, Expires: null),
        ];
        Assert.Equal(new YouTubeReply(), page.Fetch("subscriptions", more: false, session: 1, account));
    }

    [Fact]
    public void Without_an_account_the_subscriptions_say_so()
    {
        using var page = Open();
        var reply = page.Fetch("subscriptions", more: false, session: 0, []);
        Assert.True(reply.SignedOut);
        Assert.NotNull(reply.Error);
    }

    [Fact]
    public void Forgetting_removes_the_saved_lists_also_when_no_page_is_open()
    {
        string file = Path.Combine(_profile, "youtube-feed-cache.json");
        File.WriteAllText(file, "{\"left\": \"of the account before\"}");
        Assert.True(YouTubePage.ForgetSaved(isPrivate => Open(isPrivate)));
        Assert.DoesNotContain("of the account before", File.ReadAllText(file));

        File.WriteAllText(file, "{\"left\": \"of the account before\"}");
        using var page = Open();
        Assert.Null(page.Forget(1).Error);
        Assert.DoesNotContain("of the account before", File.ReadAllText(file));
        Assert.Equal(new YouTubeReply(), page.Fetch("search:late", more: false, session: 0, []));
    }

    [Fact]
    public void What_the_core_refuses_is_explained()
    {
        using var page = Open();
        Assert.NotNull(page.Mark("unknownvid1", YouTubeMark.Later).Error);
        Assert.NotNull(page.Channel("not a channel", YouTubeChannelAction.Pin).Error);
        Assert.NotNull(page.Fetch("watch_later", more: false, session: 0, []).Error);
        Assert.Throws<OkpCoreException>(() => View(page, "no such feed"));
        Assert.Throws<ArgumentException>("query", () => page.ToggleTopic("\ud800"));
        Assert.Throws<ArgumentException>("directory", () => new YouTubePage("relative", false));
    }

    [Fact]
    public void An_unreadable_file_is_reported_and_left_alone()
    {
        string file = Path.Combine(_profile, "youtube-manager.json");
        File.WriteAllText(file, "{\"version\": 99}");
        using var page = Open();
        Assert.True(View(page) is { Damaged: true, Writable: false });
        page.ToggleTopic("jazz");
        Assert.Equal("{\"version\": 99}", File.ReadAllText(file));
    }

    [Fact]
    public void What_was_watched_is_kept_but_not_in_private()
    {
        const string video = "https://www.youtube.com/watch?v=fixture0001";
        using (var page = Open(isPrivate: true))
            Assert.False(page.Progress(video, 50, 100, finished: false).Changed);
        Assert.Empty(Directory.GetFileSystemEntries(_profile));

        using (var page = Open())
        {
            Assert.True(page.Progress(video, 50, 100, finished: false).Changed);
            Assert.True(page.Progress(video, 100, 100, finished: true).Changed);
            Assert.Equal(new YouTubeReply(), page.Progress("https://example.com/a", 50, 100, finished: false));
        }
        Assert.Contains("fixture0001", File.ReadAllText(Path.Combine(_profile, "youtube-manager.json")));
    }

    [Fact]
    public void Clearing_the_history_forgets_what_was_watched()
    {
        using var page = Open();
        page.Progress("https://www.youtube.com/watch?v=fixture0001", 100, 100, finished: true);
        page.ToggleTopic("jazz");
        Assert.Equal(new YouTubeReply(), page.ClearWatched());
        string saved = File.ReadAllText(Path.Combine(_profile, "youtube-manager.json"));
        Assert.DoesNotContain("fixture0001", saved);
        Assert.Contains("jazz", saved);
    }

    /// <summary>The reply for a video, as <c>youtube_page.rs</c> writes it. One with a video needs the network.</summary>
    [Fact]
    public void A_video_is_understood()
    {
        var card = CoreJson.Decode("""
            {"id":"vidLegacy01","url":"https://www.youtube.com/watch?v=vidLegacy01","title":"Kernel","channel_id":"UC1",
             "channel":"Dev","thumbnail":null,"published":"2 days ago","views":"1K views","duration":3723,"live":false,
             "premiere":false,"short":false,"viewed":false,"percent":40,"reason":null,"later":true,"starred":false,
             "taste":-1,"pinned":true,"muted":false,"groups":["news"]}
            """, YouTubeJson.Default.YouTubeCard);
        Assert.Equal((3723, 40, -1, true, true), (card.Duration, card.Percent, card.Taste, card.Later, card.Pinned));
        Assert.Equal(["news"], card.Groups);
        Assert.Null(card.Thumbnail);
    }

    [Fact]
    public async Task Freeing_the_page_waits_for_requests_that_still_run()
    {
        for (int round = 0; round < 20; round++)
        {
            var page = Open();
            using var started = new CountdownEvent(4);
            var readers = Enumerable.Range(0, 4).Select(_ => Task.Run(() =>
            {
                started.Signal();
                try
                {
                    while (true)
                        View(page);
                }
                catch (ObjectDisposedException)
                {
                    // The page was closed between two requests.
                }
            })).ToArray();
            started.Wait();
            page.Dispose();
            await Task.WhenAll(readers).WaitAsync(TimeSpan.FromSeconds(30));
        }
    }

    [Fact]
    public unsafe void Null_and_bad_utf8_are_refused()
    {
        OkpCore.EnsureLoaded();
        using var none = new YouTubePageHandle();
        fixed (byte* bad = new byte[] { 0xFF, 0 }, undo = "{\"op\":\"undo\"}\0"u8)
        {
            using var forNull = NativeMethods.okp_youtube_new(null, false);
            using var forBad = NativeMethods.okp_youtube_new(bad, false);
            using var ofNone = NativeMethods.okp_youtube_request(none, undo);
            Assert.True(forNull.IsInvalid && forBad.IsInvalid && ofNone.IsInvalid);
        }
    }
}
