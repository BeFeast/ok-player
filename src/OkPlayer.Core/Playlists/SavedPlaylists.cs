using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Core.Playlists;

/// <summary>The entries of a YouTube playlist page, read before anything is saved.</summary>
public sealed record PlaylistPage(string Url, IReadOnlyList<PlaylistEntry> Entries)
{
    /// <summary>A name to begin with.</summary>
    public string Name => Entries.Count > 0 ? Entries[0].Label : "YouTube playlist";
}

/// <summary>
/// The saved playlists as the Playlists window shows them: the list, the chosen one, and every change to them. Looking
/// around neither plays nor saves anything. Call it from the UI thread; the disk and the network are asked elsewhere.
/// A private session shows nothing and saves nothing.
/// </summary>
/// <param name="readPage">Reads the current entries of a YouTube playlist page. Waits for the network.</param>
/// <param name="canPlayJellyfin">Whether the player can open a location from Jellyfin.</param>
/// <param name="look">Looks for the files of the entries.</param>
public sealed class SavedPlaylists : IDisposable
{
    private readonly IPlaylistLibrary _library;
    private readonly JellyfinService _jellyfin;
    private readonly Func<bool> _isPrivate;
    private readonly Func<string>? _whyNoJellyfin; // while it cannot play from there
    private readonly Func<bool> _canPlayJellyfin;
    private readonly Func<string, CancellationToken, IReadOnlyList<PlaylistEntry>> _readPage;
    private readonly Func<IReadOnlyList<PlaylistEntry>, CancellationToken, Task<IReadOnlyList<EntryState>>> _look;
    private IReadOnlyList<SavedPlaylist> _all = [];
    private CancellationTokenSource? _edit, _details, _opening;
    private bool _askedAccount, _disposed;
    private string _query = "";
    private Exception? _failure; // the last thing that did not work, when its reason is known

    public SavedPlaylists(IPlaylistLibrary library, JellyfinService jellyfin, Func<bool> isPrivate, Func<bool> canPlayJellyfin,
        Func<string, CancellationToken, IReadOnlyList<PlaylistEntry>> readPage,
        Func<IReadOnlyList<PlaylistEntry>, CancellationToken, Task<IReadOnlyList<EntryState>>>? look = null,
        Func<string>? whyNoJellyfin = null)
    {
        _whyNoJellyfin = whyNoJellyfin;
        (_library, _jellyfin, _isPrivate, _canPlayJellyfin, _readPage) =
            (library, jellyfin, isPrivate, canPlayJellyfin, readPage);
        _look = look ?? PlaylistFiles.LookAsync;
        _jellyfin.Changed += OnAccountChanged;
    }

    /// <summary>Anything below is different now.</summary>
    public event Action? Changed;

    /// <summary>Something was done; a short text for the viewer.</summary>
    public event Action<string>? Notified;

    /// <summary>The search ended without the viewer, to show what was just saved or because of a private session: what is
    /// in the search box goes too.</summary>
    public event Action? SearchEnded;

    public bool IsPrivate => _isPrivate();

    /// <summary>The list was read at least once, so an empty one means that there is nothing.</summary>
    public bool Loaded { get; private set; }

    /// <summary>The list is being read or changed.</summary>
    public bool Busy => _edit is not null;

    /// <summary>What is about to play.</summary>
    public SavedPlaylist? Opening { get; private set; }

    /// <summary>Why the last thing did not work, or null.</summary>
    public string? Problem => _failure is null ? null : PlaylistText.Explain(_failure);

    /// <summary>Whether a reload may end <see cref="Problem"/>.</summary>
    public bool ReloadHelps => PlaylistText.ReloadHelps(_failure);

    /// <summary>In the order they were saved.</summary>
    public IReadOnlyList<SavedPlaylist> Playlists { get; private set; } = [];

    /// <summary>The ones the search finds.</summary>
    public IReadOnlyList<SavedPlaylist> Visible =>
        _query.Length == 0 ? Playlists : [.. Playlists.Where(playlist => PlaylistText.Matches(playlist, _query))];

    public string Query
    {
        get => _query;
        set
        {
            if (_query == value.Trim())
                return;
            _query = value.Trim();
            Changed?.Invoke();
        }
    }

    public SavedPlaylist? Selection { get; private set; }

    /// <summary>The entries of the selection. Null while those of a YouTube page are not known.</summary>
    public IReadOnlyList<PlaylistEntry>? Entries { get; private set; }

    /// <summary>For each of <see cref="Entries"/>, or null until the disk has answered.</summary>
    public IReadOnlyList<EntryState>? States { get; private set; }

    /// <summary>A YouTube page is being read for <see cref="Entries"/>.</summary>
    public bool LoadingEntries { get; private set; }

