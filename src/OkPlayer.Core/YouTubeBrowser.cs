using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

/// <summary>
/// What the YouTube window shows: one feed of the core's page. Only the subscriptions use the viewer's sign-in, and
/// only when they are opened or read again; everything else goes without. Call it from the UI thread; the core works
/// on others. Requests start in the order they were made, but a list that is being read from YouTube does
/// not hold up the rest. Nothing here throws: a failure ends up in <see cref="Error"/> or <see cref="Notified"/>.
/// </summary>
public sealed class YouTubeBrowser : IDisposable
{
    /// <summary>The feed a window starts with.</summary>
    public const string Home = "for_me";

    public const string Subscriptions = "subscriptions";

    internal const int Batch = 60;

    /// <summary>The channels the account subscribes to: no feed to open, but rows of the side list.</summary>
    private const string Channels = "channels";

    private const string SearchPrefix = "search:";
    private const string ChannelPrefix = "channel:";
    private const string NotLoaded = "Could not load YouTube";
    private const string NotSaved = "Could not save YouTube changes";
    private const string Expired = "Your YouTube sign-in has expired";

    private readonly Func<bool, IYouTubePage> _open;
    private readonly Func<int> _hour;
    private readonly bool _openPrivate;
    private readonly IYouTubeFeedSignIn? _account;
    private Task _queue = Task.CompletedTask;
    private IYouTubePage? _core; // used and set only inside the queue
    private int _limit = Batch;
    private bool _loadingMore;
    private bool _disposed;

    // The newest of each kind wins; an answer to an older one is dropped.
    private int _viewing;
    private int _loading;
    private ulong _session;
    private volatile bool _hadLists; // of the account; the page may still hold or save some
    private ulong? _readingChannels; // the session they are being read in

    /// <param name="open">Opens the core's page; the argument says whether the session is private.</param>
    /// <param name="hour">The local hour, which the core ranks by.</param>
    /// <param name="account">The sign-in for the subscriptions. Without one there are none.</param>
    public YouTubeBrowser(
        Func<bool, IYouTubePage> open, bool isPrivate, Func<int>? hour = null, IYouTubeFeedSignIn? account = null)
    {
        (_open, _openPrivate, IsPrivate, _account) = (open, isPrivate, isPrivate, account);
        _hour = hour ?? (() => DateTime.Now.Hour);
    }

    /// <summary>Something to draw changed.</summary>
    public event Action? Changed;

    /// <summary>A short message for the viewer about something they did.</summary>
    public event Action<string>? Notified;

    public string Feed { get; private set; } = Home;

    /// <summary>The feed as the core last described it, or null before the first answer.</summary>
    public YouTubeFeed? Page { get; private set; }

    /// <summary>Only videos with this text are listed. <see cref="SearchAsync"/> looks for it on YouTube.</summary>
    public string Text { get; private set; } = "";

    /// <summary>YouTube is being asked for the current feed.</summary>
    public bool Busy { get; private set; }

    /// <summary>There is nothing to say about the current feed yet.</summary>
    public bool Waiting => Busy || (Page is null && Error is null && CoreProblem is null);

    /// <summary>Why the current feed could not be read. <see cref="RetryAsync"/> asks again.</summary>
    public string? Error { get; private set; }

    /// <summary>Why there is no page at all. Asking again would not help.</summary>
    public string? CoreProblem { get; private set; }

    public bool IsPrivate { get; private set; }

    /// <summary>What the last look at the subscriptions found of the sign-in. Null before one.</summary>
    public YouTubeFeedAccess? Access { get; private set; }

    /// <summary>What a button that opens the sign-in window says, or null when signing in would not help the current
    /// feed.</summary>
    public string? ConnectLabel => Feed != Subscriptions || IsPrivate || Busy || CoreProblem is not null ? null : Access switch
    {
        YouTubeFeedAccess.SignedOut => "Connect YouTube\u2026",
        YouTubeFeedAccess.Expired => "Sign in again\u2026",
        _ => null,
    };

    public bool IsSearch => Feed.StartsWith(SearchPrefix, StringComparison.Ordinal);

    /// <summary>The words the current feed was searched with, or none.</summary>
    public string Query => IsSearch ? Feed[SearchPrefix.Length..] : "";

