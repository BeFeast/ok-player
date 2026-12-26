using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Core.Playlists;
using OkPlayer.Tests.Jellyfin;

namespace OkPlayer.Tests.Playlists;

/// <summary>The model behind the Playlists window.</summary>
public sealed class SavedPlaylistsTests : IDisposable
{
    private const string Page = "https://www.youtube.com/playlist?list=PL1234567890";
    private static readonly string Profile = new('a', 64);

    private readonly JellyfinFixture _app = new();
    private readonly FakeLibrary _library = new();
    private readonly SavedPlaylists _playlists;
    private readonly List<string> _notes = [];
    private Func<string, CancellationToken, IReadOnlyList<PlaylistEntry>> _page = (_, _) => [Video("one"), Video("two")];
    private Func<IReadOnlyList<PlaylistEntry>, CancellationToken, Task<IReadOnlyList<EntryState>>> _look =
        (entries, _) => Task.FromResult<IReadOnlyList<EntryState>>(
            [.. entries.Select(entry => entry.Label.StartsWith('!') ? EntryState.Missing : EntryState.Present)]);

    public SavedPlaylistsTests()
    {
        _playlists = new SavedPlaylists(_library, _app.Service, () => _app.Private, () => true,
            (url, cancel) => _page(url, cancel), (entries, cancel) => _look(entries, cancel));
        _playlists.Notified += _notes.Add;
    }

    public void Dispose()
    {
        _playlists.Dispose();
        _app.Dispose();
    }

    private static PlaylistEntry File(string name) => new(name, new PlaylistSource.Local($"/films/{name}.mkv"));

    private static PlaylistEntry Video(string name) =>
        new(name, new PlaylistSource.YouTube("https://www.youtube.com/watch?v=" + name.PadRight(11, '0')));

    private static PlaylistEntry Title(string name, string profile) =>
        new(name, new PlaylistSource.Jellyfin(profile, Guid.Parse("00000000-0000-0000-0000-0000000000a1"), "e1"));

    private static PlayerQueue Queue(params string[] names) =>
        new([.. names.Select(name => new QueuedItem($"/films/{name}.mkv", name))]);

    private void SignsInAs(string profile) =>
        _app.Core["visibility"] = _ => $$"""{"libraries":[],"viewing":true,"writable":true,"playlistProfile":"{{profile}}"}""";

    private static async Task Until(Func<bool> done)
    {
        for (int i = 0; i < 500 && !done(); i++)
            await Task.Delay(10);
        Assert.True(done());
    }

    private SavedPlaylist Only => Assert.Single(_playlists.Playlists);

    [Fact]
    public async Task Looking_at_a_queue_saves_nothing_and_saving_it_shows_it()
    {
        await _playlists.ReloadAsync();
        var queue = await _playlists.CaptureAsync(Queue("b", "a"));
        Assert.Empty(_library.Saved);

        Assert.True(await _playlists.SaveCopyAsync("  Evening ", queue!.Entries));

        Assert.Equal("Evening", Only.Label);
        Assert.Equal(Only, _playlists.Selection);
        Assert.Equal([File("b"), File("a")], _playlists.Entries!);
        Assert.Equal(["Saved to Playlists"], _notes);
        Assert.False(_playlists.Busy);
    }

    [Fact]
    public async Task A_playlist_is_replaced_renamed_and_removed_and_stays_the_same_one()
    {
        var id = _library.SaveSnapshot("Evening", [File("a")]);
        _library.SaveSnapshot("Other", [File("z")]);
        await _playlists.ReloadAsync();
        _playlists.Select(_playlists.Playlists[0]);

        Assert.True(await _playlists.ReplaceAsync(_playlists.Playlists[0], [File("c"), File("b")]));
        Assert.Equal([File("c"), File("b")], _playlists.Entries!);
        Assert.True(await _playlists.RenameAsync(_playlists.Playlists[0], " Night "));
        Assert.Equal([(id, "Night")], _playlists.Playlists.Take(1).Select(playlist => (playlist.Id, playlist.Label)));
        Assert.Equal(id, _playlists.Selection!.Id);

        Assert.True(await _playlists.RemoveAsync(_playlists.Playlists[0]));
        Assert.Equal("Other", Only.Label);
        Assert.Null(_playlists.Selection);
        Assert.Null(_playlists.Entries);
    }

