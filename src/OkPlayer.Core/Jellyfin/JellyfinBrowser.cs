namespace OkPlayer.Core.Jellyfin;

public enum JellyfinPageKind { Home, Folder, Search }

/// <param name="Title">A heading, or null when the page has only one list.</param>
public sealed record JellyfinSection(string? Title, IReadOnlyList<JellyfinEntry> Entries);

/// <summary>One step of the way through the libraries. It keeps its rows and its place while it is covered.</summary>
public sealed class JellyfinPage
{
    private readonly List<JellyfinEntry> _entries = [];
    private readonly HashSet<string> _seen = [];

    internal JellyfinPage(JellyfinPageKind kind, string title, string? root = null, string? parent = null, bool music = false)
        => (Kind, Title, Root, Parent, Music) = (kind, title, root, parent, music);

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

    /// <summary>In a Music library.</summary>
    internal bool Music { get; }

    /// <summary>The loading that goes on, or the last one.</summary>
    internal Task Work { get; set; } = Task.CompletedTask;

    internal IReadOnlyList<JellyfinEntry> Entries => _entries;
    internal long? NextOffset { get; set; }

    /// <summary>Add rows, each only once. Returns how many were new.</summary>
    internal int Append(IEnumerable<JellyfinEntry> entries)
    {
        int before = _entries.Count;
        _entries.AddRange(entries.Where(entry => _seen.Add(entry.Id)));
        Sections = [new JellyfinSection(null, _entries.ToArray())];
        return _entries.Count - before;
    }

