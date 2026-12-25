namespace OkPlayer.Core.Jellyfin;

/// <summary>
/// The films started on the server, for a row on Home beside the local ones. Home never waits for them. The row keeps
/// its place on the page while the server is asked and also when nothing came, so nothing moves under the pointer; it
/// comes and goes only when Home is opened. Call it from the UI thread.
/// </summary>
/// <param name="saved">Whether a sign-in is saved on this computer.</param>
public sealed class JellyfinShelf : IDisposable
{
    public const string Asking = "Asking Jellyfin\u2026";
    public const string Nothing = "Nothing more to continue there.";
    public const string Hidden = "Not shown in a private session.";
    private const string SignedOut = "Sign in to Jellyfin to see what you started there.";

    private readonly JellyfinService _service;
    private readonly Func<bool> _saved, _isPrivate;
    private IReadOnlyList<JellyfinVideo> _films = []; // as the server listed them
    private IReadOnlyList<LocalFilm> _locals = [];
    private string _message = Asking;
    private bool _open;   // Home is in front
    private bool _empty;  // the server has said that nothing was started
    private bool _known;  // an account was signed in when that last changed
    private bool _restoring;
    private int _turn;

    public JellyfinShelf(JellyfinService service, Func<bool> saved, Func<bool> isPrivate)
    {
        (_service, _saved, _isPrivate) = (service, saved, isPrivate);
        _service.Changed += OnAccountChanged;
        _service.ViewingSaved += Reload;
        _service.Refused += OnRefused;
    }

    /// <summary>The row has its place on Home.</summary>
    public bool Shown { get; private set; }

    /// <summary>What the row shows: in the order of the server and without those that are there as a local card, as it
    /// was when Home was opened.</summary>
    public IReadOnlyList<JellyfinVideo> Films { get; private set; } = [];

    /// <summary>What to say in place of the films, or null when there are some.</summary>
    public string? Message => Films.Count > 0 ? null : _message;

    public event Action? Changed;

    internal Task Background { get; private set; } = Task.CompletedTask;

    /// <summary>Home came to the front. Now the page may be laid out anew, and the server is asked again.</summary>
    /// <param name="locals">The local cards.</param>
    public void Open(IReadOnlyList<LocalFilm> locals)
    {
        _open = true;
        _locals = locals;
        Films = JellyfinTwins.Without(_films, _locals);
        bool mayHave = !_isPrivate() && (_service.User is not null || _saved());
        Shown = mayHave && (Films.Count > 0 || !(_empty || _films.Count > 0));
        if (mayHave)
            Reload();
        else
            Empty(_isPrivate() ? Hidden : SignedOut);
    }

    /// <summary>The local cards changed while Home is in front.</summary>
    public void LocalsChanged(IReadOnlyList<LocalFilm> locals)
    {
        if (_locals.SequenceEqual(locals))
            return;
        _locals = locals;
        Show(_films, _message);
    }

    /// <summary>Something else took the place of Home.</summary>
    public void Close() => _open = false;

    /// <summary>The private session was switched on or off. What the server knows is hidden at once.</summary>
    public void PrivateChanged()
    {
        if (_isPrivate())
        {
            _turn++;
            Empty(Hidden);
        }
        else if (_open && _service.User is null) // else the account says when it is ready
        {
            Reload();
        }
    }

    /// <summary>The viewer deleted the history: what was listed goes now, and what the server still has comes back.
    /// Call it after <see cref="JellyfinService.ClearViewingAsync"/>, which then gets its turn first.</summary>
    public void Clear()
    {
        _turn++;
        Empty(_isPrivate() ? Hidden : _service.User is null ? SignedOut : Asking);
        if (_service.User is not null)
            Reload();
    }

    public void Dispose()
    {
        _turn++;
        _service.Changed -= OnAccountChanged;
        _service.ViewingSaved -= Reload;
        _service.Refused -= OnRefused;
    }

    /// <summary>Films of a library that is closed now go at once. The server lists the others again.</summary>
    private void OnRefused(IReadOnlyCollection<string> songs) => Clear();

    private void OnAccountChanged()
    {
        _turn++;
        _empty = false;
        bool signedIn = _service.User is not null;
        if (signedIn && !_known && !_restoring && !_isPrivate())
            Shown |= _open; // the viewer has just signed in, in another window
        _known = signedIn;
        Empty(_isPrivate() ? Hidden : signedIn ? Asking : SignedOut);
        if (signedIn)
            Reload();
    }

    private void Reload()
    {
        if (_isPrivate())
            return;
        Task before = Background;
        Task load = LoadAsync(++_turn);
        if (Background == before) // else another one has begun inside it, as when an account is restored at once
            Background = load;
    }

    private async Task LoadAsync(int turn)
    {
        if (_films.Count == 0 && Films.Count == 0) // cards that are shown stay, also when every film of them has ended
            Empty(Asking);
        try
        {
            if (_service.User is null)
            {
                if (!await RestoreAsync() && turn == _turn)
                    Empty(SignedOut); // the file cannot be read, or the viewer is signing in right now
                return; // a restored account begins a turn of its own
            }
            var films = await ListAsync();
            if (turn != _turn)
                return;
            _empty = films.Count == 0;
            Show(films, Nothing);
        }
        catch (OperationCanceledException)
        {
            // The account or the private session changed, which says so itself.
        }
        catch (JellyfinException e)
        {
            if (turn == _turn)
                Show(_films, e.Message);
        }
    }

    private async Task<bool> RestoreAsync()
    {
        _restoring = true;
        try
        {
            return await _service.RestoreAsync();
        }
        finally
        {
            _restoring = false;
        }
    }

    private async Task<IReadOnlyList<JellyfinVideo>> ListAsync()
    {
        var films = await _service.ContinueWatchingAsync();
        try
        {
            if (await _service.HomeAsync() is { } home) // with the places kept on this computer
                films = home.Continuing;
        }
        catch (JellyfinException e) when (e.Kind == JellyfinFailureKind.Failed)
        {
            // Those of the server are good enough.
        }
        return [.. films.DistinctBy(film => film.Id)];
    }

    /// <summary>The viewer may be about to click: films that are shown stay where they are, with their new place in the
    /// film, and new ones come after them. The next time Home is opened, the row is put in order.</summary>
    private IReadOnlyList<JellyfinVideo> Keep(IReadOnlyList<JellyfinVideo> wanted)
    {
        var fresh = _films.ToDictionary(film => film.Id);
        var shown = Films.Select(film => film.Id).ToHashSet();
        return [.. Films.Select(film => fresh.GetValueOrDefault(film.Id, film)), .. wanted.Where(film => !shown.Contains(film.Id))];
    }

    private void Empty(string message)
    {
        Films = [];
        Show([], message);
    }

    private void Show(IReadOnlyList<JellyfinVideo> films, string message)
    {
        (_films, _message) = (films, message);
        var wanted = JellyfinTwins.Without(_films, _locals);
        Films = _open && Films.Count > 0 ? Keep(wanted) : wanted;
        Changed?.Invoke();
    }
}