    /// <summary>How many playlists are not shown, and why, without naming them: they hold Jellyfin titles of somebody
    /// who is not signed in. Null when there are none.</summary>
    public string? HiddenNote
    {
        get
        {
            int hidden = _all.Count - Playlists.Count;
            if (hidden == 0 || IsPrivate)
                return null;
            string which = hidden == 1 ? "1 playlist with Jellyfin titles is hidden." : $"{hidden} playlists with Jellyfin titles are hidden.";
            string why = _jellyfin.User is null ? "Sign in to Jellyfin to see "
                : _jellyfin.AwaitsServer ? "Your Jellyfin server has to answer to see "
                : "Sign in with the account that saved ";
            return $"{which} {why}{(hidden == 1 ? "it" : "them")}.";
        }
    }

    // ---- the list ----

    /// <summary>Read the list again, and look again for the files of the selection.</summary>
    public Task<bool> ReloadAsync() => EditAsync(async cancel => await ReadAsync(cancel, fresh: true));

    private async Task ReadAsync(CancellationToken cancel, bool fresh = false, Guid? select = null)
    {
        _all = await Task.Run(_library.Load, cancel);
        cancel.ThrowIfCancellationRequested();
        if (_disposed)
            return; // nobody looks at it
        Loaded = true;
        ShowPermitted(fresh, select);
        if (!_askedAccount && _all.Count > Playlists.Count && (_jellyfin.User is null || _jellyfin.AwaitsServer))
        {
            _askedAccount = true;
            _ = RestoreAccountAsync();
        }
    }

    /// <summary>A saved sign-in, or an answer of the server, may be all that is missing to show a playlist.</summary>
    private async Task RestoreAccountAsync()
    {
        try
        {
            await (_jellyfin.AwaitsServer ? _jellyfin.AskServerAsync() : _jellyfin.RestoreAsync()); // its Changed event does the rest
        }
        catch (Exception e) when (e is JellyfinException or OperationCanceledException)
        {
            // The note about hidden playlists stays, and the Jellyfin window says what is wrong.
        }
    }

    private void OnAccountChanged()
    {
        if (_disposed || IsPrivate)
            return;
        ShowPermitted(fresh: false, select: null);
        Changed?.Invoke();
    }

    /// <summary>Not even the name of a playlist is shown when it has titles of another Jellyfin account.</summary>
    private void ShowPermitted(bool fresh, Guid? select)
    {
        string? profile = _jellyfin.PlaylistProfile;
        Playlists = [.. _all.Where(playlist => playlist.Content is not PlaylistContent.Snapshot copy
            || copy.Entries.All(entry => entry.Source is not PlaylistSource.Jellyfin title || title.Profile == profile))];
        if (select is not null && _query.Length > 0)
        {
            _query = ""; // what was just saved is to be seen
            SearchEnded?.Invoke();
        }
        Guid? wanted = select ?? Selection?.Id;
        var selection = Playlists.FirstOrDefault(playlist => playlist.Id == wanted);
        bool same = !fresh && Entries is not null && selection?.Id == Selection?.Id && SameEntries(selection, Selection);
        Selection = selection;
        if (!same)
            ShowEntries();
    }

    private static bool SameEntries(SavedPlaylist? one, SavedPlaylist? other) => (one?.Content, other?.Content) switch
    {
        (PlaylistContent.Snapshot a, PlaylistContent.Snapshot b) => a.Entries.SequenceEqual(b.Entries),
        var (a, b) => a == b,
    };

    // ---- the selection ----

    public void Select(SavedPlaylist? playlist)
    {
        if (IsPrivate || Selection?.Id == playlist?.Id)
            return;
        Selection = Playlists.FirstOrDefault(known => known.Id == playlist?.Id);
        _failure = null;
        ShowEntries();
        Changed?.Invoke();
    }

    private void ShowEntries()
    {
        _details?.Cancel();
        _details = null;
        (Entries, States, LoadingEntries) = (null, null, false);
        if (Selection is not { } playlist)
            return;
        var details = _details = new CancellationTokenSource();
        if (playlist.Content is PlaylistContent.Snapshot copy)
        {
            Entries = copy.Entries;
            _ = LookAsync(copy.Entries, details.Token);
        }
        else if (playlist.Content is PlaylistContent.Original page)
        {
            LoadingEntries = true;
            _ = ReadPageAsync(page.Url, details.Token);
        }
    }

    private async Task LookAsync(IReadOnlyList<PlaylistEntry> entries, CancellationToken cancel)
    {
        if (!entries.Any(entry => entry.Source is PlaylistSource.Local))
            return;
        try
        {
            var states = await _look(entries, cancel);
            if (cancel.IsCancellationRequested)
                return;
            States = states;
            Changed?.Invoke();
        }
        catch (OperationCanceledException)
        {
            // Another playlist is shown.
        }
    }