    /// <summary>Take rows away. Without an id, all of them, and they may come again.</summary>
    internal void Remove(string? id = null)
    {
        if (id is null)
        {
            _entries.Clear();
            _seen.Clear();
        }
        else if (_entries.RemoveAll(entry => entry.Id == id) == 0)
        {
            return;
        }
        Sections = [new JellyfinSection(null, _entries.ToArray())];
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
    private readonly Func<string>? _whyNot;
    private readonly List<JellyfinPage> _pages = [NewHome()];
    private int _playRequest;

    /// <param name="canPlay">Whether the player can open an <c>okpjellyfin://</c> location.</param>
    /// <param name="whyNot">What to say while it cannot; <see cref="PlaybackUnavailable"/> without it.</param>
    public JellyfinBrowser(JellyfinService service, Func<bool> canPlay, Func<string>? whyNot = null)
    {
        (_service, _canPlay, _whyNot) = (service, canPlay, whyNot);
        _service.Changed += Restart;
        _service.ViewingSaved += RefreshShelves;
        _service.Refused += ListAgain;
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

    /// <summary>The viewer chose something to play, and the server is about to be asked. Whatever they open elsewhere
    /// before the answer is a later choice.</summary>
    public event Action? Choosing;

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
        bool music = Current.Root is null ? folder.IsMusicLibrary : Current.Music;
        var page = new JellyfinPage(JellyfinPageKind.Folder, folder.Title, root, folder.Id, music) { NextOffset = 0 };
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
    public Task<JellyfinPlayResult?> PlayAsync(JellyfinVideo video, string? version = null) =>
        ChooseAsync<JellyfinPlayResult>(async _ => await _service.PlayAsync(video, version));

    /// <summary>Ask for the songs of the current page as a queue, from <paramref name="song"/> on. The rest of a long
    /// album is listed first. Null when that failed, or when the viewer has moved on.</summary>
    public Task<JellyfinMusic?> PlaySongAsync(JellyfinEntry song)
    {
        var page = Current;
        return ChooseAsync<JellyfinMusic>(async wanted =>
        {
            if (page.Root is null)
                return null;
            await LoadAllAsync(page, wanted);
            if (!wanted())
                return null;
            if (page.Error is { } problem) // under the last row, which may be far from the song
                throw new JellyfinException(JellyfinFailureKind.Failed, problem);
            var songs = page.Entries.Where(entry => entry.IsSong).ToList();
            int start = songs.FindIndex(entry => entry.Id == song.Id);
            return start < 0 ? null : new JellyfinMusic(
                page.Title, await _service.QueueMusicAsync(page.Root, page.Parent!, songs), start);
        });
    }

    private async Task<T?> ChooseAsync<T>(Func<Func<bool>, Task<T?>> ask) where T : class
    {
        Notice = null;
        int request = ++_playRequest;
        if (!CanPlay)
        {
            Notice = _whyNot?.Invoke() ?? PlaybackUnavailable;
            Changed?.Invoke();
            return null;
        }
        Choosing?.Invoke();
        try
        {
            var result = await ask(() => request == _playRequest);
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

    /// <summary>The engine runs, but the part that reads from Jellyfin is missing or too old.</summary>
    public const string PlaybackUnavailable =
        "OK Player can browse Jellyfin here but cannot play from it. Reinstalling OK Player may help.";

    /// <summary>The engine did not start, often for its graphics driver. Installing the player again changes nothing.</summary>
    public const string NothingPlays = "Nothing can play on this machine. The main window of OK Player says why.";

    /// <summary>Why nothing can be played from Jellyfin, as long as <see cref="CanPlay"/> is false.</summary>
    public static string WhyNot(bool engineFailed) => engineFailed ? NothingPlays : PlaybackUnavailable;

    public void Dispose()
    {
        _service.Changed -= Restart;
        _service.ViewingSaved -= RefreshShelves;
        _service.Refused -= ListAgain;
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
        if (_service.DeferringPolicy)
            return; // no public shelves or automatic policy refresh over a playing queue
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

    /// <summary>Home and the results of a search may show titles of a folder that is closed now. The server lists them
    /// again.</summary>
    private void ListAgain(IReadOnlyCollection<string> songs)
    {
        Background = Task.WhenAll(_pages.Where(page => page.Kind != JellyfinPageKind.Folder).Select(AgainAsync).ToArray());

        async Task AgainAsync(JellyfinPage page)
        {
            await page.Work; // it may have been asked for before
            if (!_pages.Contains(page))
                return;
            if (page.Kind == JellyfinPageKind.Search)
                page.Remove();
            await (page.Kind == JellyfinPageKind.Search ? FillSearchAsync(page) : FillHomeAsync(page));
        }
    }

    /// <summary>The server refuses the folder of this page: it is left, with what was opened from it, and its row goes. A
    /// library keeps its row, and is asked again when it is opened.</summary>
    private void Leave(JellyfinPage refused, string reason)
    {
        int at = _pages.IndexOf(refused);
        if (at >= 0)
        {
            _playRequest++; // a title chosen there must not start
            foreach (var page in _pages.Skip(at).Where(page => page.Root == refused.Root).ToArray())
                _pages.Remove(page);
        }
        if (refused.Parent != refused.Root)
            foreach (var page in _pages.Where(page => page.Kind == JellyfinPageKind.Folder))
                page.Remove(refused.Parent);
        Notice = reason;
    }

    private static JellyfinSection[] Shelves(params (string Title, IReadOnlyList<JellyfinEntry> Entries)[] shelves) =>
        [.. shelves.Where(shelf => shelf.Entries.Count > 0).Select(shelf => new JellyfinSection(shelf.Title, shelf.Entries))];

    private Task FillSearchAsync(JellyfinPage page) => LoadAsync(page, async () =>
    {
        if (_service.DeferringPolicy || _service.AwaitsServer)
        {
            if (_service.DeferringPolicy)
                await _service.ApplyDeferredPolicyAsync();
            else
                await _service.AskServerAsync(); // when it answers, the pages begin at Home, and this is searched for there
            if (Current.Kind == JellyfinPageKind.Home && !_pages.Contains(page))
                await SearchAsync(page.Title);
            return;
        }
        page.Append((await _service.SearchAsync(page.Title)).Select(JellyfinEntry.Of));
    });

    /// <summary>List all rows of the page. When that fails, the page says why.</summary>
    private async Task LoadAllAsync(JellyfinPage page, Func<bool> wanted)
    {
        await page.Work; // what is on its way already
        while (page.HasMore && wanted())
        {
            await LoadMoreAsync(page);
            if (page.Error is not null)
                return;
        }
    }

    private Task LoadMoreAsync(JellyfinPage page) => !page.HasMore ? Task.CompletedTask : LoadAsync(page, async () =>
    {
        if (_service.DeferringPolicy)
        {
            await _service.ApplyDeferredPolicyAsync();
            if (Current.Kind == JellyfinPageKind.Home && !_pages.Contains(page)
                && _service.Libraries.FirstOrDefault(folder => folder.Id == page.Root) is { } root)
                await OpenAsync(root);
            return;
        }
        for (int i = 0; i < MaxEmptyPages && page.NextOffset is { } offset; i++)
        {
            var (entries, next) = await _service.ChildrenAsync(page.Root!, page.Parent!, offset, page.Music);
            page.NextOffset = next;
            if (page.Append(entries) > 0)
                break;
        }
    });

    private Task LoadAsync(JellyfinPage page, Func<Task> load) =>
        page.Loading ? page.Work : (page.Work = RunAsync(page, load));

    private async Task RunAsync(JellyfinPage page, Func<Task> load)
    {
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
            if (e.Kind == JellyfinFailureKind.AccessDenied)
                Leave(page, e.Message);
        }
        finally
        {
            page.Loading = false;
            Changed?.Invoke();
        }
    }
}
