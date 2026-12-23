namespace OkPlayer.Core.Jellyfin;

public enum JellyfinPageKind { Home, Folder, Search }

/// <param name="Title">A heading, or null when the page has only one list.</param>
public sealed record JellyfinSection(string? Title, IReadOnlyList<JellyfinEntry> Entries);

/// <summary>One step of the way through the libraries. It keeps its rows and its place while it is covered.</summary>
public sealed class JellyfinPage
{
    private readonly List<JellyfinEntry> _entries = [];
    private readonly HashSet<string> _seen = [];

    internal JellyfinPage(JellyfinPageKind kind, string title, string? root = null, string? parent = null)
        => (Kind, Title, Root, Parent) = (kind, title, root, parent);

    public JellyfinPageKind Kind { get; }

    /// <summary>The name of the folder, or the words searched for.</summary>
    public string Title { get; }

    public IReadOnlyList<JellyfinSection> Sections { get; internal set; } = [];

    public bool Loading { get; internal set; }

    public string? Error { get; internal set; }

    /// <summary>The server has more rows.</summary>
    public bool HasMore => NextOffset is not null;

    /// <summary>Nothing was found, as opposed to not looked for yet.</summary>
    public bool IsEmpty => !Loading && Error is null && !HasMore && Sections.All(section => section.Entries.Count == 0);

    /// <summary>The id of the row at the top of the view. The view sets it before it leaves the page.</summary>
    public string? Anchor { get; set; }

    internal string? Root { get; }
    internal string? Parent { get; }
    internal long? NextOffset { get; set; }

    /// <summary>Add rows, each only once. Returns how many were new.</summary>
    internal int Append(IEnumerable<JellyfinEntry> entries)
    {
        int before = _entries.Count;
        _entries.AddRange(entries.Where(entry => _seen.Add(entry.Id)));
        Sections = [new JellyfinSection(null, _entries.ToArray())];
        return _entries.Count - before;
    }
}

/// <summary>
/// Where the viewer is in the Jellyfin libraries: home, folders inside folders, a search on top. Back returns to
/// the page as it was left, without asking the server. Call it from the UI thread. Failures end up in
/// <see cref="JellyfinPage.Error"/> or <see cref="Notice"/>.
/// </summary>
public sealed class JellyfinBrowser : IDisposable
{
    /// <summary>A page whose rows are all hidden is followed by the next one, this many times.</summary>
    private const int MaxEmptyPages = 8;

    private readonly JellyfinService _service;
    private readonly Func<bool> _canPlay;
    private readonly List<JellyfinPage> _pages = [NewHome()];
    private int _playRequest;

    /// <param name="canPlay">Whether the player can open an <c>okpjellyfin://</c> location.</param>
    public JellyfinBrowser(JellyfinService service, Func<bool> canPlay)
    {
        (_service, _canPlay) = (service, canPlay);
        _service.Changed += Restart;
        _service.ViewingSaved += RefreshShelves;
        if (_service.User is not null)
            Restart();
    }

    /// <summary>The page, its rows or a message changed.</summary>
    public event Action? Changed;

    public JellyfinPage Current => _pages[^1];

    public bool CanGoBack => _pages.Count > 1;

    public bool CanPlay => _canPlay();

    /// <summary>A message about something other than the current page.</summary>
    public string? Notice { get; private set; }

    /// <summary>Loading that nobody asked for directly, such as home after a sign-in.</summary>
    internal Task Background { get; private set; } = Task.CompletedTask;

    public void DismissNotice()
    {
        Notice = null;
        Changed?.Invoke();
    }

    /// <summary>Open a folder of the current page.</summary>
    public async Task OpenAsync(JellyfinEntry folder)
    {
        if (!folder.Folder)
            return;
        string root = Current.Root ?? folder.Id; // home lists the libraries themselves
        var page = new JellyfinPage(JellyfinPageKind.Folder, folder.Title, root, folder.Id) { NextOffset = 0 };
        Push(page);
        await LoadMoreAsync(page);
    }

    public bool GoBack()
    {
        if (!CanGoBack)
            return false;
        _playRequest++; // a title chosen on the page left behind must not start
        _pages.RemoveAt(_pages.Count - 1);
        Changed?.Invoke();
        return true;
    }

    /// <summary>Search all libraries. New words replace the results; no words return to the page below.</summary>
    public async Task SearchAsync(string query)
    {
        query = query.Trim();
        bool searching = Current.Kind == JellyfinPageKind.Search;
        if (query.Length == 0)
        {
            if (searching)
                GoBack();
            return;
        }
        if (searching && Current.Title == query && Current.Error is null)
            return;
        if (searching)
            _pages.RemoveAt(_pages.Count - 1);
        var page = new JellyfinPage(JellyfinPageKind.Search, query);
        Push(page);
        await FillSearchAsync(page);
    }

    /// <summary>Load the next rows of the current page, if there are any.</summary>
    public Task LoadMoreAsync() => LoadMoreAsync(Current);

    /// <summary>Repeat what failed on the current page.</summary>
    public Task RetryAsync() => Current.Kind switch
    {
        JellyfinPageKind.Home => FillHomeAsync(Current),
        JellyfinPageKind.Search => FillSearchAsync(Current),
        _ => LoadMoreAsync(Current),
    };