    public bool CanSearch => CoreProblem is null && Text.Trim().Length > 0;

    /// <summary>The feed comes from YouTube. The others are lists of the viewer.</summary>
    public bool CanReload => IsSearch || Feed.StartsWith(ChannelPrefix, StringComparison.Ordinal)
        || (Feed == Subscriptions && _account is not null && !IsPrivate);

    public bool Writable => Page?.Writable == true;

    /// <summary>More videos are here already.</summary>
    public bool CanShowMore => Page is { } page && page.Total > page.Items.Count + page.Live.Count;

    /// <summary>YouTube has more videos.</summary>
    public bool CanLoadMore => CanReload && !CanShowMore && Page?.HasMore == true
        && (Feed != Subscriptions || Access == YouTubeFeedAccess.Ready);

    /// <summary>The side list. Without an account to ask for, subscriptions are left out while they are empty.</summary>
    public IReadOnlyList<YouTubeFeedLink> Links => Page is null ? []
        : [.. Page.Navigation.Where(link => link.Id != Subscriptions || _account is not null || link.Count > 0 || Feed == link.Id)];

    /// <summary>A heading and a hint in place of the videos, or null when there are some.</summary>
    public (string Title, string Hint)? Placeholder
    {
        get
        {
            if (CoreProblem is not null)
                return null;
            if (Feed == Subscriptions && IsPrivate)
                return ("Subscriptions are closed in a private session",
                    "A private session does not use your YouTube sign-in. To see your subscriptions, turn Private session off.");
            if (Page is { Total: > 0 })
                return null;
            if (Waiting)
                return ("Loading videos\u2026", "");
            if (Error is not null)
                return (Error, ConnectLabel is null ? "" : "Sign in again to see new videos of your subscriptions.");
            if (Feed == Subscriptions && Unavailable is { } reason)
                return reason;
            if (Feed == Home || (Feed == Subscriptions && _account is null))
                return ("Discover videos", "Enter a topic above to search YouTube.");
            return ("No matching videos", Feed.StartsWith("group:", StringComparison.Ordinal)
                ? "Add channels to this group from a video\u2019s menu."
                : "Try another filter or refresh the list."
                    + (Feed == Subscriptions && Page?.AccountNote is null
                        ? " These are the subscriptions of the channel that was active on YouTube when you signed in." : ""));
        }
    }

    private (string Title, string Hint)? Unavailable => Access switch
    {
        YouTubeFeedAccess.SignedOut => ("See your subscriptions here",
            "Connect YouTube to see new videos of the channels you subscribe to. Search and channels work without it."),
        YouTubeFeedAccess.OtherPlayer => ("Your subscriptions are in the other OK Player",
            "Another OK Player that is already running has the YouTube sign-in. Open YouTube there."),
        YouTubeFeedAccess.StorageUnavailable => ("Subscriptions are not available",
            "The YouTube sign-in cannot be used: OK Player cannot write to its folder."),
        _ => null,
    };

    /// <summary>What to know about the page as a whole, or null.</summary>
    public string? Banner => Page?.Damaged == true
        ? "Your local YouTube data could not be read. Changes are paused."
        : IsPrivate ? "Private session. Account feeds are off, and nothing is saved. Search works without signing in."
        : Page?.AccountNote;

    /// <summary>Draw the current feed from what is saved.</summary>
    public async Task RefreshAsync()
    {
        var (request, feed, text, limit) = (++_viewing, Feed, Text, _limit);
        var page = await AskAsync(() => InOrder(core => core.View(feed, text, _hour(), limit)));
        if (_disposed || request != _viewing)
            return;
        if (page is not null)
            Page = page;
        else
            Error ??= NotLoaded;
        Changed?.Invoke();
    }

    public Task FilterAsync(string text)
    {
        if (text == Text)
            return Task.CompletedTask;
        (Text, _limit) = (text, Batch);
        return RefreshAsync();
    }

    /// <summary>Open a row of the side list, a channel or a search.</summary>
    public async Task OpenAsync(string feed)
    {
        _loading++; // what the feed left behind still gets saved, but no longer says anything here
        (Feed, Text, _limit, Error, Busy) = (feed, "", Batch, null, false);
        if (CanReload)
            await LoadAsync(more: false);
        else
            await RefreshAsync();
    }

