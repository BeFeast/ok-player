using OkPlayer.Core;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Core.Playlists;
using OkPlayer.Tests.Playlists;
using static OkPlayer.Tests.Jellyfin.FakeJellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>Songs of the server: an album is listed whole, and becomes the music queue from the song that was clicked
/// on.</summary>
public sealed class JellyfinMusicTests : IDisposable
{
    private const string Music = "00000000000000000000000000000005";
    private const string Dawn = "00000000000000000000000000000006";
    private const string Mixed = "00000000000000000000000000000007";

    private readonly JellyfinFixture _app = new();
    private readonly JellyfinBrowser _browser;
    private readonly JellyfinQueue _titles;
    private bool _canPlay = true;
    private int _chosen;

    private FakeJellyfin Core => _app.Core;

    public JellyfinMusicTests()
    {
        Core["visibility"] = _ => $$"""
            {"libraries":[
              {"id":"{{Music}}","title":"Studio","kind":"CollectionFolder","folder":true,"collection":"music"},
              {"id":"{{Movies}}","title":"Films","kind":"CollectionFolder","folder":true,"collection":"movies"}]}
            """;
        Core["children"] = request => (request.GetProperty("parent").GetString(), request.GetProperty("offset").GetInt64()) switch
        {
            (Music, _) => Children(null, Album(Dawn, "Dawn", "Ada", 1999)),
            (Dawn, 0) => Children(2, Song("s1", "Overture"), Song("s2", "Air")),
            (Dawn, 2) => Children(4, Song("s3", "March"), Song("s4", "Waltz")),
            (Dawn, _) => Children(null, Song("s5", "Finale")),
            (Movies, _) => Children(null, Folder(Mixed, "Mixed", "Playlist")),
            _ => Children(null, Song("s1", "Overture"), Entry("m1", "Night"), Folder(Season, "More", "Folder"),
                Song("b1", "Chapter one", "AudioBook")),
        };
        _browser = new JellyfinBrowser(_app.Service, () => _canPlay);
        _browser.Choosing += () => _chosen++;
        _titles = new JellyfinQueue(() => _app.Service, () => _canPlay);
    }

    public void Dispose()
    {
        _browser.Dispose();
        _app.Dispose();
    }

    private IEnumerable<JellyfinEntry> Entries => _browser.Current.Sections.SelectMany(section => section.Entries);

    private JellyfinEntry Row(string title) => Entries.First(entry => entry.Title == title);

    private async Task OpenAsync(params string[] folders)
    {
        if (_app.Service.User is null)
            await _app.SignInAsync();
        await _browser.Background;
        foreach (string folder in folders)
            await _browser.OpenAsync(Row(folder));
    }

    private async Task<JellyfinMusic> PlayAsync(string song = "March")
    {
        await OpenAsync("Studio", "Dawn");
        await _browser.LoadMoreAsync();
        return (await _browser.PlaySongAsync(Row(song)))!;
    }

    [Fact]
    public async Task A_song_plays_with_its_whole_album_around_it()
    {
        var music = await PlayAsync("March");

        Assert.Equal(["Overture", "Air", "March", "Waltz", "Finale"], music.Songs.Select(song => song.Title));
        Assert.Equal(("March", 0.0), (music.First.Title, music.First.Start));
        var asked = Core.Requests("queuemusic").Single();
        Assert.Equal((Music, Dawn), (asked.GetProperty("root").GetString(), asked.GetProperty("parent").GetString()));
        Assert.Equal(["s1", "s2", "s3", "s4", "s5"], asked.GetProperty("ids").EnumerateArray().Select(id => id.GetString()));

        var queue = music.ToPlaylist();
        Assert.Equal(SongStream("s3"), queue.Current);
        Assert.Equal((SongStream("s2"), SongStream("s4")), (queue.PeekPrev, queue.PeekNext));
        Assert.Equal("Dawn", QueueHeader.For(queue)!.Title);
        Assert.Equal(1, _chosen);
    }

    [Fact]
    public async Task A_page_that_is_on_its_way_is_waited_for_and_not_asked_for_twice()
    {
        await OpenAsync("Studio", "Dawn");
        using var release = new ManualResetEventSlim();
        Core["children"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return Children(null, Song("s3", "March"));
        };
        int before = Core.Requests("children").Count;

        var more = _browser.LoadMoreAsync();
        var play = _browser.PlaySongAsync(Row("Air"));
        release.Set();
        await more;

        Assert.Equal(3, (await play)!.Songs.Count);
        Assert.Equal(before + 1, Core.Requests("children").Count);
    }