    private async Task ReadPageAsync(string url, CancellationToken cancel)
    {
        try
        {
            var entries = await PageAsync(url, cancel);
            Entries = entries;
        }
        catch (Exception e) when (cancel.IsCancellationRequested || PlaylistText.Explain(e) is not null)
        {
            if (cancel.IsCancellationRequested)
                return;
            _failure = e;
        }
        LoadingEntries = false;
        Changed?.Invoke();
    }

    /// <summary>On a thread of its own, because it waits for a program. A lookup that was cancelled is not waited for:
    /// that program can take a while to end.</summary>
    private async Task<IReadOnlyList<PlaylistEntry>> PageAsync(string url, CancellationToken cancel)
    {
        var entries = await Task.Factory.StartNew(
            () => _readPage(url, cancel), cancel, TaskCreationOptions.LongRunning, TaskScheduler.Default).WaitAsync(cancel);
        cancel.ThrowIfCancellationRequested();
        return entries;
    }

    // ---- saving ----

    /// <summary>What of the queue can be saved, for the viewer to decide. Null when nothing can, see
    /// <see cref="Problem"/>.</summary>
    public async Task<CapturedQueue?> CaptureAsync(PlayerQueue queue)
    {
        CapturedQueue? captured = null;
        await EditAsync(async cancel =>
        {
            captured = await QueueCapture.TakeAsync(queue, _jellyfin, _library);
            cancel.ThrowIfCancellationRequested();
        });
        return captured;
    }

    /// <summary>Read a YouTube playlist to show what is in it. Nothing is saved.</summary>
    /// <exception cref="PlaylistProblem">It cannot be read.</exception>
    /// <exception cref="OperationCanceledException">Cancelled.</exception>
    public async Task<PlaylistPage> LookUpAsync(string url, CancellationToken cancel)
    {
        if (IsPrivate)
            throw new OperationCanceledException();
        try
        {
            url = url.Trim();
            return new PlaylistPage(url, await PageAsync(url, cancel));
        }
        catch (Exception e) when (e is not OperationCanceledException && PlaylistText.Explain(e) is not null)
        {
            cancel.ThrowIfCancellationRequested();
            throw new PlaylistProblem(PlaylistText.Explain(e)!);
        }
    }

    /// <summary>Save entries in the order they have now.</summary>
    public Task<bool> SaveCopyAsync(string name, IReadOnlyList<PlaylistEntry> entries) =>
        SaveAsync(() => _library.SaveSnapshot(name.Trim(), entries));

    /// <summary>Save only the page of a YouTube playlist, which is read again each time.</summary>
    public Task<bool> SaveLinkAsync(string name, PlaylistPage page) =>
        SaveAsync(() => _library.SaveOriginal(name.Trim(), page.Url));

    private Task<bool> SaveAsync(Func<Guid> save) => EditAsync(async cancel =>
    {
        Guid id = await WriteAsync(save, cancel);
        cancel.ThrowIfCancellationRequested();
        Notified?.Invoke("Saved to Playlists");
        await ReadAsync(cancel, select: id);
    });

    /// <summary>Put other entries into a saved copy.</summary>
    public Task<bool> ReplaceAsync(SavedPlaylist playlist, IReadOnlyList<PlaylistEntry> entries) =>
        ChangeAsync(() => _library.ReplaceSnapshot(playlist.Id, entries), $"Replaced \u201C{playlist.Label}\u201D");

    public Task<bool> RenameAsync(SavedPlaylist playlist, string name) => name.Trim() == playlist.Label
        ? Task.FromResult(true)
        : ChangeAsync(() => _library.Rename(playlist.Id, name.Trim()), "Renamed");

    /// <summary>Forget a playlist. Its files stay.</summary>
    public Task<bool> RemoveAsync(SavedPlaylist playlist) =>
        ChangeAsync(() => _library.Remove(playlist.Id), $"Removed \u201C{playlist.Label}\u201D");

    private Task<bool> ChangeAsync(Action change, string done) => EditAsync(async cancel =>
    {
        try
        {
            await WriteAsync(() => { change(); return true; }, cancel);
        }
        catch (PlaylistLibraryException e) when (e.Error == PlaylistLibraryError.Missing)
        {
            await ReadAsync(cancel); // another window has removed it
            throw;
        }
        cancel.ThrowIfCancellationRequested(); // it may name the playlist
        Notified?.Invoke(done);
        await ReadAsync(cancel);
    });

