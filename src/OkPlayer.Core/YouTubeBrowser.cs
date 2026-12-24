using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

/// <summary>
/// What the YouTube window shows: one feed of the core's page, without an account. Call it from the UI thread; the
/// core works on others. Requests start in the order they were made, but a list that is being read from YouTube does
/// not hold up the rest. Nothing here throws: a failure ends up in <see cref="Error"/> or <see cref="Notified"/>.
/// </summary>
public sealed class YouTubeBrowser : IDisposable
{
    /// <summary>The feed a window starts with.</summary>
    public const string Home = "for_me";

    internal const int Batch = 60;

    private const string SearchPrefix = "search:";
    private const string ChannelPrefix = "channel:";
    private const string NotLoaded = "Could not load YouTube";
    private const string NotSaved = "Could not save YouTube changes";

    private readonly Func<bool, IYouTubePage> _open;
    private readonly Func<int> _hour;
    private readonly bool _openPrivate;
    private Task _queue = Task.CompletedTask;
    private IYouTubePage? _core; // used and set only inside the queue
    private int _limit = Batch;
    private bool _loadingMore;
    private bool _disposed;

    // The newest of each kind wins; an answer to an older one is dropped.
    private int _viewing;
    private int _loading;
    private ulong _session;

    /// <param name="open">Opens the core's page; the argument says whether the session is private.</param>
    /// <param name="hour">The local hour, which the core ranks by.</param>
    public YouTubeBrowser(Func<bool, IYouTubePage> open, bool isPrivate, Func<int>? hour = null)
    {
        (_open, _openPrivate, IsPrivate) = (open, isPrivate, isPrivate);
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

    public bool IsSearch => Feed.StartsWith(SearchPrefix, StringComparison.Ordinal);

    /// <summary>The words the current feed was searched with, or none.</summary>
    public string Query => IsSearch ? Feed[SearchPrefix.Length..] : "";

    public bool CanSearch => CoreProblem is null && Text.Trim().Length > 0;

    /// <summary>The feed comes from YouTube. The others are lists of the viewer.</summary>
    public bool CanReload => IsSearch || Feed.StartsWith(ChannelPrefix, StringComparison.Ordinal);

    public bool Writable => Page?.Writable == true;

    /// <summary>More videos are here already.</summary>
    public bool CanShowMore => Page is { } page && page.Total > page.Items.Count + page.Live.Count;

    /// <summary>YouTube has more videos.</summary>
    public bool CanLoadMore => CanReload && !CanShowMore && Page?.HasMore == true;

    /// <summary>The side list. Subscriptions need an account, so they are left out while they are empty.</summary>
    public IReadOnlyList<YouTubeFeedLink> Links =>
        Page is null ? [] : [.. Page.Navigation.Where(link => link.Id != "subscriptions" || link.Count > 0 || Feed == link.Id)];

    /// <summary>A heading and a hint in place of the videos, or null when there are some.</summary>
    public (string Title, string Hint)? Placeholder
    {
        get
        {
            if (CoreProblem is not null || Page is { Total: > 0 })
                return null;
            if (Waiting)
                return ("Loading videos\u2026", "");
            if (Error is not null)
                return (Error, "");
            if (Feed is Home or "subscriptions")
                return ("Discover videos", "Enter a topic above to search YouTube.");
            return ("No matching videos", Feed.StartsWith("group:", StringComparison.Ordinal)
                ? "Add channels to this group from a video\u2019s menu."
                : "Try another filter or refresh the list.");
        }
    }

    /// <summary>What to know about the page as a whole, or null.</summary>
    public string? Banner => Page?.Damaged == true
        ? "Your local YouTube data could not be read. Changes are paused."
        : IsPrivate ? "Private session. Account feeds are off, and nothing is saved. Search works without signing in." : null;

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

    /// <summary>The private session was switched on or off: start over, and let nothing asked before show up.</summary>
    public async Task SetPrivateAsync(bool isPrivate)
    {
        if (isPrivate == IsPrivate)
            return;
        ulong session = ++_session;
        _loading++;
        _viewing++;
        (IsPrivate, Feed, Page, Text, _limit, Error, Busy) = (isPrivate, Home, null, "", Batch, null, false);
        Changed?.Invoke();
        var told = AskAsync(() => InOrder(core => core.SetSession(isPrivate, session)));
        await RefreshAsync();
        await told;
    }

    /// <summary>What still runs finishes on its own and is dropped.</summary>
    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;
        _queue = _queue.ContinueWith(_ => _core?.Dispose(), TaskScheduler.Default);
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
        var reply = await AskAsync(async () =>
        {
            var core = await InOrder(core => core);
            return await Task.Run(() => core.Fetch(feed, more, session));
        });
        if (_disposed || request != _loading)
            return;
        Error = reply is null ? NotLoaded : reply.Error;
        await RefreshAsync();
        if (_disposed || request != _loading)
            return;
        Busy = false; // only now, so that the list is never shown as empty in between
        Changed?.Invoke();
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
            return ask(_core ??= _open(_openPrivate));
        });
        _queue = asked.ContinueWith(_ => { }, CancellationToken.None, TaskContinuationOptions.ExecuteSynchronously, TaskScheduler.Default);
        return asked;
    }
}
