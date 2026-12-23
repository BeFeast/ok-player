using OkPlayer.Core.Ffi;
using OkPlayer.Core.InFocus;

namespace OkPlayer.Tests.InFocus;

public sealed class InFocusSessionTests
{
    private const string Path = @"D:\films\private name.mkv";
    private const string Location = "okpjellyfin://secret-grant";

    private const string LocalFilm = """
        {"title":"Tears of Steel","cast":[{"name":"Vanja Rukavina","role":"Thom"},{"name":"Denise Rebergen","role":"Celia"}],
         "chapters":[],"otherMovies":[],"verifiedScenes":true,"local":true}
        """;
    private const string StreamFilm = """
        {"title":"Sky","cast":[{"name":"Ann Lee","role":"Pilot"},{"name":"Bo","role":null},{"name":"Cy"}],
         "chapters":[{"name":"Take-off","startSeconds":0.0},{"name":"Storm","startSeconds":60.5}],"otherMovies":[]}
        """;

    private static readonly FilmChapter[] PlayerChapters = [new("One", 0), new("Two", 100)];

    private readonly FakeInFocusCore _core = new();
    private readonly List<string> _log = [];
    private bool _private;

    private InFocusSession Session(IFilmPageSource? pages = null) => new(_core, () => _private, _log.Add, pages);

    private static void Play(InFocusSession session, string location, double seconds = 0, double duration = 700) =>
        session.Open(new InFocusMedia(location, duration), seconds, originalAudio: true, PlayerChapters);

    private static async Task Settle(InFocusSession session)
    {
        while (!session.Work.IsCompleted)
            await session.Work;
    }

    private static string Notes(string who) => $$"""{"visible":["{{who}}"],"music":null,"fact":null,"source":null}""";

    private sealed class Pages(Func<Task<FilmPage?>> read) : IFilmPageSource
    {
        public int Asked;

        public Task<FilmPage?> ReadAsync(string location, CancellationToken cancel)
        {
            Asked++;
            return read();
        }
    }

    private static readonly FilmPage Page = new("Plot", null, null, null, null, [], [], [], [new("Ground", 2001)]);

    // ---- what the core knows ----

    [Fact]
    public void A_known_local_film_shows_its_cast_and_the_current_scene() => UiThread.Run(async () =>
    {
        _core.Local = path => path == Path ? LocalFilm : null;
        _core.Scene = (_, _) => """{"visible":["Thom","Celia"],"music":"Theme","fact":"Shot in Amsterdam","source":"Studio"}""";
        using var session = Session();
        int ui = Environment.CurrentManagedThreadId;
        session.Changed += () => Assert.Equal(ui, Environment.CurrentManagedThreadId);
        Play(session, Path, seconds: 31);
        Assert.Equal(InFocusState.Loading, session.State);
        await Settle(session);

        Assert.Equal(InFocusState.Ready, session.State);
        Assert.Equal("Tears of Steel", session.Film!.Title);
        Assert.Equal([new("Vanja Rukavina", "Thom"), new("Denise Rebergen", "Celia")], session.Film.Cast);
        Assert.Equal(["Thom", "Celia"], session.Scene!.Visible);
        Assert.Equal(("Theme", "Shot in Amsterdam", "Studio"), (session.Scene.Music, session.Scene.Fact, session.Scene.Source));
        Assert.Equal(["local", "scene 31"], _core.Calls);
        Assert.DoesNotContain(ui, _core.Threads);
        Assert.False(session.CanSelectActor);
        Assert.Empty(_log);
    });

    [Fact]
    public void A_moment_without_notes_clears_the_scene() => UiThread.Run(async () =>
    {
        _core.Local = _ => LocalFilm;
        _core.Scene = (seconds, _) => seconds < 35 ? Notes("Thom") : null;
        using var session = Session();
        Play(session, Path, 34);
        await Settle(session);
        Assert.NotNull(session.Scene);

        session.Update(36, true, PlayerChapters);
        await Settle(session);
        Assert.Null(session.Scene);
        Assert.Equal(InFocusState.Ready, session.State);
    });