    [Theory]
    [InlineData(PlaylistLibraryError.InvalidData, "left unchanged")]
    [InlineData(PlaylistLibraryError.Unavailable, "Nothing was changed")]
    public async Task A_library_that_cannot_be_used_is_said_and_what_was_shown_stays(PlaylistLibraryError failure, string why)
    {
        _library.SaveSnapshot("Evening", [File("a")]);
        await _playlists.ReloadAsync();
        _library.Failure = failure;

        Assert.False(await _playlists.SaveCopyAsync("New", [File("b")]));
        Assert.Contains(why, _playlists.Problem);
        Assert.False(await _playlists.ReloadAsync());
        Assert.Contains(why, _playlists.Problem);
        Assert.True(_playlists.ReloadHelps);
        Assert.Equal("Evening", Only.Label);
        Assert.Empty(_notes);

        _library.Failure = null;
        Assert.True(await _playlists.ReloadAsync());
        Assert.Null(_playlists.Problem);
        Assert.False(_playlists.ReloadHelps);
    }

    [Fact]
    public async Task A_playlist_another_window_removed_leaves_the_list_with_a_reason()
    {
        var id = _library.SaveSnapshot("Evening", [File("a")]);
        await _playlists.ReloadAsync();
        var shown = Only;
        _library.Remove(id);

        Assert.False(await _playlists.RenameAsync(shown, "Night"));
        Assert.Contains("no longer", _playlists.Problem);
        Assert.Empty(_playlists.Playlists);
    }

    [Fact]
    public async Task A_name_the_core_refuses_is_said_and_changes_nothing()
    {
        _library.SaveSnapshot("Evening", [File("a")]);
        await _playlists.ReloadAsync();
        Assert.False(await _playlists.RenameAsync(Only, "https://example.org"));
        Assert.Contains("name", _playlists.Problem);
        Assert.False(_playlists.ReloadHelps); // another name does
        Assert.Equal("Evening", Only.Label);
    }

    [Fact]
    public async Task Missing_files_are_marked_when_the_disk_answers_and_the_window_does_not_wait_for_it()
    {
        _library.SaveSnapshot("Evening", [File("!gone"), File("a")]);
        await _playlists.ReloadAsync();
        var disk = new TaskCompletionSource<IReadOnlyList<EntryState>>();
        _look = (_, _) => disk.Task;

        _playlists.Select(Only);
        Assert.Equal(2, _playlists.Entries!.Count);
        Assert.Null(_playlists.States);

        disk.SetResult([EntryState.Missing, EntryState.Present]);
        await Until(() => _playlists.States is not null);
        Assert.Equal([EntryState.Missing, EntryState.Present], _playlists.States!);
    }

    [Fact]
    public async Task A_late_answer_about_another_playlist_marks_nothing()
    {
        _library.SaveSnapshot("One", [File("a")]);
        _library.SaveSnapshot("Two", [Video("v")]);
        await _playlists.ReloadAsync();
        var disk = new TaskCompletionSource<IReadOnlyList<EntryState>>();
        _look = (_, _) => disk.Task;
        _playlists.Select(_playlists.Playlists[0]);
        _playlists.Select(_playlists.Playlists[1]);
        disk.SetResult([EntryState.Missing]);
        await Task.Delay(50);
        Assert.Null(_playlists.States);
    }