    /// <summary>The last look at the private session is on the thread that writes.</summary>
    private Task<T> WriteAsync<T>(Func<T> write, CancellationToken cancel) => Task.Run(() =>
    {
        cancel.ThrowIfCancellationRequested();
        return _isPrivate() ? throw new OperationCanceledException() : write();
    }, cancel);

    /// <summary>One change of the list at a time. False when it did not come to its end; then
    /// <see cref="Problem"/> says why, unless a private session has begun.</summary>
    private async Task<bool> EditAsync(Func<CancellationToken, Task> work)
    {
        if (IsPrivate || Busy || _disposed)
            return false;
        var edit = _edit = new CancellationTokenSource();
        _failure = null;
        Changed?.Invoke();
        bool done = false;
        try
        {
            await work(edit.Token);
            done = !edit.IsCancellationRequested;
        }
        catch (Exception e) when (edit.IsCancellationRequested || e is OperationCanceledException || PlaylistText.Explain(e) is not null)
        {
            if (!edit.IsCancellationRequested)
                _failure = e;
        }
        finally
        {
            if (_edit == edit)
            {
                _edit = null;
                Changed?.Invoke();
            }
        }
        return done;
    }

    // ---- playing ----

    /// <summary>Make a queue of a playlist. What cannot be opened now is left out of the queue, not of the
    /// playlist.</summary>
    /// <param name="start">The entry the viewer chose. Null plays from the top.</param>
    /// <returns>Null when it cannot be played, see <see cref="Problem"/>, or when something newer took over.</returns>
    public async Task<PlaylistToPlay?> PrepareAsync(SavedPlaylist playlist, int? start = null)
    {
        if (IsPrivate || _disposed || Playlists.All(known => known.Id != playlist.Id))
            return null;
        _opening?.Cancel();
        var opening = _opening = new CancellationTokenSource();
        (Opening, _failure) = (playlist, null);
        Changed?.Invoke();
        try
        {
            var play = await PrepareAsync(playlist, start, opening.Token);
            return opening.IsCancellationRequested ? null : play;
        }
        catch (Exception e) when (opening.IsCancellationRequested || PlaylistText.Explain(e) is not null)
        {
            if (!opening.IsCancellationRequested)
                _failure = e;
            return null;
        }
        finally
        {
            if (_opening == opening)
            {
                (_opening, Opening) = (null, null);
                Changed?.Invoke();
            }
        }
    }

    private async Task<PlaylistToPlay> PrepareAsync(SavedPlaylist playlist, int? start, CancellationToken cancel)
    {
        IReadOnlyList<PlaylistEntry> entries;
        if (playlist.Content is PlaylistContent.Snapshot copy)
        {
            entries = copy.Entries;
        }
        else
        {
            entries = await PageAsync(((PlaylistContent.Original)playlist.Content).Url, cancel);
            start = null; // the author may have changed the order since it was shown
        }
        var states = await _look(entries, cancel).WaitAsync(cancel);

        var sources = entries.Select(entry => entry.Source).Where(source => source is PlaylistSource.Jellyfin).ToList();
        JellyfinPlaylist? jellyfin = null;
        string? problem = null;
        if (sources.Count > 0)
        {
            try
            {
                if (_canPlayJellyfin())
                    jellyfin = await _jellyfin.PreparePlaylistAsync(sources);
                else
                    problem = _whyNoJellyfin?.Invoke() ?? JellyfinBrowser.PlaybackUnavailable;
            }
            catch (JellyfinException e)
            {
                problem = e.Message;
            }
            catch (OperationCanceledException)
            {
                problem = "The Jellyfin account has just changed. Try again.";
            }
            cancel.ThrowIfCancellationRequested();
        }
        return PlaylistToPlay.Of(playlist.Label, entries, states, jellyfin, problem, start);
    }

    // ---- the private session ----

    /// <summary>The private session was switched on or off: nothing of the list stays on screen, and nothing that was
    /// begun before goes on.</summary>
    public Task PrivateChangedAsync()
    {
        Stop();
        (_all, Playlists, Selection, _failure, _query, Loaded, _askedAccount) = ([], [], null, null, "", false, false);
        ShowEntries();
        SearchEnded?.Invoke();
        Changed?.Invoke();
        return ReloadAsync();
    }

    private void Stop()
    {
        foreach (var work in new[] { _edit, _details, _opening })
            work?.Cancel();
        (_edit, _details, _opening, Opening) = (null, null, null, null);
    }

    /// <summary>The player closes: nothing is played any more.</summary>
    public void CancelOpening() => _opening?.Cancel();

    /// <summary>The window closed. What the viewer asked for before goes on: a change is saved, and a playlist that is
    /// being prepared still plays.</summary>
    public void Dispose()
    {
        _disposed = true;
        _jellyfin.Changed -= OnAccountChanged;
        _details?.Cancel();
    }
}
