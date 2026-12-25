using System.Security.Cryptography;
using System.Text;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;
using static OkPlayer.Tests.YouTube.FakeYouTubePage;

namespace OkPlayer.Tests.YouTube;

/// <summary>The subscriptions in the YouTube window, with the real account over a folder of the test and a stand-in
/// for the core's page. Nothing reaches the network, and every cookie is made up.</summary>
public sealed class YouTubeSubscriptionsTests : IDisposable
{
    private sealed class Protector : IDataProtector
    {
        public int Read;
        public Action? Protecting;
        public byte[] Protect(byte[] data)
        {
            Protecting?.Invoke();
            return [.. data.Select(b => (byte)~b)];
        }

        public byte[] Unprotect(byte[] data)
        {
            Interlocked.Increment(ref Read);
            return data.Length == 0 ? throw new CryptographicException() : [.. data.Select(b => (byte)~b)];
        }
    }

    private const string Unreachable = "YouTube could not be reached.";
    private static readonly TimeSpan Limit = TimeSpan.FromSeconds(30);
    private readonly string _folder = SignInSamples.NewFolder();
    private readonly Protector _protector = new();
    private readonly FakeYouTubePage _core = new();
    private readonly List<IDisposable> _open = [];
    private Task _replaced = Task.CompletedTask;
    private long _now = SignInSamples.Now;
    private volatile bool _private;

    public void Dispose()
    {
        foreach (var open in Enumerable.Reverse(_open))
            open.Dispose();
    }

    private YouTubeAccount Account(Func<bool>? forget = null)
    {
        var account = new YouTubeAccount(_folder, _protector, () => _now, () => _private) { ForgetFeed = forget };
        _open.Add(account);
        return account;
    }

    private YouTubeAccount SignedIn(Func<bool>? forget = null)
    {
        var account = Account(forget);
        Assert.True(account.Save(SignInSamples.SignedIn()));
        account.ListsSettled(); // as after its first window
        return account;
    }

    /// <summary>A window: it hears of the account as the real one does.</summary>
    private YouTubeBrowser Window(YouTubeAccount account, bool isPrivate = false, FakeYouTubePage? core = null)
    {
        var browser = new YouTubeBrowser(_ => core ?? _core, isPrivate, () => 12, account);
        account.Replaced += () => _replaced = browser.AccountReplacedAsync();
        _open.Add(browser);
        return browser;
    }

    private void Answer(params string[] ids) => _core.OnFetch = (feed, _) =>
    {
        if (feed == YouTubeBrowser.Subscriptions)
            _core.Feeds[feed] = Of(ids) with { Loaded = true };
        return new YouTubeReply();
    };