    /// <summary>Ask for a stream to play. Null when it failed, or when the viewer has moved on.</summary>
    /// <param name="version">One of the editions an earlier answer offered.</param>
    public async Task<JellyfinPlayResult?> PlayAsync(JellyfinVideo video, string? version = null)
    {
        Notice = null;
        int request = ++_playRequest;
        if (!CanPlay)
        {
            Notice = PlaybackUnavailable;
            Changed?.Invoke();
            return null;
        }
        try
        {
            var result = await _service.PlayAsync(video, version);
            return request == _playRequest ? result : null;
        }
        catch (OperationCanceledException)
        {
            return null;
        }
        catch (JellyfinException e)
        {
            if (request == _playRequest)
                Notice = e.Message;
            Changed?.Invoke();
            return null;
        }
    }

    /// <summary>Shown as long as <see cref="CanPlay"/> is false.</summary>
    public const string PlaybackUnavailable =
        "OK Player can browse Jellyfin here but cannot play from it. Reinstalling OK Player may help.";

    public void Dispose()
    {
        _service.Changed -= Restart;
        _service.ViewingSaved -= RefreshShelves;
    }

    private static JellyfinPage NewHome() => new(JellyfinPageKind.Home, "Home");

    private void Push(JellyfinPage page)
    {
        _playRequest++;
        Notice = null;
        _pages.Add(page);
        Changed?.Invoke();
    }

    private void Restart()
    {
        _playRequest++;
        Notice = null;
        _pages.Clear();
        _pages.Add(NewHome());
        Changed?.Invoke();
        if (_service.User is not null)
            Background = FillHomeAsync(Current);
    }

    private Task FillHomeAsync(JellyfinPage page) => LoadAsync(page, async () =>
    {
        // The libraries are known. Shelves come below them, so nothing moves under the pointer.
        page.Sections = Shelves(("Libraries", _service.Libraries));
        Changed?.Invoke();
        var resume = (await _service.ContinueWatchingAsync()).Select(JellyfinEntry.Of).ToArray();
        page.Sections = Shelves(("Libraries", _service.Libraries), ("Continue watching", resume));
        Changed?.Invoke();
        var recent = (await _service.RecentAsync()).Select(JellyfinEntry.Of).ToArray();
        page.Sections = Shelves(("Libraries", _service.Libraries), ("Continue watching", resume), ("Recently added", recent));
        Changed?.Invoke();
        await ShowPlacesAsync(page);
    });

    /// <summary>Put the places kept on this computer on the shelves, which so far say what the server knows.</summary>
    private async Task ShowPlacesAsync(JellyfinPage page)
    {
        if (await _service.HomeAsync() is { } home)
            page.Sections = Shelves(("Libraries", _service.Libraries),
                ("Continue watching", [.. home.Continuing.Select(JellyfinEntry.Of)]),
                ("Recently added", [.. home.Recent.Select(JellyfinEntry.Of)]));
    }

    /// <summary>A film was stopped. Home shows it at its new place, also when it is covered by another page.</summary>
    private void RefreshShelves()
    {
        if (_pages[0] is { Loading: false } home)
            Background = RefreshAsync(home);

        async Task RefreshAsync(JellyfinPage page)
        {
            try
            {
                await ShowPlacesAsync(page);
                Changed?.Invoke();
            }
            catch (Exception e) when (e is JellyfinException or OperationCanceledException)
            {
                // The shelves stay as they are.
            }
        }
    }

    private static JellyfinSection[] Shelves(params (string Title, IReadOnlyList<JellyfinEntry> Entries)[] shelves) =>
        [.. shelves.Where(shelf => shelf.Entries.Count > 0).Select(shelf => new JellyfinSection(shelf.Title, shelf.Entries))];

    private Task FillSearchAsync(JellyfinPage page) => LoadAsync(page, async () =>
        page.Append((await _service.SearchAsync(page.Title)).Select(JellyfinEntry.Of)));

    private Task LoadMoreAsync(JellyfinPage page) => !page.HasMore ? Task.CompletedTask : LoadAsync(page, async () =>
    {
        for (int i = 0; i < MaxEmptyPages && page.NextOffset is { } offset; i++)
        {
            var (entries, next) = await _service.ChildrenAsync(page.Root!, page.Parent!, offset);
            page.NextOffset = next;
            if (page.Append(entries) > 0)
                break;
        }
    });

    private async Task LoadAsync(JellyfinPage page, Func<Task> load)
    {
        if (page.Loading)
            return;
        (page.Loading, page.Error) = (true, null);
        Changed?.Invoke();
        try
        {
            await load();
        }
        catch (OperationCanceledException)
        {
            // The account or the private session changed: the page is gone.
        }
        catch (JellyfinException e)
        {
            page.Error = e.Message;
            if (!_pages.Contains(page) && e.Kind == JellyfinFailureKind.AccessDenied)
                Notice = e.Message; // the libraries were read again, which closed the page
        }
        finally
        {
            page.Loading = false;
            Changed?.Invoke();
        }
    }
}