    [Fact]
    public async Task A_music_library_is_asked_for_albums_and_their_songs_and_no_other_library_is()
    {
        await OpenAsync("Studio", "Dawn");
        _browser.GoBack();
        _browser.GoBack();
        await OpenAsync("Films", "Mixed");

        Assert.Equal([true, true, false, false],
            Core.Requests("children").Select(request => request.TryGetProperty("music", out var music) && music.GetBoolean()));
    }

    [Fact]
    public async Task From_a_mixed_folder_only_the_songs_are_queued()
    {
        await OpenAsync("Films", "Mixed");
        var music = (await _browser.PlaySongAsync(Row("Chapter one")))!;
        Assert.Equal(["Overture", "Chapter one"], music.Songs.Select(song => song.Title));
        Assert.Equal(1, music.Start);
        Assert.Equal([true, false, false, true], Entries.Select(entry => entry.IsSong));
    }

    [Fact]
    public async Task Albums_and_songs_say_whose_they_are()
    {
        await OpenAsync("Studio");
        Assert.Equal("Ada \u00B7 1999", JellyfinText.Detail(Row("Dawn")));
        await OpenAsync("Dawn");
        Assert.Equal("Ada, Bo \u00B7 3:45", JellyfinText.Detail(Row("Air")));
        Assert.Equal("", JellyfinText.Detail(new JellyfinEntry("f", "Folder", "Folder", Folder: true)));
        Assert.Equal("Cannot be played here yet", JellyfinText.Detail(new JellyfinEntry("p", "Photo", "Photo")));
    }

    // ---- when it does not work ----

    [Fact]
    public async Task A_page_that_fails_stops_the_album_says_why_and_can_be_tried_again()
    {
        await OpenAsync("Studio", "Dawn");
        Core["children"] = _ => Error("Could not reach Jellyfin.");
        Assert.Null(await _browser.PlaySongAsync(Row("Air")));
        Assert.Equal("Could not reach Jellyfin.", _browser.Notice);
        Assert.Empty(Core.Requests("queuemusic"));

        Core["children"] = _ => Children(null, Song("s3", "March"));
        Assert.Equal(3, (await _browser.PlaySongAsync(Row("Air")))!.Songs.Count);
        Assert.Null(_browser.Notice);
    }

    [Theory]
    [InlineData("""{"error":"Check the Jellyfin request and try again.","expired":false}""", JellyfinService.AlbumGone)]
    [InlineData("""{"streams":["okpjellyfin://ticket-SECRET-3-s1/Music.audio"]}""", "does not understand")] // too few
    [InlineData("""{"streams":["a","b","c","d","https://media-SECRET-4.example.org/x"]}""", "does not understand")]
    public async Task An_answer_that_is_no_album_is_explained_without_an_address(string answer, string why)
    {
        Core["queuemusic"] = _ => answer;
        Assert.Null(await PlayAsync());
        Assert.Contains(why, _browser.Notice);
        Assert.All(Secrets, secret => Assert.DoesNotContain(secret, _browser.Notice + string.Join(' ', _app.Log)));
        Assert.False(_app.Service.OpensAgain(SongStream("s1")));
    }

