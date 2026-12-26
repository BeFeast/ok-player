using OkPlayer.Core.Jellyfin;
using OkPlayer.Core.Playlists;
using static OkPlayer.Tests.Jellyfin.FakeJellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>The films started on the server, on Home: when they are asked for, and that nothing moves when they
/// come. The shelf is written for the UI thread, so every test runs on one.</summary>
public sealed class JellyfinShelfTests : IDisposable
{
    private static readonly LocalFilm Local = new("/films/other.mkv", null, 0);

    private readonly JellyfinFixture _app = new();
    private readonly JellyfinShelf _shelf;
    private readonly List<(bool Shown, string? Message, int Films)> _drawn = [];

    private FakeJellyfin Core => _app.Core;

    public JellyfinShelfTests()
    {
        _app.Store.Saved = new JellyfinSavedSession(Server, Token);
        _shelf = new JellyfinShelf(_app.Service, () => _app.Store.Saved is not null, () => _app.Private);
        _shelf.Changed += () => _drawn.Add((_shelf.Shown, _shelf.Message, _shelf.Films.Count));
        Resume("a", "b");
    }

    public void Dispose()
    {
        _shelf.Dispose();
        _app.Dispose();
    }

    private void Resume(params string[] ids) =>
        Core["resume"] = _ => Items([.. ids.Select(id => Video(id, "Film " + id, position: 600))]);

    private IEnumerable<string> Ids => _shelf.Films.Select(film => film.Id);

    private async Task SettleAsync()
    {
        for (Task? last = null; last != _shelf.Background;)
            await (last = _shelf.Background);
    }

    private async Task OpenAsync(params LocalFilm[] locals)
    {
        _shelf.Close();
        _shelf.Open(locals);
        await SettleAsync();
    }

    [Fact]
    public Task Home_does_not_wait_and_the_row_has_its_place_before_the_server_answers() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        Core["restore"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return """{"user":"Ada","hint":"aGludA=="}""";
        };
        _shelf.Open([Local]);
        Assert.True(_shelf.Shown);
        Assert.Equal(JellyfinShelf.Asking, _shelf.Message);