    /// <summary>Holds the next request until told to go on, then answers like <see cref="Answer"/>.</summary>
    private (Task Started, ManualResetEventSlim Go) Hold(YouTubeReply? reply = null)
    {
        var (started, go) = (new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously), new ManualResetEventSlim());
        var next = _core.OnFetch;
        _core.OnFetch = (feed, more) =>
        {
            _core.OnFetch = next;
            started.SetResult();
            Assert.True(go.Wait(Limit));
            return reply ?? next(feed, more);
        };
        return (started.Task.WaitAsync(Limit), go);
    }

    private static string[] Shown(YouTubeBrowser browser) => [.. browser.Page!.Items.Select(card => card.Id)];

    private string[] Forgotten => [.. _core.Asked.Where(line => line.StartsWith("forget", StringComparison.Ordinal))];

    private static IReadOnlyList<YouTubeCookie> Saved(YouTubeAccount account)
    {
        using var run = account.Begin();
        return run!.Cookies;
    }

    [Fact]
    public async Task Only_the_subscriptions_are_read_with_the_sign_in()
    {
        var account = SignedIn();
        var browser = Window(account);
        Answer("new");
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Equal(["new"], Shown(browser));
        Assert.Equal((YouTubeFeedAccess.Ready, null, null), (browser.Access, browser.ConnectLabel, browser.Placeholder));

        await browser.OpenChannelAsync("UC1");
        await browser.FilterAsync("jazz");
        await browser.SearchAsync();
        await browser.OpenAsync(YouTubeBrowser.Home);
        await browser.OpenAsync("watch_later");

        Assert.Equal(["subscriptions", "channels", "channel:UC1", "search:jazz"], _core.Sent.Select(sent => sent.Feed));
        Assert.Equal([true, true, false, false], _core.Sent.Select(sent => sent.Account.Count > 0));
        Assert.All(_core.Sent.SelectMany(sent => sent.Account), cookie => Assert.True(YouTubeCookies.IsAccountCookie(cookie)));
    }

    [Fact]
    public async Task Without_a_sign_in_the_viewer_is_asked_to_connect_and_then_sees_the_videos()
    {
        var account = Account();
        var browser = Window(account);
        await browser.RefreshAsync();
        Assert.Contains(YouTubeBrowser.Subscriptions, browser.Links.Select(link => link.Id));

        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Equal((YouTubeFeedAccess.SignedOut, "Connect YouTube\u2026"), (browser.Access, browser.ConnectLabel));
        Assert.Equal("See your subscriptions here", browser.Placeholder?.Title);
        Assert.Empty(_core.Sent);

        Answer("new");
        Assert.True(account.Save(SignInSamples.SignedIn()));
        await _replaced.WaitAsync(Limit);
        Assert.Equal(["new"], Shown(browser));
        Assert.Null(browser.ConnectLabel);

        await browser.OpenAsync(YouTubeBrowser.Home);
        Assert.Null(browser.ConnectLabel);
    }

    [Fact]
    public async Task A_private_session_closes_the_subscriptions_and_does_not_read_the_sign_in()
    {
        var account = SignedIn();
        _private = true;
        int read = _protector.Read;
        var browser = Window(account, isPrivate: true);
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        await browser.ReloadAsync();
        await browser.RetryAsync();

        Assert.Equal("Subscriptions are closed in a private session", browser.Placeholder?.Title);
        Assert.Equal((null, false, false), (browser.ConnectLabel, browser.Busy, browser.CanReload));
        Assert.Equal(YouTubeFeedAccess.Private, account.FeedAccess());
        Assert.Null(account.BeginFeed());
        Assert.Equal(read, _protector.Read);
        Assert.Empty(_core.Sent);
    }

    [Fact]
    public async Task Going_private_stops_a_request_of_the_subscriptions()
    {
        var account = SignedIn();
        var browser = Window(account);
        Answer("late");
        var (started, go) = Hold(new YouTubeReply(Rotated: [SignInSamples.Cookie("SIDCC", "late")]));
        var opening = browser.OpenAsync(YouTubeBrowser.Subscriptions);
        await started;

        _private = true;
        var switching = browser.SetPrivateAsync(true);
        account.PrivateBegan();
        go.Set();
        await Task.WhenAll(opening, switching).WaitAsync(Limit);

        Assert.Equal((YouTubeBrowser.Home, null, null), (browser.Feed, browser.Access, browser.Error));
        Assert.Equal(["subscriptions"], _core.Sent.Select(sent => sent.Feed)); // and not the channels after it
        _private = false;
        Assert.DoesNotContain(Saved(account), cookie => cookie.Name == "SIDCC");
    }

    [Fact]
    public async Task Signing_out_clears_the_list_at_once_and_a_late_answer_does_not_bring_it_back()
    {
        var account = SignedIn();
        var browser = Window(account);
        Answer("mine");
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Equal(["mine"], Shown(browser));

        var (started, go) = Hold(new YouTubeReply(Error: "too late", Rotated: [SignInSamples.Cookie("SAPISID", "late")]));
        var reading = browser.ReloadAsync();
        await started;
        bool cleared = false;
        browser.Changed += () => cleared |= browser.Page is null;

        var result = await Task.Run(() => account.SignOut(Limit)).WaitAsync(Limit); // the request still runs
        Assert.False(go.IsSet);
        Assert.True(result.Complete);
        Assert.True(cleared);
        await _replaced.WaitAsync(Limit);
        Assert.Empty(Shown(browser));
        Assert.Equal("Connect YouTube\u2026", browser.ConnectLabel);
        Assert.Equal(["forget #1"], Forgotten);

        go.Set();
        await reading.WaitAsync(Limit);
        Assert.Empty(Shown(browser));
        Assert.Null(browser.Error);
        Assert.False(account.SignedIn);
    }

    /// <summary>A yt-dlp that is slow to end holds up the sign-out, and not what the viewer sees.</summary>
    [Fact]
    public async Task The_list_goes_before_the_sign_out_is_over()
    {
        var account = SignedIn();
        var browser = Window(account);
        Answer("mine");
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        var lookup = account.Begin()!;
        var gone = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        account.Replaced += () => gone.TrySetResult();

        var signingOut = Task.Run(() => account.SignOut(Limit));
        await gone.Task.WaitAsync(Limit);
        await _replaced.WaitAsync(Limit);
        Assert.Empty(Shown(browser));
        Assert.False(signingOut.IsCompleted);
        lookup.Dispose();
        Assert.True((await signingOut.WaitAsync(Limit)).Complete);
    }

    [Fact]
    public async Task The_saved_lists_go_without_a_window_and_before_another_sign_in_can_be_used()
    {
        var seen = new List<string>();
        YouTubeAccount? account = null;
        account = SignedIn(() =>
        {
            seen.Add(account is null ? "first" : account.FeedAccess().ToString());
            return true;
        });
        Assert.Equal(["first"], seen);
        account.SignOut();
        account.Save(SignInSamples.SignedIn());
        Assert.Equal(["first", "SignedOut", "SignedOut"], seen);

        var closed = account.BeginSignIn()!;
        closed.Cancel();
        Assert.False(closed.Save(SignInSamples.SignedIn()));
        Assert.Equal(3, seen.Count); // an attempt that makes no sign-in takes nothing away

        account.ListsSettled();
        // Signed in over another account: the window forgets that one too.
        var browser = Window(account);
        Answer("theirs");
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        _core.OnFetch = (_, _) => new YouTubeReply(Error: Unreachable);
        account.Save([SignInSamples.Cookie("SAPISID", "other"), SignInSamples.Cookie("LOGIN_INFO", "other")]);
        await _replaced.WaitAsync(Limit);
        Assert.Empty(Shown(browser));
        Assert.Equal(["forget #1"], Forgotten);
        Assert.Equal("other", _core.Sent.Last(sent => sent.Feed == YouTubeBrowser.Subscriptions).Account[0].Value);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task Lists_saved_for_an_account_that_is_not_here_are_never_shown(bool afterPrivate)
    {
        _core.Feeds[YouTubeBrowser.Subscriptions] = Of("somebody") with { Loaded = true };
        _core.Feeds[YouTubeBrowser.Home] = Of("somebody");
        _private = afterPrivate;
        var browser = Window(Account(), isPrivate: afterPrivate);
        if (afterPrivate)
        {
            _private = false;
            await browser.SetPrivateAsync(false);
        }
        else
        {
            await browser.RefreshAsync();
        }
        Assert.Empty(Shown(browser));
        Assert.Equal([afterPrivate ? "forget #1" : "forget #0"], Forgotten);
    }

    [Fact]
    public async Task Lists_of_the_account_that_is_here_stay_from_one_window_to_the_next()
    {
        var account = SignedIn();
        Answer("mine");
        var first = Window(account);
        await first.OpenAsync(YouTubeBrowser.Subscriptions);
        var browser = Window(account);
        var (started, go) = Hold();
        var opening = browser.OpenAsync(YouTubeBrowser.Subscriptions);
        await started;
        await browser.RefreshAsync().WaitAsync(Limit); // the window does not wait for YouTube
        Assert.Equal(["mine"], Shown(browser));
        Assert.True(browser.Busy);
        go.Set();
        await opening.WaitAsync(Limit);
        Assert.Empty(Forgotten);
    }

    /// <summary>The file of the lists was held when the viewer signed in to another account.</summary>
    [Fact]
    public async Task Lists_that_could_not_be_removed_are_not_shown_to_another_account()
    {
        bool held = false;
        var account = SignedIn(() => !held);
        Answer("theirs");
        var first = Window(account);
        await first.OpenAsync(YouTubeBrowser.Subscriptions);
        first.Dispose();
        await first.Idle.WaitAsync(Limit);
        var left = _core.Feeds[YouTubeBrowser.Subscriptions];

        held = true;
        Assert.True(account.Save([SignInSamples.Cookie("SAPISID", "other"), SignInSamples.Cookie("LOGIN_INFO", "other")]));
        var next = new FakeYouTubePage();
        next.Feeds[YouTubeBrowser.Subscriptions] = left;
        next.Feeds[YouTubeBrowser.Home] = left;
        var browser = Window(account, core: next);
        await browser.RefreshAsync();
        Assert.Empty(Shown(browser));
        Assert.Contains("forget #0", next.Asked);
    }

    /// <summary>The page could not read the lists, so it is empty, and could not remove them either.</summary>
    [Fact]
    public async Task Lists_that_are_still_on_the_disk_never_pass_to_the_next_sign_in()
    {
        var account = SignedIn();
        account.Save([SignInSamples.Cookie("SAPISID", "other"), SignInSamples.Cookie("LOGIN_INFO", "other")]);
        _core.OnChange = () => new YouTubeReply(Error: "held");
        var browser = Window(account);
        await browser.RefreshAsync();
        browser.Dispose();
        await browser.Idle.WaitAsync(Limit);
        Assert.Contains($"forget #{ulong.MaxValue}", Forgotten);
        Assert.Equal(YouTubeListsOwner.Another, account.ListsOwner());

        var next = new FakeYouTubePage();
        await Window(account, core: next).RefreshAsync();
        Assert.Contains("forget #0", next.Asked);
        Assert.Equal(YouTubeListsOwner.Ours, account.ListsOwner());
    }

    [Fact]
    public void The_owner_is_named_next_to_the_lists()
    {
        string lists = SignInSamples.NewFolder();
        using var account = new YouTubeAccount(_folder, _protector, () => _now) { ListsFolder = lists };
        Assert.True(account.Save(SignInSamples.SignedIn()));
        account.ListsSettled();
        string file = Assert.Single(Directory.GetFiles(lists));
        Assert.Matches("^[0-9a-f]{32}$", File.ReadAllText(file));
        Assert.Equal(YouTubeListsOwner.Ours, account.ListsOwner());
        File.WriteAllText(file, "from another computer");
        Assert.Equal(YouTubeListsOwner.Another, account.ListsOwner());
    }

    [Fact]
    public void A_sign_out_that_leaves_the_lists_says_so_and_stays_possible()
    {
        bool held = true;
        var account = SignedIn(() => !held);
        Assert.Equal(YouTubeListsOwner.Ours, account.ListsOwner());
        var result = account.SignOut();
        Assert.Equal((true, false, false), (result.AccountGone, result.ListsGone, result.Complete));
        Assert.Equal(YouTubeAccountState.LeftoverFiles, account.State());
        held = false;
        Assert.True(account.SignOut().Complete);
        Assert.Equal(YouTubeAccountState.NotSignedIn, account.State());

        held = true; // no window was open since this sign-in, so there is no list of it to be left
        Assert.True(account.Save(SignInSamples.SignedIn()));
        Assert.True(account.SignOut().Complete);
        Assert.False(account.HasData);
    }

    [Theory]
    [InlineData(".youtube.com", "/", true)]
    [InlineData("www.youtube.com", "/youtubei", true)]
    [InlineData(".youtube.com", "/youtubei/v1/", true)]
    [InlineData(".youtube.com", "/you", false)]
    [InlineData("accounts.youtube.com", "/", false)]
    [InlineData(".google.com", "/", false)]
    public async Task A_cookie_of_another_address_is_not_sent(string domain, string path, bool sent)
    {
        var account = Account();
        account.Save([.. SignInSamples.SignedIn(), SignInSamples.Cookie("probe", domain: domain, path: path)]);
        await Window(account).OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Equal(sent, _core.Sent.First().Account.Any(cookie => cookie.Name == "probe"));
        Assert.Contains(_core.Sent.First().Account, cookie => cookie.Name == "SAPISID");
    }

    [Fact]
    public async Task Cookies_that_YouTube_replaced_are_kept_next_to_those_of_a_lookup()
    {
        var account = SignedIn();
        var browser = Window(account);
        using var lookup = account.Begin()!;
        _core.OnFetch = (feed, _) => new YouTubeReply(Rotated: feed == YouTubeBrowser.Subscriptions
            ? [SignInSamples.Cookie("SIDCC", "from-feed"), SignInSamples.Cookie("foreign", domain: ".example.com")] : []);
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        lookup.Rotated([SignInSamples.Cookie("LOGIN_INFO", "from-lookup")]);

        var saved = Saved(account);
        Assert.Equal(["SAPISID", "LOGIN_INFO", "SID", "SIDCC"], saved.Select(cookie => cookie.Name));
        Assert.Equal(("from-lookup", "from-feed"), (saved[1].Value, saved[3].Value));
        Assert.Contains(_core.Sent.Last().Account, cookie => cookie.Value == "from-feed"); // the channels came after
        Assert.Equal(YouTubeFeedAccess.Ready, account.FeedAccess()); // still for the subscriptions too
        foreach (string file in Directory.GetFiles(_folder).Where(file => !file.EndsWith(".lock")))
            Assert.DoesNotContain("from-", Encoding.Latin1.GetString(File.ReadAllBytes(file)));
    }

    [Fact]
    public void A_late_answer_does_not_undo_a_newer_cookie()
    {
        var account = SignedIn();
        using (var before = account.Begin()!)
            before.Rotated([SignInSamples.Cookie("SIDCC", "first")]);
        using var slow = account.BeginFeed()!;
        using var quick = account.Begin()!;
        quick.Rotated([SignInSamples.Cookie("SIDCC", "newer"), SignInSamples.Cookie("NEW", "newer")]);
        slow.Rotated([SignInSamples.Cookie("SIDCC", "late"), SignInSamples.Cookie("NEW", "late"), SignInSamples.Cookie("LOGIN_INFO", "late")]);
        string Value(string name) => Saved(account).Single(cookie => cookie.Name == name).Value;
        Assert.Equal(("newer", "newer", "late"), (Value("SIDCC"), Value("NEW"), Value("LOGIN_INFO")));

        // The same request goes on from what it brought itself, and of several answers the last one counts.
        slow.Rotated([SignInSamples.Cookie("LOGIN_INFO", "second"), SignInSamples.Cookie("LOGIN_INFO", "third")]);
        Assert.Equal("third", Value("LOGIN_INFO"));
    }

    [Fact]
    public async Task The_viewer_is_told_whose_subscriptions_these_are()
    {
        var browser = Window(SignedIn());
        Answer();
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Contains("channel that was active", browser.Placeholder?.Hint);
        Assert.Null(browser.Banner);
        await browser.OpenChannelAsync("UC1");
        Assert.DoesNotContain("channel that was active", browser.Placeholder?.Hint);

        // The core could not find out: the page says what it has instead, and claims nothing else.
        _core.OnFetch = (feed, _) =>
        {
            _core.Feeds[feed] = Of() with { Loaded = true, AccountNote = "of the personal channel" };
            return new YouTubeReply();
        };
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Equal("of the personal channel", browser.Banner);
        Assert.DoesNotContain("channel that was active", browser.Placeholder?.Hint);
    }

    private const string Brand = "1.0.100000000000000000001.lists";

    [Fact]
    public async Task The_channel_is_kept_with_the_cookies_and_sent_with_the_lists_of_the_account_only()
    {
        var account = SignedIn();
        var browser = Window(account);
        _core.OnFetch = (feed, _) =>
        {
            _core.Feeds[feed] = Of("new") with { Loaded = true };
            return feed == YouTubeBrowser.Subscriptions
                ? new YouTubeReply(AccountChannel: Brand, Rotated: [SignInSamples.Cookie("SIDCC", "new")]) : new YouTubeReply();
        };
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        await browser.OpenChannelAsync("UC1");
        await browser.FilterAsync("jazz");
        await browser.SearchAsync();
        Assert.Equal(["subscriptions", "channels", "channel:UC1", "search:jazz"], _core.Sent.Select(sent => sent.Feed));
        Assert.Equal([null, Brand, null, null], _core.Channels);

        // Cookies that are replaced later do not take it away, and a yt-dlp run does not get it.
        using (var lookup = account.Begin()!)
        {
            Assert.Null(lookup.Channel);
            lookup.Learned("1.0..other");
            lookup.Rotated([SignInSamples.Cookie("SIDCC", "newer")]);
        }
        account.Dispose();
        var again = Account(); // the player starts again
        using (var run = again.BeginFeed()!)
            Assert.Equal((Brand, "newer"), (run.Channel, run.Cookies.Single(cookie => cookie.Name == "SIDCC").Value));
        foreach (string file in Directory.GetFiles(_folder).Where(file => !file.EndsWith(".lock")))
            Assert.DoesNotContain("100000000000000000001", Encoding.Latin1.GetString(File.ReadAllBytes(file)));

        // It ends with its sign-in.
        Assert.True(again.Save(SignInSamples.SignedIn()));
        using (var run = again.BeginFeed()!)
            Assert.Null(run.Channel);
    }

    [Theory]
    [InlineData("signed out")]
    [InlineData("signed in as somebody else")]
    [InlineData("private")]
    public async Task A_channel_that_YouTube_names_too_late_is_not_kept(string meanwhile)
    {
        var account = SignedIn();
        var browser = Window(account);
        var (started, go) = Hold(new YouTubeReply(AccountChannel: Brand));
        var opening = browser.OpenAsync(YouTubeBrowser.Subscriptions);
        await started;
        if (meanwhile == "private")
        {
            _private = true;
            account.PrivateBegan();
        }
        else if (meanwhile == "signed out")
        {
            account.SignOut();
        }
        else
        {
            account.Save([SignInSamples.Cookie("SAPISID", "other"), SignInSamples.Cookie("LOGIN_INFO", "other")]);
        }
        go.Set();
        await opening.WaitAsync(Limit);
        await _replaced.WaitAsync(Limit);
        _private = false;
        if (meanwhile == "signed out")
            Assert.True(account.Save(SignInSamples.SignedIn()));
        using var run = account.BeginFeed()!;
        Assert.Null(run.Channel);
    }

    [Fact]
    public void A_private_session_that_begins_during_a_save_leaves_the_file_as_it_was()
    {
        bool written = false; // a new file next to it, seen at any look at the session
        bool IsPrivate()
        {
            written |= _private && Directory.GetFiles(_folder, "*.tmp").Length > 0;
            return _private;
        }
        var account = new YouTubeAccount(_folder, _protector, () => _now, IsPrivate);
        _open.Add(account);
        Assert.True(account.Save(SignInSamples.SignedIn()));
        string file = Path.Combine(_folder, YouTubeAccount.FileName);
        byte[] before = File.ReadAllBytes(file);
        _protector.Protecting = () => _private = true;
        using (var run = account.BeginFeed()!)
            run.Learned(Brand);
        Assert.True(_private);
        Assert.False(written);
        Assert.Equal(before, File.ReadAllBytes(file));
        Assert.Empty(Directory.GetFiles(_folder, "*.tmp"));
    }

    /// <summary>An account whose file is held at the first try and free at the next one. A folder in the place of the
    /// file stands for the hold.</summary>
    private YouTubeAccount Holding(string held, Action meanwhile)
    {
        Directory.CreateDirectory(Path.Combine(held, "held"));
        var account = new YouTubeAccount(_folder, _protector, () => _now, () => _private)
        {
            Held = () =>
            {
                meanwhile();
                Directory.Delete(held, recursive: true);
            },
        };
        _open.Add(account);
        return account;
    }

    [Fact]
    public void A_private_session_that_begins_while_the_file_is_held_ends_the_save()
    {
        string file = Path.Combine(_folder, YouTubeAccount.FileName);
        int tries = 0;
        var account = Holding(file, () => (_private, tries) = (true, tries + 1));
        Assert.False(account.Save(SignInSamples.SignedIn()));
        Assert.Equal(1, tries);
        Assert.False(Path.Exists(file));
        Assert.Empty(Directory.GetFiles(_folder, "*.tmp"));

        _private = false;
        account.Dispose();
        var next = Holding(file, () => { });
        Assert.True(next.Save(SignInSamples.SignedIn())); // and otherwise the next try saves it
    }

    [Fact]
    public void What_a_save_left_is_removed_also_when_it_is_held_for_a_moment()
    {
        string staged = Path.Combine(_folder, "left.tmp");
        int tries = 0;
        var account = Holding(staged, () => tries++);
        Assert.True(account.Discard(staged));
        Assert.Equal(1, tries);
        Assert.False(Path.Exists(staged));
    }

    [Fact]
    public void A_sign_in_too_large_to_be_read_again_does_not_replace_the_one_there_is()
    {
        var account = SignedIn();
        using (var run = account.Begin()!)
            run.Rotated([SignInSamples.Cookie("SIDCC", new string('x', 1024 * 1024))]);
        Assert.Equal(YouTubeFeedAccess.Ready, account.FeedAccess());
        Assert.Equal(["SAPISID", "LOGIN_INFO", "SID"], Saved(account).Select(cookie => cookie.Name));
        Assert.Empty(Directory.GetFiles(_folder, "*.tmp"));
    }

    [Theory]
    [InlineData("")]
    [InlineData("1.0..a\nSAPISID")]
    public void What_cannot_be_a_channel_is_not_written_next_to_the_cookies(string channel)
    {
        var account = SignedIn();
        using (var run = account.BeginFeed()!)
            run.Learned(channel);
        using var next = account.BeginFeed()!;
        Assert.Null(next.Channel);
        Assert.Equal(["SAPISID", "LOGIN_INFO", "SID"], next.Cookies.Select(cookie => cookie.Name));
    }

    [Fact]
    public async Task A_sign_in_saved_before_there_were_channels_still_reads_the_subscriptions()
    {
        string text = YouTubeCookies.NetscapeText(SignInSamples.SignedIn()) + YouTubeAccount.ForFeeds + "0123abcd\n";
        File.WriteAllBytes(Path.Combine(_folder, YouTubeAccount.FileName), _protector.Protect(Encoding.UTF8.GetBytes(text)));
        File.WriteAllText(Path.Combine(_folder, YouTubeAccount.ListsName), "0123abcd");
        var account = Account();
        var browser = Window(account);
        Answer("mine");
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Equal(["mine"], Shown(browser));
        Assert.Null(_core.Channels.First());
        Assert.Empty(Forgotten);
    }

    [Fact]
    public async Task A_second_player_neither_reads_nor_changes_the_sign_in()
    {
        var first = SignedIn();
        var second = Account();
        int read = _protector.Read;
        _core.Feeds[YouTubeBrowser.Subscriptions] = Of("of the first") with { Loaded = true };
        var browser = Window(second);
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);

        Assert.Equal((YouTubeFeedAccess.OtherPlayer, null), (browser.Access, browser.ConnectLabel));
        Assert.Equal("Your subscriptions are in the other OK Player", browser.Placeholder?.Title);
        Assert.Empty(Shown(browser));
        Assert.Empty(_core.Sent);
        Assert.Null(second.BeginFeed());
        Assert.Equal(read, _protector.Read);
        Assert.Equal("SAPISID-secret", Saved(first)[0].Value);
    }

    [Fact]
    public async Task A_sign_in_that_YouTube_no_longer_accepts_is_said_and_can_be_made_again()
    {
        var account = SignedIn();
        var browser = Window(account);
        await browser.RefreshAsync();
        _core.Feeds[YouTubeBrowser.Subscriptions] = Of("earlier") with { Loaded = true, HasMore = true };
        _core.OnFetch = (_, _) => new YouTubeReply(Error: "from the core", SignedOut: true);
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);

        Assert.Equal(("Your YouTube sign-in has expired", "Sign in again\u2026"), (browser.Error, browser.ConnectLabel));
        Assert.Equal(["earlier"], Shown(browser)); // it is the same viewer's
        Assert.False(browser.CanLoadMore);
        Assert.Equal(["subscriptions"], _core.Sent.Select(sent => sent.Feed));

        // The cookies ran out here: YouTube is not even asked.
        _core.Feeds.Clear();
        _now = SignInSamples.Later + 1;
        await browser.ReloadAsync();
        Assert.Equal(("Your YouTube sign-in has expired", "Sign in again to see new videos of your subscriptions."), browser.Placeholder);
        Assert.Single(_core.Sent);
    }

    [Fact]
    public async Task No_connection_is_not_taken_for_a_lost_sign_in()
    {
        var browser = Window(SignedIn());
        _core.OnFetch = (_, _) => new YouTubeReply(Error: Unreachable);
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Equal((Unreachable, null, (Unreachable, "")), (browser.Error, browser.ConnectLabel, browser.Placeholder!.Value));
        Answer("new");
        await browser.RetryAsync();
        Assert.Equal(["new"], Shown(browser));
    }

    [Fact]
    public async Task A_sign_in_made_for_refused_videos_only_does_not_read_the_subscriptions()
    {
        string text = YouTubeCookies.NetscapeText(SignInSamples.SignedIn()); // as the first version saved it
        File.WriteAllBytes(Path.Combine(_folder, YouTubeAccount.FileName), _protector.Protect(Encoding.UTF8.GetBytes(text)));
        var account = Account();
        var browser = Window(account);
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Equal("Connect YouTube\u2026", browser.ConnectLabel);
        Assert.Empty(_core.Sent);

        using (var lookup = account.Begin()!) // which it still serves, and stays what it was
            lookup.Rotated([SignInSamples.Cookie("SIDCC", "new")]);
        Assert.Equal(YouTubeFeedAccess.SignedOut, account.FeedAccess());

        Assert.True(account.Save(SignInSamples.SignedIn()));
        Assert.Equal(YouTubeFeedAccess.Ready, account.FeedAccess());
    }

    [Fact]
    public async Task A_window_that_closes_ends_what_it_reads_and_keeps_only_the_replaced_cookies()
    {
        var account = SignedIn();
        var browser = Window(account);
        var (started, go) = Hold(new YouTubeReply(Rotated: [SignInSamples.Cookie("SIDCC", "new")]));
        var opening = browser.OpenAsync(YouTubeBrowser.Subscriptions);
        await started;
        browser.Dispose();
        await browser.Idle.WaitAsync(Limit);
        Assert.Contains($"session True #{ulong.MaxValue}", _core.Asked); // the core saves nothing it still gets
        Assert.True(_core.Disposed);
        go.Set();
        await opening.WaitAsync(Limit);
        Assert.Contains(Saved(account), cookie => cookie.Value == "new");
        Assert.Single(_core.Sent);
    }

    [Fact]
    public async Task A_window_that_closes_before_it_hears_of_a_sign_out_leaves_no_lists()
    {
        var account = SignedIn();
        var browser = new YouTubeBrowser(_ => _core, isPrivate: false, () => 12, account); // hears of nothing
        Answer("mine");
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        account.SignOut();
        browser.Dispose();
        await browser.Idle.WaitAsync(Limit);
        Assert.Equal([$"forget #{ulong.MaxValue}"], Forgotten);
    }

    /// <summary>The first answer comes after the sign-out and while the window closes, when the page has no list yet.</summary>
    [Fact]
    public async Task A_first_answer_that_comes_while_the_window_closes_leaves_no_lists()
    {
        var account = Account();
        Assert.True(account.Save(SignInSamples.SignedIn())); // and no window was open since
        var browser = new YouTubeBrowser(_ => _core, isPrivate: false, () => 12, account);
        Answer("mine");
        var (started, go) = Hold();
        var opening = browser.OpenAsync(YouTubeBrowser.Subscriptions);
        await started;
        account.SignOut();
        browser.Dispose();
        await browser.Idle.WaitAsync(Limit);
        string[] asked = [.. _core.Asked];
        Assert.Equal([$"session True #{ulong.MaxValue}", $"forget #{ulong.MaxValue}"], asked[^2..]);
        go.Set();
        await opening.WaitAsync(Limit);
    }

    [Fact]
    public async Task The_channels_of_the_account_are_read_only_when_they_are_old()
    {
        var browser = Window(SignedIn());
        _core.OnFetch = (feed, _) =>
        {
            _core.Feeds[YouTubeBrowser.Subscriptions] = Of("new") with { Loaded = true, ChannelsFresh = feed == "channels" };
            return new YouTubeReply();
        };
        await browser.OpenAsync(YouTubeBrowser.Subscriptions);
        Assert.Equal(["subscriptions", "channels"], _core.Sent.Select(sent => sent.Feed));
        _core.OnFetch = (_, _) => new YouTubeReply();
        await browser.ReloadAsync();
        Assert.Equal(["subscriptions", "channels", "subscriptions"], _core.Sent.Select(sent => sent.Feed));
    }

    /// <summary>The documents of <c>youtube_page.rs</c>, which knows no other fields of a cookie.</summary>
    [Fact]
    public void Cookies_cross_to_the_core_and_back_and_are_never_printed()
    {
        var cookie = SignInSamples.Cookie("SAPISID", httpOnly: true, expires: null);
        var request = new FetchRequest(YouTubeBrowser.Subscriptions, false, 3, [cookie]);
        string sent = Encoding.UTF8.GetString(CoreJson.Encode<YouTubeRequest>(request, YouTubeJson.Default.YouTubeRequest, "feed"));
        Assert.Equal("""
            {"op":"fetch","feed":"subscriptions","more":false,"session":3,"cookies":[{"name":"SAPISID","value":"SAPISID-secret","domain":".youtube.com","path":"/","secure":true,"http_only":true,"expires":null}]}
            """, sent.TrimEnd('\0'));

        var reply = CoreJson.Decode("""
            {"signed":true,"signed_out":true,"error":"x","rotated":[{"name":"SIDCC","value":"SIDCC-secret","domain":".youtube.com",
             "path":"/","secure":true,"http_only":false,"expires":1800003600}]}
            """, YouTubeJson.Default.YouTubeReply);
        Assert.True(reply.SignedOut);
        Assert.Equal(SignInSamples.Cookie("SIDCC"), Assert.Single(reply.Rotated!));
        Assert.DoesNotContain("secret", $"{reply} {request}");

        // The channel of the account goes the same way.
        request = request with { AccountChannel = Brand };
        sent = Encoding.UTF8.GetString(CoreJson.Encode<YouTubeRequest>(request, YouTubeJson.Default.YouTubeRequest, "feed"));
        Assert.Contains($"\"channel\":\"{Brand}\"", sent);
        reply = CoreJson.Decode($$"""{"channel":"{{Brand}}"}""", YouTubeJson.Default.YouTubeReply);
        Assert.Equal(Brand, reply.AccountChannel);
        Assert.DoesNotContain("10000000", $"{reply} {request}");

        var broken = Assert.Throws<ArgumentException>(() => CoreJson.Encode<YouTubeRequest>(
            request with { Cookies = [cookie with { Value = "secret\ud800" }] }, YouTubeJson.Default.YouTubeRequest, "feed"));
        Assert.DoesNotContain("secret", broken.ToString());
    }

    [Fact]
    public void Saved_lists_that_cannot_be_dropped_are_reported()
    {
        Assert.True(YouTubePage.ForgetSaved(isPrivate =>
        {
            Assert.True(isPrivate); // so that it reads none of them first
            return _core;
        }));
        Assert.Equal(["forget #0"], Forgotten);
        Assert.True(_core.Disposed);
        Assert.False(YouTubePage.ForgetSaved(_ => throw new OkpCoreException(OkpCoreFailure.LibraryMissing, "x")));
        int refused = 0;
        _core.OnChange = () => new YouTubeReply(Error: refused++ < 2 ? "held" : null);
        Assert.True(YouTubePage.ForgetSaved(_ => _core)); // held for a moment
        _core.OnChange = () => new YouTubeReply(Error: "held");
        Assert.False(YouTubePage.ForgetSaved(_ => _core));
    }
}