    [Fact]
    public async Task A_player_that_cannot_open_streams_asks_for_nothing_and_overtakes_nothing()
    {
        _canPlay = false;
        Assert.Null(await PlayAsync());
        Assert.Equal(JellyfinBrowser.PlaybackUnavailable, _browser.Notice);
        Assert.Empty(Core.Requests("queuemusic"));
        Assert.Equal(0, _chosen);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task Leaving_the_album_or_choosing_another_song_drops_the_earlier_choice(bool leave)
    {
        await OpenAsync("Studio", "Dawn");
        using var arrived = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        Core["children"] = _ =>
        {
            arrived.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return Children(null, Song("s3", "March"));
        };
        var first = _browser.PlaySongAsync(Row("Overture"));
        Assert.True(arrived.Wait(TimeSpan.FromSeconds(10)));
        Assert.Equal(1, _chosen); // at the click, not when the server has answered
        Task<JellyfinMusic?>? second = null;
        if (leave)
            _browser.GoBack();
        else
            second = _browser.PlaySongAsync(Row("Air"));
        release.Set();

        Assert.Null(await first);
        if (second is not null)
            Assert.Equal("Air", (await second)!.First.Title);
        Assert.Equal(leave ? 0 : 1, Core.Requests("queuemusic").Count);
    }

    [Fact]
    public async Task A_film_chosen_in_the_window_counts_from_the_click_too()
    {
        await OpenAsync();
        await _browser.PlayAsync(Row("Fresh").Video!);
        Assert.Equal(1, _chosen);
    }

    // ---- in the queue ----

    [Fact]
    public async Task The_queue_knows_its_songs_by_name_and_opens_them_again_without_the_server()
    {
        var music = await PlayAsync();
        _titles.Remember(music);
        var queue = music.ToPlaylist();
        int asked = Core.Actions.Count;

        Assert.Equal("Waltz", _titles.TitleOf(queue.PeekNext));
        for (int i = 0; i < 2; i++)
        {
            var (playback, problem) = await _titles.ReopenAsync(queue.PeekNext!, () => queue);
            Assert.Null(problem);
            Assert.Equal((SongStream("s4"), "Waltz", 0.0), (playback!.Stream, playback.Title, playback.Start));
            _app.Service.Watch(playback);
            _app.Service.Observe(100, 225, playing: true);
            _app.Service.ReachedEnd();
        }
        Assert.Equal(asked, Core.Actions.Count);
    }

    [Fact]
    public async Task No_place_is_kept_in_a_song()
    {
        Core["visibility"] = _ => $$"""
            {"viewing":true,"writable":true,"sync":true,"libraries":[
              {"id":"{{Music}}","title":"Studio","kind":"CollectionFolder","folder":true,"collection":"music"}]}
            """;
        var music = await PlayAsync();
        _app.Service.Watch(music.First);
        _app.Service.Observe(100, 225, playing: true);
        _app.Service.StopWatching();
        Assert.Empty(Core.Requests("observe"));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task After_the_private_session_or_the_account_changed_the_viewer_is_told_what_to_do(bool goPrivate)
    {
        var music = await PlayAsync();
        _titles.Remember(music);
        if (goPrivate)
        {
            _app.Private = true;
            await _app.Service.PrivateChangedAsync();
        }
        else
        {
            await _app.Service.SignOutAsync();
        }
        Assert.All(music.Songs, song => Assert.True(_titles.Ended(song.Stream)));
        _titles.Remember(new JellyfinPlayback(FakeJellyfin.Stream, "Night", 0));
        Assert.All([FakeJellyfin.Stream, "/music/c.flac", null], other => Assert.False(_titles.Ended(other)));
        var (playback, problem) = await _titles.ReopenAsync(music.First.Stream, music.ToPlaylist);
        Assert.Null(playback);
        Assert.Equal("Choose it in the Jellyfin window again. The Jellyfin account or the private session has changed.", problem);
    }

    [Fact]
    public async Task Going_private_while_the_server_answers_starts_nothing()
    {
        Core["queuemusic"] = request =>
        {
            _app.Private = true;
            return $$"""{"streams":["{{SongStream("s1")}}","{{SongStream("s2")}}","{{SongStream("s3")}}","{{SongStream("s4")}}","{{SongStream("s5")}}"]}""";
        };
        Assert.Null(await PlayAsync());
        Assert.Null(_browser.Notice);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task An_answer_from_before_another_policy_starts_nothing(bool goPrivate)
    {
        await OpenAsync("Studio", "Dawn");
        using var arrived = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        Core["queuemusic"] = _ =>
        {
            arrived.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return $$"""{"streams":["{{SongStream("s1")}}","{{SongStream("s2")}}"]}""";
        };
        var play = _app.Service.QueueMusicAsync(Music, Dawn, [.. Entries.Where(entry => entry.IsSong)]);
        Assert.True(arrived.Wait(TimeSpan.FromSeconds(10)));
        _app.Private = goPrivate;
        var policy = goPrivate ? _app.Service.PrivateChangedAsync() : _app.Service.RefreshAsync();
        release.Set();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => play);
        await policy;
        Assert.False(_app.Service.OpensAgain(SongStream("s1")));
    }

    /// <summary>The core knows which songs came from there.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // it is another library
    public async Task A_refused_folder_ends_its_own_songs_and_no_others(bool own)
    {
        var music = await PlayAsync();
        _titles.Remember(music);
        string[] songs = [.. music.Songs.Select(song => song.Stream)];
        var told = new List<IReadOnlyCollection<string>>();
        _app.Service.Refused += told.Add;
        Core["children"] = _ => Refusal;
        if (own)
            Core.WithdrawnSongs.UnionWith(songs[..4]); // the last one was queued from another album too
        await Assert.ThrowsAsync<JellyfinException>(() => _app.Service.ChildrenAsync(Movies, Movies, 0));

        Assert.Equal(own ? songs[..4] : [], Assert.Single(told).Order());
        Assert.Equal(own ? songs[4..] : songs, songs.Where(_app.Service.OpensAgain));
        Assert.Equal(own ? songs[..4] : [], songs.Where(_titles.Ended));
        Assert.Equal(own, (await _titles.ReopenAsync(songs[3], music.ToPlaylist)).Problem is not null);
        Assert.Single(Core.Requests("visibility"));
        Assert.NotNull(_app.Service.User);
    }

    /// <summary>What is left of the queue goes on. The rest of it leaves.</summary>
    [Theory]
    [InlineData(RepeatMode.Off, "b", "/music/c.flac")]
    [InlineData(RepeatMode.Off, "d", null)]
    [InlineData(RepeatMode.All, "d", "/music/c.flac")]
    [InlineData(RepeatMode.One, "b", "/music/c.flac")] // the song itself is gone
    public void The_queue_goes_on_after_a_refusal_with_what_is_not_from_there(RepeatMode repeat, string plays, string? next)
    {
        string[] items = [SongStream("a"), SongStream("b"), "/music/c.flac", SongStream("d")];
        var queue = new Playlist(items, SongStream(plays), sort: false) { Repeat = repeat };
        HashSet<string> gone = [SongStream("a"), SongStream("b"), SongStream("d")];
        Assert.Equal(next, queue.NextWithout(gone));
        if (next is null)
            return;
        queue.SetCurrent(next);
        foreach (string song in gone)
            queue.RemoveMedia(song);
        Assert.Equal(["/music/c.flac"], queue.Items);
        Assert.Null(queue.NextWithout(gone));
    }

    /// <summary>The files of the viewer stay in Up Next, whatever the player does.</summary>
    [Theory]
    [InlineData("b", true, true, AfterRefusal.GoesOn, "/music/c.flac")]
    [InlineData("b", true, false, AfterRefusal.Waits, "/music/c.flac")] // auto-advance is off
    [InlineData("b", false, true, AfterRefusal.Waits, "/music/c.flac")] // it had not opened, or was paused
    [InlineData("d", true, true, AfterRefusal.Waits, "/music/c.flac")] // nothing follows
    [InlineData("/music/c.flac", true, true, AfterRefusal.Stays, null)]
    public void Only_the_refused_songs_leave_the_queue(string open, bool plays, bool autoAdvance, AfterRefusal then, string? row)
    {
        string At(string name) => name.StartsWith('/') ? name : SongStream(name);
        string[] items = ["/music/0.flac", SongStream("a"), SongStream("b"), "/music/c.flac", SongStream("d")];
        var queue = new Playlist(items, At(open), sort: false);
        HashSet<string> gone = [SongStream("a"), SongStream("b"), SongStream("d")];
        Assert.Equal((then, row), RefusedSongs.TakeOut(queue, gone, At(open), plays, autoAdvance));
        Assert.Equal(["/music/0.flac", "/music/c.flac"], queue.Items);
        Assert.Equal("/music/c.flac", queue.Current);
    }

    [Fact]
    public void A_queue_that_was_refused_whole_is_closed()
    {
        string song = SongStream("a");
        Assert.Equal((AfterRefusal.Closes, null),
            RefusedSongs.TakeOut(new Playlist([song], song), new HashSet<string> { song }, song, plays: true, autoAdvance: true));
        Assert.Equal((AfterRefusal.Closes, null), RefusedSongs.TakeOut(null, new HashSet<string> { song }, song, true, true));
        Assert.Equal((AfterRefusal.Stays, null), RefusedSongs.TakeOut(null, new HashSet<string> { song }, null, false, true));
    }

    [Fact]
    public async Task Listing_the_libraries_again_waits_for_the_songs_in_the_queue()
    {
        await PlayAsync();
        bool queued = true;
        _app.Service.PlaylistInUse = () => queued;
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        Assert.True(_app.Service.OpensAgain(SongStream("s3")));
        queued = false;
        await _app.Service.RefreshAsync();
        Assert.False(_app.Service.OpensAgain(SongStream("s3")));
    }

    [Fact]
    public async Task A_song_is_audio_and_a_film_is_not()
    {
        var music = await PlayAsync();
        Assert.True(MediaFormats.IsAudio(music.First.Stream));
        Assert.False(MediaFormats.IsAudio(FakeJellyfin.Stream));
        Assert.False(MediaFormats.IsAudio("https://example.org/Music.audio"));
        Assert.Equal("Open Now Playing", HomeLead.ReturnLabel(music.First.Stream));
    }

    [Fact]
    public async Task A_saved_playlist_says_that_it_cannot_keep_a_song()
    {
        var music = await PlayAsync();
        var queue = await QueueCapture.TakeAsync(
            new PlayerQueue([new("/music/a.flac", "a"), new(music.First.Stream, "March")]), _app.Service, new FakeLibrary());
        Assert.Equal(new LeftOutItem("March", QueueCapture.JellyfinSong), queue.LeftOut.Single());
        Assert.Empty(Core.Requests("captureplaylist"));
    }
}