    [Fact]
    public void Optional_fields_may_be_missing() => UiThread.Run(async () =>
    {
        _core.Local = _ => """{"title":"Bare","cast":[{"name":"Solo"}],"chapters":[],"otherMovies":[]}""";
        using var session = Session();
        Play(session, Path);
        await Settle(session);
        Assert.Equal(new FilmActor("Solo"), Assert.Single(session.Film!.Cast));
        Assert.Empty(_core.Scenes); // the film's scenes are not verified

        _core.Local = _ => LocalFilm;
        _core.Scene = (_, _) => """{"visible":[]}""";
        Play(session, Path);
        await Settle(session);
        Assert.Equal((null, null, null), (session.Scene!.Music, session.Scene.Fact, session.Scene.Source));
    });

    [Theory]
    [InlineData("{")]
    [InlineData("[]")]
    [InlineData("""{"cast":[],"chapters":[],"otherMovies":[]}""")]
    [InlineData("""{"title":"x","cast":"nobody","chapters":[],"otherMovies":[]}""")]
    public void A_malformed_film_is_no_film(string reply) => UiThread.Run(async () =>
    {
        (_core.Local, _core.Stream) = (_ => reply, (_, _) => reply);
        using var session = Session();
        Play(session, Path);
        await Settle(session);
        Assert.Equal((InFocusState.NoFilm, "There is no scene information for this file."), (session.State, session.Notice));

        Play(session, Location);
        await Settle(session);
        Assert.Equal(InFocusState.Failed, session.State);
        Assert.Null(session.Film);
        Assert.Equal(2, _log.Count);
        Assert.All(_log, line => Assert.Equal("in focus: the film was not read (InvalidResponse)", line));
    });

    [Fact]
    public void A_malformed_scene_is_no_scene_and_is_logged_once() => UiThread.Run(async () =>
    {
        _core.Local = _ => LocalFilm;
        _core.Scene = (seconds, _) => seconds < 5 ? Notes("Thom") : """{"visible":7}""";
        using var session = Session();
        Play(session, Path, 4);
        await Settle(session);
        foreach (double seconds in new[] { 5, 6 })
        {
            session.Update(seconds, true, PlayerChapters);
            await Settle(session);
        }
        Assert.Null(session.Scene);
        Assert.Equal(InFocusState.Ready, session.State);
        Assert.Single(_log);
    });

    [Fact]
    public void An_unknown_file_and_a_web_stream_still_show_their_chapter() => UiThread.Run(async () =>
    {
        using var session = Session();
        Play(session, Path, 120);
        await Settle(session);
        Assert.Equal((InFocusState.NoFilm, "Two"), (session.State, session.Chapter?.Name));
        session.Update(50, true, PlayerChapters);
        Assert.Equal("One", session.Chapter?.Name);
        Assert.Equal(["local"], _core.Calls);

        Play(session, "https://example.org/live", 120);
        await Settle(session);
        Assert.Equal((InFocusState.NoFilm, "Two"), (session.State, session.Chapter?.Name));
        Assert.Equal(["local"], _core.Calls);
    });

    [Fact]
    public void A_stream_uses_its_own_chapters_and_only_valid_cast_positions() => UiThread.Run(async () =>
    {
        _core.Stream = (location, _) => location == Location ? StreamFilm : null;
        _core.People = (_, _) => """{"visible":[2,-1,9,2,0],"state":"ready"}""";
        using var session = Session();
        Play(session, Location, 61);
        await Settle(session);
        Assert.Equal("Storm", session.Chapter?.Name);
        Assert.Equal([2, 0], session.OnScreen);
        Assert.Empty(_core.Scenes);

        _core.People = (_, _) => """{"visible":[],"state":"preparing"}""";
        session.Update(62, true, PlayerChapters);
        await Settle(session);
        Assert.Equal(JellyfinPeopleState.Preparing, session.People);
        Assert.Empty(session.OnScreen);
    });

    [Fact]
    public void Nothing_is_redrawn_while_the_scene_stays_the_same() => UiThread.Run(async () =>
    {
        _core.Local = _ => LocalFilm;
        _core.Scene = (_, _) => Notes("Thom");
        using var session = Session();
        Play(session, Path, 10);
        await Settle(session);
        int changes = 0;
        session.Changed += () => changes++;
        for (double seconds = 10.1; seconds < 12; seconds += 0.1)
        {
            session.Update(seconds, true, PlayerChapters);
            await Settle(session);
        }
        Assert.Equal(0, changes);
    });

    // ---- positions, seeks and other media ----