    [Fact]
    public async Task Playing_skips_what_is_missing_and_the_playlist_keeps_it()
    {
        _library.SaveSnapshot("Evening", [File("!gone"), File("b"), File("a")]);
        await _playlists.ReloadAsync();
        var play = await _playlists.PrepareAsync(Only);
        Assert.Equal(["b", "a"], play!.Items.Select(item => item.Title));
        Assert.NotNull(play.Notice);
        Assert.Equal(3, ((PlaylistContent.Snapshot)_library.Saved[0].Content).Entries.Count);

        Assert.Null(await _playlists.PrepareAsync(Only, start: 0));
        Assert.Contains("!gone", _playlists.Problem);
    }

    [Fact]
    public async Task The_latest_choice_is_played()
    {
        _library.SaveSnapshot("Slow", [File("a")]);
        _library.SaveSnapshot("Fast", [File("b")]);
        await _playlists.ReloadAsync();
        var disk = new TaskCompletionSource<IReadOnlyList<EntryState>>();
        _look = (entries, _) => entries[0].Label == "a" ? disk.Task
            : Task.FromResult<IReadOnlyList<EntryState>>([EntryState.Present]);

        var slow = _playlists.PrepareAsync(_playlists.Playlists[0]);
        Assert.Equal("Slow", _playlists.Opening!.Label);
        Assert.Equal("Fast", (await _playlists.PrepareAsync(_playlists.Playlists[1]))!.Label);
        disk.SetResult([EntryState.Present]);
        Assert.Null(await slow);
        Assert.Null(_playlists.Opening);
        Assert.Null(_playlists.Problem);
    }

    // ---- YouTube ----

    [Fact]
    public async Task A_youtube_playlist_is_shown_before_it_is_saved_as_a_link_or_a_copy()
    {
        var page = await _playlists.LookUpAsync($" {Page} ", CancellationToken.None);
        Assert.Equal((Page, "one", 2), (page.Url, page.Name, page.Entries.Count));
        Assert.Empty(_library.Saved);

        Assert.True(await _playlists.SaveLinkAsync("Link", page));
        Assert.True(await _playlists.SaveCopyAsync("Copy", page.Entries));
        Assert.Equal(new PlaylistContent.Original(Page), _library.Saved[0].Content);
        Assert.Equal(page.Entries, ((PlaylistContent.Snapshot)_library.Saved[1].Content).Entries);
    }

    [Fact]
    public async Task A_saved_link_plays_what_the_page_holds_now()
    {
        _library.SaveOriginal("Link", Page);
        await _playlists.ReloadAsync();
        _playlists.Select(Only);
        await Until(() => _playlists.Entries is not null);
        Assert.False(_playlists.LoadingEntries);

        _page = (_, _) => [Video("three"), Video("one")];
        Assert.Equal(["three", "one"], (await _playlists.PrepareAsync(Only))!.Items.Select(item => item.Title));
    }

    [Fact]
    public async Task A_lookup_ends_at_once_when_it_is_cancelled_and_says_why_it_failed()
    {
        using var release = new ManualResetEventSlim();
        using var cancel = new CancellationTokenSource();
        _page = (_, _) => { release.Wait(TimeSpan.FromSeconds(30)); return []; };
        var lookup = _playlists.LookUpAsync(Page, cancel.Token);
        cancel.Cancel();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => lookup.WaitAsync(TimeSpan.FromSeconds(10)));
        release.Set();