    public Task OpenChannelAsync(string channelId) => OpenAsync(ChannelPrefix + channelId);

    /// <summary>Search YouTube for <see cref="Text"/>. Without words nothing happens.</summary>
    public Task SearchAsync() => CanSearch ? OpenAsync(SearchPrefix + Text.Trim()) : Task.CompletedTask;

    /// <summary>Read the current feed again.</summary>
    public Task ReloadAsync() => CanReload ? LoadAsync(more: false) : RefreshAsync();

    /// <summary>Repeat what <see cref="Error"/> is about.</summary>
    public Task RetryAsync()
    {
        if (CanReload)
            return LoadAsync(_loadingMore);
        Error = null;
        return RefreshAsync();
    }

    public Task ShowMoreAsync()
    {
        if (CanShowMore)
        {
            _limit += Batch;
            return RefreshAsync();
        }
        if (!CanLoadMore || Busy)
            return Task.CompletedTask;
        _limit += Batch;
        return LoadAsync(more: true);
    }

    public Task MarkAsync(YouTubeCard card, YouTubeMark mark) => ChangeAsync(core => core.Mark(card.Id, mark));

    public Task ChannelAsync(string channelId, YouTubeChannelAction action) =>
        ChangeAsync(core => core.Channel(channelId, action));

    /// <param name="group">A row of the side list from the section <c>groups</c>.</param>
    public Task ToggleGroupAsync(string channelId, YouTubeFeedLink group) =>
        ChangeAsync(core => core.ToggleGroup(channelId, GroupId(group)));

    public static bool InGroup(YouTubeCard card, YouTubeFeedLink group) => card.Groups?.Contains(GroupId(group)) == true;

    public Task HideKeywordAsync(string keyword) =>
        keyword.Trim().Length == 0 ? Task.CompletedTask : ChangeAsync(core => core.HideKeyword(keyword));

    /// <summary>Save the current search as a topic, or remove it.</summary>
    public Task ToggleTopicAsync()
    {
        string query = Query;
        return query.Length == 0 ? Task.CompletedTask : ChangeAsync(core => core.ToggleTopic(query));
    }

    public Task UndoAsync() => ChangeAsync(core => core.Undo());

    public Task SetPrefsAsync(Func<YouTubePrefs, YouTubePrefs> change)
    {
        if (Page is not { } page)
            return Task.CompletedTask;
        var prefs = change(page.Prefs);
        if (prefs == page.Prefs)
            return Task.CompletedTask;
        _viewing++; // an answer from before this choice would take it back
        Page = page with { Prefs = prefs };
        _limit = Batch;
        return ChangeAsync(core => core.SetPrefs(prefs));
    }

    /// <summary>The player watched a video up to a place. A failure stays silent: nobody asked for this.</summary>
    public async Task WatchedAsync(string url, double position, double duration, bool finished)
    {
        if (IsPrivate)
            return;
        var reply = await AskAsync(() => InOrder(core => core.Progress(url, position, duration, finished)));
        if (!_disposed && reply is { Changed: true })
            await RefreshAsync();
    }

    /// <summary>The watch history was cleared.</summary>
    /// <returns>False when what was watched may still be saved.</returns>
    public async Task<bool> ClearWatchedAsync()
    {
        var reply = await AskAsync(() => InOrder(core => YouTubePage.ClearWatched(core)));
        if (!_disposed)
            await RefreshAsync();
        return reply is { Error: null };
    }

    /// <summary>The private session was switched on or off: start over, and let nothing asked before show up.</summary>
    public async Task SetPrivateAsync(bool isPrivate)
    {
        if (isPrivate == IsPrivate)
            return;
        ulong session = ++_session;
        _loading++;
        _viewing++;
        (IsPrivate, Feed, Page, Text, _limit, Error, Busy, Access) = (isPrivate, Home, null, "", Batch, null, false, null);
        Changed?.Invoke();
        var told = AskAsync(() => InOrder(core =>
        {
            var reply = core.SetSession(isPrivate, session);
            if (!isPrivate)
                DropUnowned(core, session); // the saved lists were read again
            return reply;
        }));
        await RefreshAsync();
        await told;
    }