    [Theory]
    [InlineData(-5, 0)]
    [InlineData(double.NaN, 0)]
    [InlineData(double.NegativeInfinity, 0)]
    [InlineData(9000, 700)]
    [InlineData(double.PositiveInfinity, 700)]
    [InlineData(12.5, 12.5)]
    public void The_core_is_asked_about_a_position_on_the_timeline(double seconds, double asked) => UiThread.Run(async () =>
    {
        _core.Local = _ => LocalFilm;
        using var session = Session();
        Play(session, Path, seconds);
        await Settle(session);
        session.Update(seconds, true, PlayerChapters);
        await Settle(session);
        Assert.All(_core.Scenes, call => Assert.Equal(FormattableString.Invariant($"scene {asked}"), call));
        Assert.Equal(2, _core.Scenes.Count());
    });

    [Fact]
    public void A_burst_of_seeks_asks_only_about_the_last_position() => UiThread.Run(async () =>
    {
        using var first = new ManualResetEventSlim();
        _core.Local = _ => LocalFilm;
        _core.Scene = (seconds, _) =>
        {
            if (seconds == 10)
                first.Wait(10_000);
            return Notes($"at {seconds:0}");
        };
        using var session = Session();
        var shown = new List<string>();
        session.Changed += () => { if (session.Scene is { } scene) shown.Add(scene.Visible[0]); };
        Play(session, Path, 10);
        await UiThread.Until(() => _core.Scenes.Any());
        for (int seconds = 100; seconds <= 600; seconds += 50)
            session.Update(seconds, true, PlayerChapters);
        first.Set();
        await Settle(session);

        Assert.Equal(["scene 10", "scene 600"], _core.Scenes);
        Assert.DoesNotContain("at 10", shown);
        Assert.Equal("at 600", session.Scene!.Visible[0]);
    });

    [Fact]
    public void Plain_playback_does_not_starve_a_slow_lookup() => UiThread.Run(async () =>
    {
        using var first = new ManualResetEventSlim();
        using var second = new ManualResetEventSlim();
        _core.Local = _ => LocalFilm;
        _core.Scene = (seconds, _) =>
        {
            (seconds == 10 ? first : second).Wait(10_000);
            return Notes($"at {seconds:0.0}");
        };
        using var session = Session();
        Play(session, Path, 10);
        await UiThread.Until(() => _core.Scenes.Any());
        session.Update(10.4, true, PlayerChapters);
        first.Set();
        await UiThread.Until(() => _core.Scenes.Count() == 2);
        Assert.Equal("at 10.0", session.Scene?.Visible[0]);
        second.Set();
        await Settle(session);
        Assert.Equal("at 10.4", session.Scene?.Visible[0]);
    });

    [Fact]
    public void Another_soundtrack_asks_again() => UiThread.Run(async () =>
    {
        _core.Local = _ => LocalFilm;
        _core.Scene = (_, original) => original ? """{"visible":[],"music":"Theme"}""" : null;
        using var session = Session();
        Play(session, Path, 10);
        await Settle(session);
        Assert.Equal("Theme", session.Scene?.Music);
        session.Update(10, false, PlayerChapters);
        await Settle(session);
        Assert.Null(session.Scene);
    });

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void An_answer_for_other_media_is_dropped(bool fails) => UiThread.Run(async () =>
    {
        using var late = new ManualResetEventSlim();
        _core.Local = path =>
        {
            if (path != Path)
                return """{"title":"New","cast":[],"chapters":[],"otherMovies":[]}""";
            late.Wait(10_000);
            return fails ? throw new OkpCoreException(OkpCoreFailure.LibraryMissing, Path) : LocalFilm;
        };
        using var session = Session();
        Play(session, Path);
        await UiThread.Until(() => !_core.Calls.IsEmpty);
        Play(session, "D:/other.mkv");
        await UiThread.Until(() => session.State == InFocusState.Ready);
        late.Set();
        await Settle(session);
        Assert.Equal((InFocusState.Ready, "New"), (session.State, session.Film?.Title));
        Assert.All(_log, line => Assert.DoesNotContain("private name", line));
    });