        _page = (_, _) => throw new PlaylistPreviewException(PlaylistPreviewError.PlaylistTooLong);
        var problem = await Assert.ThrowsAsync<PlaylistProblem>(() => _playlists.LookUpAsync(Page, CancellationToken.None));
        Assert.Contains("500", problem.Message);
        _page = (_, _) => throw new PlaylistPreviewException(PlaylistPreviewError.PlaylistUnavailable); // also without a network
        problem = await Assert.ThrowsAsync<PlaylistProblem>(() => _playlists.LookUpAsync(Page, CancellationToken.None));
        Assert.Contains("connection", problem.Message);
        Assert.Empty(_library.Saved);
    }

    // ---- Jellyfin ----

    /// <summary>The server was away for the policy, and this window asks it when it opens (#1673).</summary>
    [Fact]
    public Task A_playlist_that_waits_for_the_server_is_there_when_it_answers() => Ui.RunAsync(async () =>
    {
        _library.SaveSnapshot("Secret", [Title("Night", Profile)]);
        SignsInAs(Profile);
        await _app.SignInAsync();
        _app.Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        int before = _app.Core.Requests("visibility").Count;

        await _playlists.ReloadAsync();
        await Until(() => _app.Core.Requests("visibility").Count == before + 1);
        await Record.ExceptionAsync(_app.Service.AskServerAsync); // that answer is there
        Assert.Equal("1 playlist with Jellyfin titles is hidden. Your Jellyfin server has to answer to see it.", _playlists.HiddenNote);

        SignsInAs(Profile);
        await _playlists.PrivateChangedAsync(); // as when the window opens anew
        await Until(() => _playlists.Playlists.Count == 1);
        Assert.Null(_playlists.HiddenNote);
    });

    [Fact]
    public async Task A_playlist_of_another_account_is_counted_but_not_named_until_that_account_is_there()
    {
        _library.SaveSnapshot("Files", [File("a")]);
        _library.SaveSnapshot("Secret", [File("a"), Title("Night", Profile)]);
        await _playlists.ReloadAsync();
        Assert.Equal("Files", Only.Label);
        Assert.Contains("Sign in to Jellyfin", _playlists.HiddenNote);
        Assert.DoesNotContain("Secret", _playlists.HiddenNote);

        SignsInAs(new string('b', 64));
        await _app.SignInAsync();
        Assert.Equal("Files", Only.Label);
        Assert.Contains("account that saved", _playlists.HiddenNote);

        SignsInAs(Profile);
        await _app.SignInAsync();
        Assert.Equal(["Files", "Secret"], _playlists.Playlists.Select(playlist => playlist.Label));
        Assert.Null(_playlists.HiddenNote);

        await _app.Service.SignOutAsync();
        Assert.Equal("Files", Only.Label);
    }

    [Fact]
    public async Task A_saved_sign_in_is_used_only_when_a_playlist_needs_it()
    {
        SignsInAs(Profile);
        _app.Store.Saved = new JellyfinSavedSession(FakeJellyfin.Server, FakeJellyfin.Token);
        _library.SaveSnapshot("Files", [File("a")]);
        await _playlists.ReloadAsync();
        Assert.Equal(0, _app.Store.Loads);

        _library.SaveSnapshot("Films", [Title("Night", Profile)]);
        await _playlists.ReloadAsync();
        await Until(() => _playlists.Playlists.Count == 2);
    }

    [Fact]
    public async Task Jellyfin_titles_play_from_new_locations_that_open_again_and_keep_their_places()
    {
        SignsInAs(Profile);
        await _app.SignInAsync();
        var batch = Guid.NewGuid();
        _app.Core["prepareplaylist"] = _ =>
            $$"""{"playlistBatch":"{{batch}}","playlistStreams":["okpjellyfin://p1/Jellyfin.mkv","okpjellyfin://p2/Jellyfin.mkv"]}""";
        _app.Core["activateplaylist"] = _ => "{}";
        _library.SaveSnapshot("Films", [Title("Night", Profile), File("a"), Title("Dawn", Profile)]);
        await _playlists.ReloadAsync();

        var play = (await _playlists.PrepareAsync(Only))!;
        Assert.Equal(["okpjellyfin://p1/Jellyfin.mkv", "/films/a.mkv", "okpjellyfin://p2/Jellyfin.mkv"], play.Items.Select(item => item.Path));
        var source = _app.Core.Requests("prepareplaylist").Single().GetProperty("sources")[0];
        Assert.Equal(("jellyfin", Profile, "e1"), (source.GetProperty("kind").GetString(),
            source.GetProperty("profile").GetString(), source.GetProperty("edition").GetString()));

        var queue = new JellyfinQueue(() => _app.Service, () => true);
        queue.Remember(play);
        Assert.Equal("Dawn", queue.TitleOf(play.Items[2].Path));
        await _app.Service.ActivatePlaylistAsync(play.Jellyfin!);
        Assert.Equal(batch.ToString(), _app.Core.Requests("activateplaylist").Single().GetProperty("batch").GetString());
        for (int i = 0; i < 2; i++) // back and forth in Up Next
        {
            var (playback, problem) = await queue.ReopenAsync(play.Items[2].Path, () => play.ToPlaylist());
            Assert.Null(problem);
            Assert.Equal(play.Items[2].Path, playback!.Stream);
            _app.Service.Watch(playback);
            _app.Service.Observe(100, 5000, playing: true);
        }
        Assert.Empty(_app.Core.Requests("play"));
        await Until(() => _app.Core.Requests("observe").Count > 0);
        Assert.All(_app.Core.Requests("observe"), told => Assert.Equal(play.Items[2].Path, told.GetProperty("stream").GetString()));
        _app.Service.StopWatching();

        _app.Service.PlaylistInUse = () => true;
        _app.Core["children"] = _ => FakeJellyfin.Refusal; // of any library: the titles came from none
        await Assert.ThrowsAsync<JellyfinException>(() => _app.Service.ChildrenAsync("r", "p", 0));
        Assert.True(_app.Service.OpensAgain(play.Items[2].Path));
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync); // it would withdraw the queue
        _app.Service.PlaylistInUse = () => false;
        await _app.Service.RefreshAsync();
        Assert.NotNull((await queue.ReopenAsync(play.Items[2].Path, () => play.ToPlaylist())).Problem);
    }

    // ---- the private session ----

    [Fact]
    public async Task A_private_session_shows_and_saves_nothing_until_it_ends()
    {
        _library.SaveSnapshot("Evening", [File("a")]);
        await _playlists.ReloadAsync();
        var known = Only;
        _playlists.Select(known);

        _app.Private = true;
        await _playlists.PrivateChangedAsync();
        Assert.Empty(_playlists.Playlists);
        Assert.Null(_playlists.Selection);
        Assert.Null(_playlists.Entries);
        Assert.False(await _playlists.SaveCopyAsync("New", [File("b")]));
        Assert.False(await _playlists.RemoveAsync(known));
        Assert.Null(await _playlists.CaptureAsync(Queue("b")));
        Assert.Null(await _playlists.PrepareAsync(known));
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => _playlists.LookUpAsync(Page, CancellationToken.None));
        Assert.Equal([known], _library.Saved);

        _app.Private = false;
        await _playlists.PrivateChangedAsync();
        Assert.Equal("Evening", Only.Label);
    }

    [Fact]
    public async Task A_private_session_that_begins_when_a_save_was_already_asked_for_counts()
    {
        await _playlists.ReloadAsync();
        _playlists.Changed += () => _app.Private = true; // the save has begun, and nobody has told the window yet

        Assert.False(await _playlists.SaveCopyAsync("Secret", [File("a")]));
        Assert.Empty(_library.Saved);
    }

    [Fact]
    public async Task A_change_that_ends_in_a_private_session_does_not_name_the_playlist()
    {
        _library.SaveSnapshot("Secret", [File("a")]);
        await _playlists.ReloadAsync();
        using var writing = new SemaphoreSlim(0);
        using var release = new ManualResetEventSlim();
        _library.Writing = () => { writing.Release(); release.Wait(TimeSpan.FromSeconds(30)); };
        var removal = _playlists.RemoveAsync(Only);
        await writing.WaitAsync();

        _app.Private = true;
        await _playlists.PrivateChangedAsync();
        release.Set();

        Assert.False(await removal);
        Assert.Empty(_notes);
        Assert.Empty(_library.Saved); // the viewer had asked for it before
    }

    [Fact]
    public async Task Closing_the_window_does_not_stop_what_is_about_to_play()
    {
        _library.SaveSnapshot("Evening", [File("a")]);
        _library.SaveSnapshot("Gone", [File("!b")]);
        await _playlists.ReloadAsync();
        var look = _look;
        var disk = new TaskCompletionSource();
        _look = async (entries, cancel) => { await disk.Task; return await look(entries, cancel); };

        var play = _playlists.PrepareAsync(_playlists.Playlists[0]);
        _playlists.Dispose();
        disk.SetResult();
        Assert.Equal("a", (await play)!.First.Title);
        Assert.Null(await _playlists.PrepareAsync(_playlists.Playlists[1])); // nothing new begins
    }

    [Fact]
    public async Task Why_it_does_not_play_is_known_after_the_window_closed_and_the_player_can_stop_it()
    {
        _library.SaveSnapshot("Gone", [File("!b")]);
        await _playlists.ReloadAsync();
        var disk = new TaskCompletionSource<IReadOnlyList<EntryState>>();
        _look = (_, _) => disk.Task;
        var play = _playlists.PrepareAsync(Only);
        _playlists.Dispose();
        disk.SetResult([EntryState.Missing]);
        Assert.Null(await play);
        Assert.Contains("Nothing in this playlist", _playlists.Problem);
        Assert.False(_playlists.ReloadHelps);

        using var other = new SavedPlaylists(_library, _app.Service, () => false, () => true, (_, _) => [],
            (_, _) => new TaskCompletionSource<IReadOnlyList<EntryState>>().Task);
        await other.ReloadAsync();
        play = other.PrepareAsync(other.Playlists[0]);
        other.CancelOpening();
        Assert.Null(await play.WaitAsync(TimeSpan.FromSeconds(10)));
        Assert.Null(other.Problem);
    }

    [Fact]
    public async Task What_is_being_typed_is_cleared_only_when_the_search_really_ends()
    {
        int ended = 0;
        _playlists.SearchEnded += () => ended++;
        _library.SaveOriginal("Link", Page);
        await _playlists.ReloadAsync();
        _playlists.Select(Only);
        await Until(() => _playlists.Entries is not null); // a lookup has finished
        await _playlists.SaveCopyAsync("One", [File("a")]);
        Assert.Equal(0, ended);

        _playlists.Query = "one";
        await _playlists.SaveCopyAsync("Two", [File("b")]);
        Assert.Equal(1, ended);

        _app.Private = true; // also for what was typed but not searched yet
        await _playlists.PrivateChangedAsync();
        Assert.Equal(2, ended);
    }

    [Fact]
    public async Task What_was_loading_when_the_private_session_began_does_not_come_back()
    {
        _library.SaveOriginal("Link", Page);
        await _playlists.ReloadAsync();
        using var release = new ManualResetEventSlim();
        _page = (_, _) => { release.Wait(TimeSpan.FromSeconds(30)); return [Video("one")]; };
        _playlists.Select(Only);
        var play = _playlists.PrepareAsync(Only);

        _app.Private = true;
        await _playlists.PrivateChangedAsync();
        release.Set();
        Assert.Null(await play);
        await Task.Delay(50);
        Assert.Null(_playlists.Entries);
        Assert.Null(_playlists.Problem);
    }

    [Fact]
    public async Task The_search_finds_names_tracks_and_sources_and_a_new_playlist_ends_it()
    {
        _library.SaveSnapshot("Evening", [File("Alpha")]);
        _library.SaveOriginal("Link", Page);
        await _playlists.ReloadAsync();
        foreach (var (text, found) in new[] { ("even", "Evening"), ("ALPHA", "Evening"), ("youtube", "Link") })
        {
            _playlists.Query = text;
            Assert.Equal(found, Assert.Single(_playlists.Visible).Label);
        }
        _playlists.Query = "nothing";
        Assert.Empty(_playlists.Visible);
        await _playlists.SaveCopyAsync("New", [File("b")]);
        Assert.Equal(3, _playlists.Visible.Count);
    }
}
