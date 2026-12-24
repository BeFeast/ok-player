using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.InFocus;

public enum InFocusState
{
    Closed,
    Loading,

    /// <summary><see cref="InFocusSession.Film"/> is known.</summary>
    Ready,

    /// <summary>Nothing is known about this media except its chapters.</summary>
    NoFilm,

    /// <summary>The server did not answer: <see cref="InFocusSession.Retry"/> may help.</summary>
    Failed,

    /// <summary>The film is described by a server, and a private session asks none.</summary>
    Private,

    /// <summary>The shared core is missing or does not work.</summary>
    Unavailable,
}

/// <summary>
/// In Focus for one open panel: the film that is playing, who and what is in the current scene, and the film page.
/// Call it from one thread, the UI thread in the app; <see cref="Changed"/> and <see cref="PortraitLoaded"/> are
/// raised there. The core is asked on a worker, and an answer that is no longer wanted is dropped.
/// </summary>
/// <param name="isPrivate">Whether a private session is on. Then only the core's own knowledge of a local file is
/// used and nothing is asked of a server.</param>
/// <param name="log">Takes one line without names, titles or locations.</param>
public sealed class InFocusSession(
    IInFocusCore core, Func<bool> isPrivate, Action<string> log, IFilmPageSource? pages = null) : IDisposable
{
    // Playback moves on while an answer is on its way; a jump makes that answer wrong.
    private const double SeekSeconds = 1;

    private readonly Dictionary<int, byte[]> _portraits = [];
    private InFocusMedia? _media;
    private IReadOnlyList<FilmChapter> _chapters = [];
    private CancellationTokenSource? _open;  // everything about the current media
    private CancellationTokenSource? _actor; // the other films of the selected actor
    private bool _openedPrivate;
    private double _position;
    private bool _originalAudio;
    private bool _asking;       // a scene lookup is running
    private bool _sceneFailed;  // logged once per film

    /// <summary>Something other than a portrait changed.</summary>
    public event Action? Changed;

    /// <summary>The portrait of this cast member arrived.</summary>
    public event Action<int>? PortraitLoaded;

    public InFocusState State { get; private set; }

    /// <summary>What to tell the viewer instead of a film, or null.</summary>
    public string? Notice { get; private set; }

    public FilmDetails? Film { get; private set; }

    /// <summary>Trailers, similar films and facts, or null.</summary>
    public FilmPage? Page { get; private set; }

    /// <summary>What the core notes about this moment, or null.</summary>
    public SceneNotes? Scene { get; private set; }

    /// <summary>Positions in the cast of who is on screen now.</summary>
    public IReadOnlyList<int> OnScreen { get; private set; } = [];

    /// <summary>Why <see cref="OnScreen"/> is not known yet, or null.</summary>
    public JellyfinPeopleState? People { get; private set; }

    public FilmChapter? Chapter { get; private set; }

    /// <summary>The cast member whose other films are shown, or null.</summary>
    public int? Actor { get; private set; }

    /// <summary>Films with <see cref="Actor"/>, or null while they load or when that failed.</summary>
    public IReadOnlyList<FilmTitle>? OtherFilms { get; private set; }

    public bool OtherFilmsFailed { get; private set; }

    /// <summary>JPEGs by position in the cast.</summary>
    public IReadOnlyDictionary<int, byte[]> Portraits => _portraits;

    /// <summary>Whether choosing an actor can show other films: only a server knows a library.</summary>
    public bool CanSelectActor => State == InFocusState.Ready && Film is { Local: false };

    /// <summary>The work started so far, for tests.</summary>
    internal Task Work { get; private set; } = Task.CompletedTask;

    /// <summary>Show this media. What was shown before is gone at once.</summary>
    public void Open(InFocusMedia media, double seconds, bool originalAudio, IReadOnlyList<FilmChapter> chapters)
    {
        Reset();
        _media = media;
        _chapters = chapters;
        _originalAudio = originalAudio;
        _position = InFocusTime.Clamp(seconds, media.Duration);
        _openedPrivate = isPrivate();
        Chapter = InFocusTime.ChapterAt(chapters, _position);
        if (media.Source == InFocusSource.Other)
            Show(InFocusState.NoFilm, "There is no scene information for this stream.");
        else if (media.Source == InFocusSource.JellyfinStream && _openedPrivate)
            Show(InFocusState.Private, "In a private session In Focus does not ask your server about this film.");
        else
        {
            _open = new CancellationTokenSource();
            Show(InFocusState.Loading, null);
            Track(LoadAsync(media, _open.Token));
        }
    }

    /// <summary>Playback moved, or its audio track or chapters changed.</summary>
    public void Update(double seconds, bool originalAudio, IReadOnlyList<FilmChapter> chapters)
    {
        if (_media is not { } media)
            return;
        if (_openedPrivate != isPrivate())
        {
            Open(media, seconds, originalAudio, chapters);
            return;
        }
        _chapters = chapters;
        _originalAudio = originalAudio;
        _position = InFocusTime.Clamp(seconds, media.Duration);
        if (UpdateChapter())
            Changed?.Invoke();
        AskScene();
    }

    /// <summary>The private session was switched on or off.</summary>
    public void PrivateChanged()
    {
        if (_media is { } media && _openedPrivate != isPrivate())
            Open(media, _position, _originalAudio, _chapters);
    }

    /// <summary>Ask again after a failure.</summary>
    public void Retry()
    {
        if (State == InFocusState.Failed && _media is { } media)
            Open(media, _position, _originalAudio, _chapters);
        else if (OtherFilmsFailed && Actor is { } actor)
            SelectActor(actor);
    }

    /// <summary>Show the other films of a cast member.</summary>
    public void SelectActor(int index)
    {
        if (!CanSelectActor || _media is not { } media || Film is not { } film || _open is not { } open
            || index < 0 || index >= film.Cast.Count)
            return;
        ClearActor();
        Actor = index;
        _actor = CancellationTokenSource.CreateLinkedTokenSource(open.Token);
        Changed?.Invoke();
        Track(LoadActorAsync(media, index, _actor.Token));
    }

    /// <summary>Back from an actor to the cast.</summary>
    public void ShowCast()
    {
        if (Actor is null)
            return;
        ClearActor();
        Changed?.Invoke();
    }

    /// <summary>Forget everything. Answers still on their way are dropped.</summary>
    public void Close()
    {
        if (_media is null)
            return;
        Reset();
        Changed?.Invoke();
    }

    public void Dispose() => Reset();

    private void Reset()
    {
        ClearActor();
        _open?.Cancel();
        _open = null;
        _media = null;
        _chapters = [];
        _portraits.Clear();
        (_asking, _sceneFailed) = (false, false);
        (State, Notice, Film, Page, Scene, Chapter) = (InFocusState.Closed, null, null, null, null, null);
        (OnScreen, People) = ([], null);
    }

    private void ClearActor()
    {
        _actor?.Cancel();
        (_actor, Actor, OtherFilms, OtherFilmsFailed) = (null, null, null, false);
    }

    private void Show(InFocusState state, string? notice)
    {
        (State, Notice) = (state, notice);
        Changed?.Invoke();
    }

    private async Task LoadAsync(InFocusMedia media, CancellationToken cancel)
    {
        bool stream = media.Source == InFocusSource.JellyfinStream;
        FilmDetails? film;
        try
        {
            film = await Run(() => !stream ? core.LocalFilm(media.Location)
                : MayAskServer() ? core.StreamFilm(media.Location, null) : null, cancel);
        }
        catch (Exception e) when (!cancel.IsCancellationRequested)
        {
            log($"in focus: the film was not read ({Describe(e)})");
            if (Unusable(e) is { } problem)
                Show(InFocusState.Unavailable, problem);
            else if (stream)
                Show(InFocusState.Failed, "Couldn\u2019t load credits.");
            else
                Show(InFocusState.NoFilm, NoLocalFilm);
            return;
        }
        if (film is null)
        {
            if (stream)
                Show(InFocusState.Failed, "Couldn\u2019t load credits.");
            else
                Show(InFocusState.NoFilm, NoLocalFilm);
            return;
        }
        Film = film;
        UpdateChapter();
        Show(InFocusState.Ready, null);
        AskScene();
        if (stream)
        {
            Track(LoadPortraitsAsync(media, film.Cast.Count, cancel));
            if (pages is not null)
                Track(LoadPageAsync(pages, media, cancel));
        }
    }

    private const string NoLocalFilm = "There is no scene information for this file.";

    private async Task LoadActorAsync(InFocusMedia media, int index, CancellationToken cancel)
    {
        FilmDetails? answer = null;
        try
        {
            answer = await Run(() => MayAskServer() ? core.StreamFilm(media.Location, index) : null, cancel);
        }
        catch (Exception e) when (!cancel.IsCancellationRequested)
        {
            log($"in focus: other films were not read ({Describe(e)})");
        }
        (OtherFilms, OtherFilmsFailed) = (answer?.OtherMovies, answer is null);
        Changed?.Invoke();
    }

    /// <summary>One after another, so the images never crowd out other requests.</summary>
    private async Task LoadPortraitsAsync(InFocusMedia media, int count, CancellationToken cancel)
    {
        for (int i = 0; i < count; i++)
        {
            int index = i;
            byte[]? image;
            try
            {
                image = await Run(() => MayAskServer() ? core.Portrait(media.Location, index) : null, cancel);
            }
            catch (Exception e) when (!cancel.IsCancellationRequested)
            {
                log($"in focus: a portrait was not read ({Describe(e)})");
                continue;
            }
            if (image is not { Length: > 0 })
                continue;
            _portraits[index] = image;
            PortraitLoaded?.Invoke(index);
        }
    }

    private async Task LoadPageAsync(IFilmPageSource source, InFocusMedia media, CancellationToken cancel)
    {
        FilmPage? page;
        try
        {
            page = MayAskServer() ? await source.ReadAsync(media.Location, cancel) : null;
            cancel.ThrowIfCancellationRequested();
        }
        catch (Exception e) when (!cancel.IsCancellationRequested)
        {
            log($"in focus: the film page was not read ({Describe(e)})");
            return;
        }
        if (page is null)
            return;
        Page = page;
        Changed?.Invoke();
    }

    /// <summary>Look up the current moment, one lookup at a time. A burst of seeks costs at most one more.</summary>
    private void AskScene()
    {
        if (_asking || _open is not { } open || State != InFocusState.Ready)
            return;
        if (_media is not { } media || Film is not { } film)
            return;
        bool stream = media.Source == InFocusSource.JellyfinStream;
        _asking = true;
        Track(AskSceneAsync(media, film, stream, open.Token));
    }

    private async Task AskSceneAsync(InFocusMedia media, FilmDetails film, bool stream, CancellationToken cancel)
    {
        while (true)
        {
            (double asked, bool original) = (_position, _originalAudio);
            SceneNotes? scene = null;
            JellyfinPeople? people = null;
            try
            {
                (scene, people) = await Run(() => (
                    film.VerifiedScenes ? core.SceneAt(asked, original) : null,
                    stream ? core.PeopleAt(media.Location, asked) : null), cancel);
            }
            catch (Exception e) when (!cancel.IsCancellationRequested)
            {
                if (!_sceneFailed)
                    log($"in focus: the scene was not read ({Describe(e)})");
                _sceneFailed = true;
            }
            bool current = asked == _position && original == _originalAudio;
            if (original == _originalAudio && Math.Abs(_position - asked) < SeekSeconds)
                ShowScene(film, scene, people);
            if (current)
            {
                _asking = false;
                return;
            }
        }
    }

    private void ShowScene(FilmDetails film, SceneNotes? scene, JellyfinPeople? people)
    {
        IReadOnlyList<int> visible = people is null
            ? [] : [.. people.Visible.Where(index => index >= 0 && index < film.Cast.Count).Distinct()];
        if (Same(scene, Scene) && people?.State == People && visible.SequenceEqual(OnScreen))
            return;
        (Scene, People, OnScreen) = (scene, people?.State, visible);
        Changed?.Invoke();
    }

    private static bool Same(SceneNotes? a, SceneNotes? b) =>
        a is null || b is null
            ? a is null && b is null
            : a.Visible.SequenceEqual(b.Visible) && a.Music == b.Music && a.Fact == b.Fact && a.Source == b.Source;

    /// <summary>The chapters of the film's own server entry, or the ones of the player.</summary>
    private bool UpdateChapter()
    {
        var next = InFocusTime.ChapterAt(Film is { Chapters.Count: > 0 } film ? film.Chapters : _chapters, _position);
        if (next == Chapter)
            return false;
        Chapter = next;
        return true;
    }

    // Read on the worker right before the request: the session may have become private after it was queued.
    private bool MayAskServer() => !isPrivate();

    /// <summary>Run on a worker. However fast the answer is, the caller goes on first, so that nothing changes during
    /// the call that asked. An answer that comes after the cancellation is not returned.</summary>
    private static async Task<T> Run<T>(Func<T> ask, CancellationToken cancel)
    {
        T answer = await Task.Run(ask, cancel)
            .ConfigureAwait(ConfigureAwaitOptions.ContinueOnCapturedContext | ConfigureAwaitOptions.ForceYielding);
        cancel.ThrowIfCancellationRequested();
        return answer;
    }

    private void Track(Task work) => Work = Task.WhenAll(Work, Ended(work));

    private async Task Ended(Task work)
    {
        try { await work; }
        catch (OperationCanceledException) { /* closed, or other media */ }
        catch (Exception e) { log($"in focus: stopped ({Describe(e)})"); }
    }

    // The type, never the message: a message may name the file.
    private static string Describe(Exception e) => e is OkpCoreException core ? core.Failure.ToString() : e.GetType().Name;

    /// <summary>What to say when the core itself is the problem, or null.</summary>
    private static string? Unusable(Exception e) => e switch
    {
        OkpCoreException { Failure: OkpCoreFailure.InvalidResponse } => null,
        OkpCoreException { Failure: OkpCoreFailure.LibraryMissing } =>
            $"In Focus needs {OkpCore.LibraryFileName}, which is missing. Reinstall OK Player.",
        // The library loads, but it is older than this app and lacks a function.
        OkpCoreException or EntryPointNotFoundException =>
            $"In Focus needs {OkpCore.LibraryFileName}, which does not work here. Reinstall OK Player.",
        _ => null,
    };
}