    [Fact]
    public void A_closed_session_stays_empty() => UiThread.Run(async () =>
    {
        using var late = new ManualResetEventSlim();
        _core.Local = _ => { late.Wait(10_000); return LocalFilm; };
        using var session = Session();
        Play(session, Path);
        await UiThread.Until(() => !_core.Calls.IsEmpty);
        session.Close();
        late.Set();
        await Settle(session);
        session.Update(20, true, PlayerChapters);
        Assert.Equal((InFocusState.Closed, null, null), (session.State, session.Film, session.Chapter));
        Assert.Equal(["local"], _core.Calls);
    });

    // ---- private session ----

    [Fact]
    public void A_private_session_asks_no_server() => UiThread.Run(async () =>
    {
        _private = true;
        _core.Stream = (_, _) => StreamFilm;
        var pages = new Pages(() => Task.FromResult<FilmPage?>(Page));
        using var session = Session(pages);
        Play(session, Location, 120);
        session.Update(130, true, PlayerChapters);
        session.SelectActor(0);
        session.Retry();
        await Settle(session);
        Assert.Equal((InFocusState.Private, "Two"), (session.State, session.Chapter?.Name));
        Assert.Empty(_core.Calls);
        Assert.Equal(0, pages.Asked);
    });

    [Fact]
    public void A_private_session_still_knows_a_local_film() => UiThread.Run(async () =>
    {
        _private = true;
        _core.Local = _ => LocalFilm;
        _core.Scene = (_, _) => Notes("Thom");
        using var session = Session();
        Play(session, Path, 30);
        await Settle(session);
        Assert.Equal(InFocusState.Ready, session.State);
        Assert.NotNull(session.Scene);
    });

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void Going_private_drops_what_the_server_said(bool noticedByPlayback) => UiThread.Run(async () =>
    {
        using var late = new ManualResetEventSlim();
        _core.Stream = (_, _) => StreamFilm;
        _core.Image = (_, _) => { late.Wait(10_000); return [1]; };
        using var session = Session(new Pages(() => Task.FromResult<FilmPage?>(Page)));
        Play(session, Location, 10);
        await UiThread.Until(() => session.Page is not null && _core.Calls.Contains("portrait 0"));

        _private = true;
        if (noticedByPlayback)
            session.Update(11, true, PlayerChapters);
        else
            session.PrivateChanged();
        late.Set();
        await Settle(session);
        Assert.Equal(InFocusState.Private, session.State);
        Assert.Equal((null, null), (session.Film, session.Page));
        Assert.Empty(session.Portraits);
        Assert.DoesNotContain("portrait 1", _core.Calls);

        _private = false;
        session.PrivateChanged();
        await Settle(session);
        Assert.Equal(InFocusState.Ready, session.State);
    });

    [Fact]
    public void A_queued_request_checks_the_private_session_again() => UiThread.Run(async () =>
    {
        _core.Stream = (_, _) => StreamFilm;
        // Private from the first portrait on, and nobody has told the session.
        _core.Image = (_, _) => { _private = true; return [1]; };
        using var session = Session();
        Play(session, Location);
        await Settle(session);
        Assert.Equal(["portrait 0"], _core.Calls.Where(call => call.StartsWith("portrait", StringComparison.Ordinal)));
        session.SelectActor(0);
        await Settle(session);
        Assert.DoesNotContain("actor 0", _core.Calls);
        Assert.True(session.OtherFilmsFailed);
    });

    // ---- the shared core is missing or old ----

    [Fact]
    public void Without_the_library_the_viewer_is_told_and_chapters_remain() => UiThread.Run(async () =>
    {
        Assert.False(File.Exists(System.IO.Path.Combine(AppContext.BaseDirectory, OkpCore.LibraryFileName)));
        foreach (string location in new[] { Path, Location })
        {
            using var session = new InFocusSession(new InFocusCore(), () => false, _log.Add);
            Play(session, location, 120);
            await Settle(session);
            Assert.Equal(InFocusState.Unavailable, session.State);
            Assert.Equal($"In Focus needs {OkpCore.LibraryFileName}, which is missing. Reinstall OK Player.", session.Notice);
            Assert.Equal("Two", session.Chapter?.Name);
            session.Update(10, true, PlayerChapters);
            Assert.Equal("One", session.Chapter?.Name);
        }
        Assert.All(_log, line => Assert.Equal("in focus: the film was not read (LibraryMissing)", line));
    });