    /// <summary>The viewer signed out or in: nothing of the account before stays, here or on the disk, and an answer
    /// that is still on its way does not bring it back.</summary>
    public async Task AccountReplacedAsync()
    {
        if (_disposed)
            return;
        ulong session = ++_session;
        _loading++;
        _viewing++;
        (Page, _limit, Error, Busy, Access) = (null, Batch, null, false, null);
        Changed?.Invoke();
        var told = AskAsync(() => InOrder(core => Forget(core, session)));
        await (CanReload ? LoadAsync(more: false) : RefreshAsync());
        if (await told is { Error: { } problem } && !_disposed && session == _session)
            Notified?.Invoke(problem);
    }

    /// <summary>What still runs finishes on its own and is dropped. A list of several pages stops at the next
    /// one.</summary>
    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;
        bool wasPrivate = IsPrivate;
        _queue = _queue.ContinueWith(_ =>
        {
            try
            {
                // A window that is gone hears of no sign-out, so what it still reads must not be saved from now on.
                if (_core is null)
                    return;
                _core.SetSession(privateSession: true, ulong.MaxValue);
                if (!wasPrivate)
                    DropUnowned(_core, ulong.MaxValue, _hadLists); // it may have closed before it heard of one
            }
            catch (OkpCoreException) { /* the page goes in any case */ }
            finally
            {
                _core?.Dispose();
            }
        }, TaskScheduler.Default);
    }

    /// <summary>Ends when everything asked in order so far has been answered.</summary>
    internal Task Idle => _queue;

    private static string GroupId(YouTubeFeedLink group) => group.Id["group:".Length..];

    private async Task LoadAsync(bool more)
    {
        var (request, session, feed) = (++_loading, _session, Feed);
        (Busy, Error, _loadingMore) = (true, null, more);
        Changed?.Invoke();
        if (!more)
            _ = RefreshAsync(); // what was saved of it earlier, meanwhile
        var answer = await ReadAsync(feed, more, session);
        if (_disposed || request != _loading)
            return;
        if (feed == Subscriptions)
            Access = answer?.Access;
        Error = answer switch
        {
            { Access: YouTubeFeedAccess.Expired } => Expired,
            { Access: not (null or YouTubeFeedAccess.Ready) } => null, // the placeholder says it
            _ => answer?.Reply is { } reply ? reply.Error : NotLoaded,
        };
        await RefreshAsync();
        if (_disposed || request != _loading)
            return;
        Busy = false; // only now, so that the list is never shown as empty in between
        Changed?.Invoke();
        if (feed == Subscriptions && !more && Error is null && Access == YouTubeFeedAccess.Ready && Page?.ChannelsFresh == false)
            await ReadChannelsAsync();
    }

    /// <summary>Fill the side list with the channels of the account. A failure stays silent: the videos are here.</summary>
    private async Task ReadChannelsAsync()
    {
        ulong session = _session;
        if (_readingChannels == session)
            return;
        _readingChannels = session;
        var answer = await ReadAsync(Channels, more: false, session);
        if (_disposed || session != _session)
            return;
        _readingChannels = null;
        if (answer?.Reply is { Error: null })
            await RefreshAsync();
    }

    /// <param name="Access">What there was of a sign-in, for a list that needs one.</param>
    private sealed record Answer(YouTubeReply? Reply, YouTubeFeedAccess? Access = null);

    /// <summary>Ask YouTube. Only the lists of the account take the sign-in.</summary>
    private Task<Answer?> ReadAsync(string feed, bool more, ulong session) => AskAsync(async () =>
    {
        var core = await InOrder(core => core);
        if (feed is not (Subscriptions or Channels) || _account is not { } account)
            return new Answer(await Task.Run(() => core.Fetch(feed, more, session, [])));
        var answer = await Task.Run(() => ReadAccount(core, account, feed, more, session));
        if (answer.Reply is null && session == _session)
            await InOrder(core =>
            {
                DropUnowned(core, session);
                return core;
            });
        return answer;
    });

    private Answer ReadAccount(IYouTubePage core, IYouTubeFeedSignIn account, string feed, bool more, ulong session)
    {
        using var run = account.BeginFeed();
        if (run is null)
            return new Answer(null, account.FeedAccess());
        // The request cannot be called back and leaves nothing on the disk, so a sign-out need not wait for it.
        using var stopped = run.Stopped.Register(run.Dispose);
        if (!run.Allowed)
            return new Answer(null, account.FeedAccess());
        _hadLists = true;
        var reply = core.Fetch(feed, more, session,
            [.. run.Cookies.Where(cookie => YouTubeCookies.BelongsTo(cookie, "www.youtube.com", "/youtubei/v1/browse"))],
            run.Channel);
        // Both are dropped there unless it is still the same sign-in.
        if (reply.Rotated is { Count: > 0 } rotated)
            run.Rotated(rotated);
        if (reply.AccountChannel is { } channel)
            run.Learned(channel);
        return new Answer(reply with { Rotated = null, AccountChannel = null }, reply.SignedOut ? YouTubeFeedAccess.Expired : YouTubeFeedAccess.Ready);
    }

    private bool HasLists(IYouTubePage core)
    {
        var saved = core.View(Subscriptions, "", _hour(), 0);
        return saved.Loaded || saved.Navigation.Any(link => link.Section == Channels);
    }

    /// <summary>Lists that another sign-in read are never shown: a sign-out or a new sign-in could not remove them, or
    /// they belong to the other player that runs, which reads its own again. Inside the queue only.</summary>
    /// <param name="has">Whether the page had lists, when it has let go of them since.</param>
    private void DropUnowned(IYouTubePage core, ulong session, bool has = false)
    {
        if (_account?.FeedAccess() is null or YouTubeFeedAccess.Private)
            return;
        var owner = _account.ListsOwner();
        _hadLists |= owner == YouTubeListsOwner.Ours;
        // An empty page proves nothing about the disk: the file may have been held when it was read, or when it was
        // to be removed. So lists of another go in any case, and are settled only once the disk has let go of them.
        if (owner == YouTubeListsOwner.Another || (owner == YouTubeListsOwner.Unknown && (has || HasLists(core))))
            Forget(core, session);
    }

    private YouTubeReply Forget(IYouTubePage core, ulong session)
    {
        var reply = YouTubePage.Forget(core, session);
        if (reply.Error is null)
            _account?.ListsSettled();
        return reply;
    }

    private async Task ChangeAsync(Func<IYouTubePage, YouTubeReply> change)
    {
        ulong session = _session;
        var reply = await AskAsync(() => InOrder(change));
        if (_disposed || session != _session)
            return;
        if ((reply is null ? NotSaved : reply.Error ?? reply.Toast) is { } message && CoreProblem is null)
            Notified?.Invoke(message);
        await RefreshAsync();
    }

    /// <summary>Null when the core gave no answer.</summary>
    private async Task<T?> AskAsync<T>(Func<Task<T>> ask) where T : class
    {
        try
        {
            return await ask();
        }
        catch (OkpCoreException e)
        {
            if (e.Failure != OkpCoreFailure.InvalidResponse)
                CoreProblem = e.Failure == OkpCoreFailure.LibraryMissing
                    ? $"YouTube needs {OkpCore.LibraryFileName}, which is missing. Reinstall OK Player."
                    : $"YouTube needs {OkpCore.LibraryFileName}, which does not work here. Reinstall OK Player.";
            return null;
        }
        catch (Exception e) when (e is ArgumentException or ObjectDisposedException)
        {
            return null; // text that is not valid Unicode, or the window closed
        }
    }

    private Task<T> InOrder<T>(Func<IYouTubePage, T> ask)
    {
        var before = _queue;
        var asked = Task.Run(async () =>
        {
            await before;
            if (_core is null)
            {
                _core = _open(_openPrivate);
                if (!_openPrivate)
                    DropUnowned(_core, 0);
            }
            return ask(_core);
        });
        _queue = asked.ContinueWith(_ => { }, CancellationToken.None, TaskContinuationOptions.ExecuteSynchronously, TaskScheduler.Default);
        return asked;
    }
}