        release.Set();
        await SettleAsync();
        Assert.Equal(["a", "b"], Ids);
        Assert.Null(_shelf.Message);
        Assert.All(_drawn, drawn => Assert.True(drawn.Shown));
    });

    /// <summary>The server stays away while the private session begins and ends, and comes back later (#1673).</summary>
    [Fact]
    public Task The_row_says_what_is_wrong_and_not_that_a_private_session_is_on() => Ui.RunAsync(async () =>
    {
        await OpenAsync();
        Assert.Equal(["a", "b"], Ids);
        var works = Core["visibility"];
        Core["visibility"] = _ => Error("Unreachable.");
        foreach (bool on in new[] { true, false })
        {
            _app.Private = on;
            _shelf.PrivateChanged();
            await Assert.ThrowsAsync<JellyfinException>(_app.Service.PrivateChangedAsync);
            await SettleAsync();
            Assert.Empty(Ids);
        }
        Assert.Equal("Unreachable.", _shelf.Message);

        Core["visibility"] = works;
        await OpenAsync();
        await SettleAsync();
        Assert.Equal(["a", "b"], Ids);
    });

    /// <summary>As when the server is so quick that the account is there before the first wait: its films are what the
    /// tests here wait for, and not the load that only restored it.</summary>
    [Fact]
    public Task A_load_that_begins_inside_another_is_the_one_to_wait_for() => Ui.RunAsync(async () =>
    {
        Task? inner = null;
        _shelf.Changed += () =>
        {
            if (inner is not null)
                return;
            inner = Task.CompletedTask; // once
            _shelf.Open([Local]);
            inner = _shelf.Background;
        };
        _shelf.Open([]);
        Assert.NotNull(inner);
        Assert.NotSame(Task.CompletedTask, inner);
        Assert.Same(inner, _shelf.Background);
        await SettleAsync();
        Assert.Equal(["a", "b"], Ids);
    });

    [Fact]
    public Task Without_a_sign_in_there_is_no_row_and_no_request() => Ui.RunAsync(async () =>
    {
        _app.Store.Saved = null;
        await OpenAsync();
        Assert.False(_shelf.Shown);
        Assert.Empty(Core.Actions);
        Assert.Equal(0, Core.Opened);
    });

    [Fact]
    public Task A_row_with_nothing_in_it_keeps_its_place_until_home_is_opened_again() => Ui.RunAsync(async () =>
    {
        Resume();
        await OpenAsync();
        Assert.True(_shelf.Shown);
        Assert.Equal(JellyfinShelf.Nothing, _shelf.Message);

        Resume("a");
        await OpenAsync();
        Assert.False(_shelf.Shown); // the films came after the page was laid out
        await OpenAsync();
        Assert.True(_shelf.Shown);
        Assert.Equal(["a"], Ids);
    });

    [Fact]
    public Task A_server_that_fails_is_named_in_the_row_and_asked_again_the_next_time() => Ui.RunAsync(async () =>
    {
        Core["restore"] = _ => Error("Could not reach Jellyfin.");
        await OpenAsync();
        Assert.True(_shelf.Shown);
        Assert.StartsWith("Could not reach Jellyfin.", _shelf.Message);

        Core["restore"] = _ => """{"user":"Ada"}""";
        await OpenAsync();
        Assert.Equal(["a", "b"], Ids);

        Core["resume"] = _ => Error("Could not reach Jellyfin.");
        await OpenAsync();
        Assert.Equal(["a", "b"], Ids); // better than none
    });

    [Fact]
    public Task Cards_stay_where_they_are_while_home_is_in_front() => Ui.RunAsync(async () =>
    {
        await OpenAsync();
        Core["resume"] = _ => Items(Video("c", "New"), Video("b", "Film b", position: 900));
        await OpenAsync();
        Assert.Equal(["a", "b", "c"], Ids);
        Assert.Equal(900, _shelf.Films[1].Position);
        await OpenAsync();
        Assert.Equal(["c", "b"], Ids); // now in the order of the server
    });

    /// <summary>A click that was meant for a card must not open the one that took its place.</summary>
    [Fact]
    public Task Cards_stay_also_when_every_film_of_them_has_ended_behind_home() => Ui.RunAsync(async () =>
    {
        async Task StopsAsync(params string[] left)
        {
            Core["history"] = _ => Home([.. left.Select(id => Video(id, "Film " + id, position: 600))], []);
            await _app.Service.ClearViewingAsync(); // says that a place was saved, as a film that is stopped does
            await SettleAsync();
        }

        Core["visibility"] = _ => """{"viewing":true,"writable":true,"libraries":[]}""";
        Core["history"] = _ => Home([Video("a", "Film a", position: 600), Video("b", "Film b", position: 600)], []);
        await OpenAsync();
        Assert.Equal(["a", "b"], Ids);
        _drawn.Clear();

        await StopsAsync();
        Assert.Equal(["a", "b"], Ids);
        await StopsAsync("c");
        Assert.Equal(["a", "b", "c"], Ids);
        Assert.All(_drawn, drawn => Assert.InRange(drawn.Films, 2, 3));

        await OpenAsync();
        Assert.Equal(["c"], Ids); // now in order
    });

    [Fact]
    public Task The_places_kept_on_this_computer_count() => Ui.RunAsync(async () =>
    {
        Core["visibility"] = _ => """{"viewing":true,"writable":true,"libraries":[]}""";
        Core["history"] = _ => Home([Video("b", "Film b", position: 1800)], []);
        await OpenAsync();
        Assert.Equal(1800, Assert.Single(_shelf.Films).Position);

        Core["history"] = _ => Error("Could not reach Jellyfin.");
        _shelf.Close();
        await OpenAsync();
        await OpenAsync();
        Assert.Equal(["a", "b"], Ids); // what the server said is good enough
    });

    [Fact]
    public Task A_film_that_is_there_as_a_local_card_is_shown_once() => Ui.RunAsync(async () =>
    {
        var twin = new LocalFilm("/films/Film a.mkv", null, 7200);
        await OpenAsync(twin);
        Assert.Equal(["b"], Ids);
        _shelf.LocalsChanged([Local]);
        Assert.Equal(["b", "a"], Ids); // after the one that is shown
        _shelf.LocalsChanged([twin]);
        Assert.Equal(["b", "a"], Ids); // nothing goes from under the pointer
        await OpenAsync(twin);
        Assert.Equal(["b"], Ids);

        Resume("a");
        await OpenAsync(Local);
        await OpenAsync(twin);
        Assert.False(_shelf.Shown); // nothing is left for the row
    });

    // ---- the private session, the account and the history ----

    [Fact]
    public Task A_private_session_hides_the_films_at_once_and_asks_for_nothing() => Ui.RunAsync(async () =>
    {
        await OpenAsync();
        int asked = Core.Requests("resume").Count;
        _app.Private = true;
        _shelf.PrivateChanged();
        Assert.Empty(_shelf.Films);
        Assert.Equal(JellyfinShelf.Hidden, _shelf.Message);
        Assert.True(_shelf.Shown); // its place stays
        await _app.Service.PrivateChangedAsync();
        await OpenAsync();
        Assert.False(_shelf.Shown);
        Assert.Equal(asked, Core.Requests("resume").Count);

        _app.Private = false;
        _shelf.PrivateChanged();
        await _app.Service.PrivateChangedAsync();
        await SettleAsync();
        await OpenAsync();
        Assert.Equal(["a", "b"], Ids);
    });

    [Fact]
    public Task An_answer_from_before_the_private_session_is_dropped() => Ui.RunAsync(async () =>
    {
        await OpenAsync();
        using var arrived = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        Core["resume"] = _ =>
        {
            arrived.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return Items(Video("z", "Late"));
        };
        _shelf.Open([]);
        Assert.True(arrived.Wait(TimeSpan.FromSeconds(10)));
        _app.Private = true;
        _shelf.PrivateChanged();
        release.Set();
        await SettleAsync();
        Assert.Empty(_shelf.Films);
    });

    [Fact]
    public Task Signing_in_elsewhere_brings_the_row_and_signing_out_empties_it() => Ui.RunAsync(async () =>
    {
        _app.Store.Saved = null;
        await OpenAsync();
        await _app.SignInAsync();
        await SettleAsync();
        Assert.True(_shelf.Shown);
        Assert.Equal(["a", "b"], Ids);

        await _app.Service.SignOutAsync();
        Assert.Empty(_shelf.Films);
        await OpenAsync();
        Assert.False(_shelf.Shown);
    });

    [Fact]
    public Task Home_and_the_jellyfin_window_restore_the_sign_in_once() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim(); // the window opens while Home still restores
        Core["restore"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return """{"user":"Ada","hint":"aGludA=="}""";
        };
        _shelf.Open([]);
        Task<bool> window = _app.Service.RestoreAsync();
        release.Set();
        Assert.True(await window);
        await SettleAsync();
        Assert.Single(Core.Requests("restore"));
        Assert.Equal(["a", "b"], Ids);
    });

    [Fact]
    public Task Deleting_the_history_empties_the_row_before_the_server_is_asked_again() => Ui.RunAsync(async () =>
    {
        await OpenAsync();
        _drawn.Clear();
        Resume("b");
        _shelf.Clear();
        Assert.Equal(0, _drawn[0].Films);
        await SettleAsync();
        Assert.Equal(["b"], Ids);
    });

    [Fact]
    public Task The_queue_knows_which_film_a_location_is() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        var film = (await _app.Service.ContinueWatchingAsync())[0];
        var titles = new JellyfinQueue(() => _app.Service, () => true);
        titles.Remember((await _app.Service.PlayAsync(film)).Playback!);
        Assert.True(titles.Is(FakeJellyfin.Stream, film with { Position = 0 }));
        Assert.False(titles.Is(FakeJellyfin.Stream, film with { Id = "other" }));
        Assert.False(titles.Is(null, film));

        var item = Guid.NewGuid();
        titles.Remember(new PlaylistToPlay("Evening", [new PlaylistItem("okpjellyfin://p1/Jellyfin.mkv", "Night", item)], 0, null, null));
        Assert.True(titles.Is("okpjellyfin://p1/Jellyfin.mkv", film with { Id = item.ToString("N") })); // as the core writes it
        Assert.False(titles.Is("okpjellyfin://p1/Jellyfin.mkv", film));
    });

    /// <summary>Otherwise cards that are shown stay until Home is opened again.</summary>
    [Fact]
    public Task A_film_of_a_library_that_is_refused_leaves_Home_at_once() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        await OpenAsync(Local);
        Assert.Equal(["a", "b"], Ids);
        Resume("b");
        Core["children"] = _ => Refusal;
        await Assert.ThrowsAsync<JellyfinException>(() => _app.Service.ChildrenAsync(Movies, Movies, 0));
        Assert.DoesNotContain("a", Ids);
        await SettleAsync();
        Assert.Equal(["b"], Ids);
        Assert.True(_shelf.Shown);
        Assert.Single(Core.Requests("visibility"));
    });
}