    [Fact]
    public void A_library_without_the_function_does_not_work_here() => UiThread.Run(async () =>
    {
        _core.Local = _ => throw new EntryPointNotFoundException("okp_local_scene_movie");
        using var session = Session();
        Play(session, Path);
        await Settle(session);
        Assert.Equal(InFocusState.Unavailable, session.State);
        Assert.Contains("does not work here", session.Notice);
    });

    // ---- the server's part ----

    [Fact]
    public void An_unanswered_stream_can_be_retried() => UiThread.Run(async () =>
    {
        using var session = Session();
        Play(session, Location, 61);
        await Settle(session);
        Assert.Equal(InFocusState.Failed, session.State);
        _core.Stream = (_, _) => StreamFilm;
        session.Retry();
        await Settle(session);
        Assert.Equal((InFocusState.Ready, "Storm"), (session.State, session.Chapter?.Name));
    });

    [Fact]
    public void An_actor_shows_other_films_and_a_failure_can_be_retried() => UiThread.Run(async () =>
    {
        _core.Stream = (_, actor) => actor is null ? StreamFilm : null;
        using var session = Session();
        Play(session, Location);
        await Settle(session);
        session.SelectActor(3);
        Assert.Null(session.Actor);
        session.SelectActor(1);
        Assert.Equal((1, null, false), (session.Actor, session.OtherFilms, session.OtherFilmsFailed));
        await Settle(session);
        Assert.True(session.OtherFilmsFailed);

        _core.Stream = (_, _) => """{"title":"Sky","cast":[],"chapters":[],"otherMovies":[{"title":"Sea","year":1999},{"title":"Sun","year":null}]}""";
        session.Retry();
        await Settle(session);
        Assert.Equal([new("Sea", 1999), new("Sun")], session.OtherFilms);
        Assert.Equal("Sky", session.Film?.Title);
        Assert.Equal(3, session.Film?.Cast.Count);
        session.ShowCast();
        Assert.Equal((null, null), (session.Actor, session.OtherFilms));
    });

    [Fact]
    public void Another_actor_drops_the_answer_for_the_first() => UiThread.Run(async () =>
    {
        using var late = new ManualResetEventSlim();
        _core.Stream = (_, actor) =>
        {
            if (actor == 0)
                late.Wait(10_000);
            return actor is null ? StreamFilm
                : $$"""{"title":"Sky","cast":[],"chapters":[],"otherMovies":[{"title":"With {{actor}}"}]}""";
        };
        using var session = Session();
        Play(session, Location);
        await Settle(session);
        session.SelectActor(0);
        await UiThread.Until(() => _core.Calls.Contains("actor 0"));
        session.SelectActor(1);
        await UiThread.Until(() => session.OtherFilms is not null);
        late.Set();
        await Settle(session);
        Assert.Equal((1, "With 1"), (session.Actor, Assert.Single(session.OtherFilms!).Title));
    });

    [Fact]
    public void Portraits_arrive_one_by_one_and_a_bad_one_is_skipped() => UiThread.Run(async () =>
    {
        _core.Stream = (_, _) => StreamFilm;
        _core.Image = (_, actor) => actor switch
        {
            0 => throw new OkpCoreException(OkpCoreFailure.InvalidResponse, Location),
            1 => null,
            _ => [7],
        };
        using var session = Session();
        var loaded = new List<int>();
        session.PortraitLoaded += loaded.Add;
        Play(session, Location);
        await Settle(session);
        Assert.Equal([2], loaded);
        Assert.Equal([7], session.Portraits[2]);
        Assert.Equal(InFocusState.Ready, session.State);
        Assert.DoesNotContain("secret", Assert.Single(_log));
    });

    [Fact]
    public void The_film_page_is_optional() => UiThread.Run(async () =>
    {
        _core.Stream = (_, _) => StreamFilm;
        using (var session = Session(new Pages(() => Task.FromResult<FilmPage?>(Page))))
        {
            Play(session, Location);
            await Settle(session);
            Assert.Same(Page, session.Page);
        }
        using (var session = Session(new Pages(() => throw new InvalidOperationException(Location))))
        {
            Play(session, Location);
            await Settle(session);
            Assert.Equal((InFocusState.Ready, null), (session.State, session.Page));
        }
        Assert.Equal(["in focus: the film page was not read (InvalidOperationException)"], _log);
    });
}
