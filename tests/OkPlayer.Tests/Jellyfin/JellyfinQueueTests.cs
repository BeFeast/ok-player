using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>Jellyfin titles in the player's queue: what they are called, and opening one again.</summary>
public sealed class JellyfinQueueTests : IDisposable
{
    private const string Song = "/music/song.flac";

    private readonly JellyfinFixture _app = new();
    private readonly HistoryService _history = new(null);
    private readonly JellyfinQueue _titles;
    private Playlist? _queue;
    private bool _canPlay = true;
    private int _streams;

    private FakeJellyfin Core => _app.Core;

    public JellyfinQueueTests()
    {
        _titles = new JellyfinQueue(() => _app.Service, () => _canPlay) { History = _history };
        Core["play"] = _ => Stream(resumeAt: 0);
    }

    public void Dispose() => _app.Dispose();

    /// <summary>A location like the core's: another one each time.</summary>
    private string Stream(double resumeAt) =>
        $$"""{"stream":"okpjellyfin://ticket-SECRET-3-{{++_streams}}/Jellyfin.mkv","resumeAt":{{resumeAt}}}""";

    /// <summary>The viewer played a film from the Jellyfin window and queued a song after it.</summary>
    private async Task<string> PlayedAsync(string? version = null)
    {
        await _app.SignInAsync();
        var film = (await _app.Service.PlayAsync(new JellyfinVideo("a1", "Night", "Movie"), version)).Playback!;
        _titles.Remember(film);
        _queue = new Playlist([film.Stream, Song], Song, sort: false);
        return film.Stream;
    }

    private Task<JellyfinReopened> ReopenAsync(string location) => _titles.ReopenAsync(location, () => _queue);

    /// <summary>A film under a song comes back from a new location.</summary>
    [Theory]
    [InlineData(false)] // it waited there before the session began
    [InlineData(true)]
    public async Task A_film_is_as_private_as_it_was_when_it_opens_again(bool inTheSession)
    {
        string film = await PlayedAsync();
        _history.Private = inTheSession;
        _history.Opened(film, byViewer: true);
        _history.Opened(Song, byViewer: true);
        (_history.Private, _history.Private) = (true, false);
        string again = (await ReopenAsync(film)).Playback!.Stream;
        Assert.NotEqual(film, again);
        _history.Opened(again, byViewer: true, again: true);
        Assert.Equal(inTheSession, _history.IsFromPrivate(again));
    }

    /// <summary>The server is back when the viewer goes back to the film. Its lists are gone, so the film is searched for (#1673).</summary>
    [Fact]
    public async Task A_film_comes_back_with_the_answer_of_a_server_that_was_away()
    {
        string film = await PlayedAsync();
        var works = _app.Core["visibility"];
        _app.Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        Assert.Contains("Unreachable.", (await ReopenAsync(film)).Problem);
        _app.Core["visibility"] = works;
        var plays = _app.Core["play"];
        _app.Core["search"] = _ => FakeJellyfin.Items(FakeJellyfin.Video("a1", "Night"));
        _app.Core["play"] = request => _app.Core.Requests("search").Count == 0 ? FakeJellyfin.Error(JellyfinRequests.Refused) : plays(request);

        var again = await ReopenAsync(film);

        Assert.Null(again.Problem);
        Assert.Equal([again.Playback!.Stream, Song], _queue.Items);
    }

    /// <summary>The viewer chose it on Home while it is open.</summary>
    [Fact]
    public async Task A_title_of_a_saved_playlist_gets_a_new_location_when_the_account_lists_it()
    {
        await _app.SignInAsync();
        const string Saved = "okpjellyfin://saved/Jellyfin.mkv";
        _titles.Remember(new JellyfinPlayback(Saved, "Night", 0) { FromPlaylist = true });
        _queue = new Playlist([Saved, Song], Saved, sort: false);
        Assert.Null((await ReopenAsync(Saved)).Playback);
        var again = (await _titles.ReopenAsync(Saved, () => _queue, new JellyfinVideo("a1", "Night", "Movie"))).Playback!;
        Assert.Equal([again.Stream, Song], _queue.Items);
        Assert.Equal(again.Stream, _queue.Current);
    }

    /// <summary>It waited under a song. A private session or another account ends the location it had.</summary>
    [Fact]
    public async Task A_title_of_a_saved_playlist_comes_back_from_under_a_song_when_the_viewer_clicks_its_card()
    {
        await _app.SignInAsync();
        const string Saved = "okpjellyfin://saved/Jellyfin.mkv";
        _titles.Remember(new JellyfinPlayback(Saved, "Night", 0) { FromPlaylist = true });
        _queue = new Playlist([Saved, Song], Saved, sort: false);
        Assert.Contains("Open its playlist again", (await _titles.BringBackAsync(Saved, () => _queue)).Problem);
        var film = new JellyfinVideo("a1", "Night", "Movie");
        var again = (await _titles.BringBackAsync(Saved, () => _queue, film)).Playback!;
        Assert.Equal([again.Stream, Song], _queue.Items);
    }

    /// <summary>"Return to video" waits for the server, and the viewer clicks the card of that film.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_title_that_is_chosen_while_it_opens_counts_as_chosen(bool chosen)
    {
        string film = await PlayedAsync();
        _titles.ChooseOpening(); // nothing opens yet
        var play = _app.Core["play"];
        using var clicked = new ManualResetEventSlim(); // else the server can have answered before the click
        _app.Core["play"] = request =>
        {
            clicked.Wait(TimeSpan.FromSeconds(30));
            return play(request);
        };
        var opening = ReopenAsync(film);
        if (chosen)
            _titles.ChooseOpening();
        clicked.Set();
        var answer = await opening;
        Assert.NotNull(answer.Playback);
        Assert.Equal(chosen, answer.Chosen);
        Assert.False((await ReopenAsync(answer.Playback.Stream)).Chosen); // the next time it is not
    }

    [Fact]
    public async Task Up_next_and_its_search_know_a_title_by_its_name_and_never_show_the_address()
    {
        string film = await PlayedAsync();
        var drop = new FolderDrop();
        var search = new QueueSearch((text, path) => drop.Matches(text, path, _titles.TitleOf(path))) { Rest = TimeSpan.Zero };
        var rows = new UpNextRows(search, _titles.TitleOf, _ => false);

        rows.Show(_queue);
        Assert.Equal(["Night", "song"], rows.Select(row => row.Title));
        Assert.Equal(["Night", Song], rows.Select(row => row.Hint));
        Assert.Equal("Night", rows.TitleOf(film));

        await search.Type("night");
        rows.Show(_queue);
        Assert.Equal("Night", Assert.Single(rows).Title);
        await search.Type("jellyfin"); // the file name in the address
        rows.Show(_queue);
        Assert.Empty(rows);
    }

    [Fact]
    public void Only_a_jellyfin_location_has_a_title_here()
    {
        Assert.Null(_titles.TitleOf(Song));
        Assert.Null(_titles.TitleOf("https://example.org/a.mkv"));
        Assert.Null(_titles.TitleOf(null));
        Assert.Equal("Jellyfin title", _titles.TitleOf(FakeJellyfin.Stream)); // one nobody here opened
    }

    [Theory]
    [InlineData(null)]
    [InlineData("v2")]
    public async Task A_title_opens_again_in_the_same_edition_at_its_kept_place(string? version)
    {
        string film = await PlayedAsync(version);
        Core["play"] = _ => Stream(resumeAt: 1834.5);

        var (playback, problem) = await ReopenAsync(film);

        Assert.Null(problem);
        Assert.NotEqual(film, playback!.Stream);
        Assert.Equal(("Night", 1834.5), (playback.Title, playback.Start));
        var asked = Core.Requests("play")[^1];
        Assert.Equal("a1", asked.GetProperty("id").GetString());
        Assert.Equal(version, asked.TryGetProperty("version", out var edition) ? edition.GetString() : null);
        Assert.Equal([playback.Stream, Song], _queue!.Items); // in its old place
        Assert.Equal(Song, _queue.Current);
        Assert.Equal("Night", _titles.TitleOf(playback.Stream));

        var again = await ReopenAsync(playback.Stream);
        Assert.NotEqual(playback.Stream, again.Playback!.Stream);
        Assert.Equal(version, again.Playback.Version);
    }

    [Fact]
    public async Task A_private_session_starts_it_over()
    {
        string film = await PlayedAsync();
        _app.Private = true;
        await _app.Service.PrivateChangedAsync();
        Core["play"] = _ => $$"""{"stream":"{{FakeJellyfin.Stream}}","canResume":false}""";

        Assert.Equal(0, (await ReopenAsync(film)).Playback!.Start);
        Assert.Empty(Core.Requests("observe"));
    }

    [Fact]
    public async Task Why_it_does_not_open_is_said_and_the_queue_stays()
    {
        string film = await PlayedAsync();
        async Task Fails(string why)
        {
            var (playback, problem) = await ReopenAsync(film);
            Assert.Null(playback);
            Assert.Contains(why, problem);
            Assert.Equal([film, Song], _queue!.Items);
            Assert.Equal("Night", _titles.TitleOf(film));
            Assert.Null(_titles.Opening);
            Assert.All(FakeJellyfin.Secrets, secret => Assert.DoesNotContain(secret, problem + string.Join(' ', _app.Log)));
        }

        Core["play"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        await Fails("Could not reach Jellyfin.");
        Core["play"] = _ => """{"versions":[{"id":"v1","label":"MKV"},{"id":"v2","label":"MP4"}]}""";
        await Fails("several editions");
        _canPlay = false;
        int asked = Core.Requests("play").Count;
        await Fails("cannot play");
        Assert.Equal(asked, Core.Requests("play").Count); // no location nobody can open
        _canPlay = true;
        Core["play"] = _ => FakeJellyfin.Error("Sign in to Jellyfin again.", expired: true);
        await Fails("expired");
        await Fails("Sign in to Jellyfin first."); // now it is signed out

        await _app.SignInAsync(); // and it works again
        Core["play"] = _ => Stream(resumeAt: 60);
        Assert.Equal(60, (await ReopenAsync(film)).Playback!.Start);
    }

    [Fact]
    public async Task A_location_from_elsewhere_cannot_be_opened_and_is_not_asked_for()
    {
        await _app.SignInAsync();
        _queue = new Playlist([FakeJellyfin.Stream], FakeJellyfin.Stream, sort: false);
        Assert.Contains("Jellyfin window", (await ReopenAsync(FakeJellyfin.Stream)).Problem);
        Assert.Empty(Core.Requests("play"));
    }

    [Fact]
    public async Task What_was_opened_later_wins_and_a_second_press_asks_once()
    {
        string film = await PlayedAsync();
        using var release = new ManualResetEventSlim();
        Core["play"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return Stream(resumeAt: 0);
        };
        int asked = Core.Requests("play").Count;

        var first = ReopenAsync(film);
        Assert.Equal(film, _titles.Opening);
        Assert.Equal(new JellyfinReopened(null, null), await ReopenAsync(film));
        _titles.Cancel(); // the viewer opened a file
        release.Set();

        Assert.Equal(new JellyfinReopened(null, null), await first);
        Assert.Equal(asked + 1, Core.Requests("play").Count);
        Assert.Equal([film, Song], _queue!.Items);
        Assert.NotNull((await ReopenAsync(film)).Playback);
    }

    [Fact]
    public async Task A_parked_film_comes_back_under_a_new_location_and_stays_parked_until_there_is_one()
    {
        string film = await PlayedAsync();
        _queue!.SetCurrent(film);
        var lanes = new MediaLanes();
        var left = new ParkedLane(MediaLane.Video, film, _queue) { Position = 1834.5 };
        Assert.True(lanes.Open(MediaLane.Music, inQueue: false, left));
        Task<JellyfinReopened> AskAsync() => _titles.ReopenAsync(lanes.Parked!.Source, () => lanes.Parked?.Queue);

        Core["play"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        Assert.Contains("Could not reach", (await AskAsync()).Problem);
        Assert.Same(left, lanes.Parked);
        Assert.Equal((MediaLane.Music, film), (lanes.Active, lanes.Parked!.Source));

        Core["play"] = _ => Stream(resumeAt: 0);
        string fresh = (await AskAsync()).Playback!.Stream;
        Assert.NotEqual(film, fresh);
        Assert.Equal(fresh, lanes.Parked.Source); // what is asked for the next time, if this one is not opened
        Assert.Equal([fresh, Song], lanes.Parked.Queue!.Items);
        Assert.Equal(1834.5, lanes.Return(null)!.Position);
        Assert.NotNull((await _titles.ReopenAsync(fresh, () => _queue)).Playback);
    }

    [Fact]
    public async Task The_next_song_does_not_cancel_a_parked_film_on_its_way_back()
    {
        string film = await PlayedAsync();
        using var release = new ManualResetEventSlim();
        Core["play"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return Stream(resumeAt: 0);
        };

        var back = ReopenAsync(film);
        _titles.MovesOn(parked: film);
        Assert.Equal(film, _titles.Opening);
        release.Set();
        Assert.NotNull((await back).Playback);

        release.Reset();
        back = ReopenAsync(_queue!.Items[0]);
        _titles.MovesOn(parked: film); // another title is on its way
        release.Set();
        Assert.Equal(new JellyfinReopened(null, null), await back);
    }

    [Fact]
    public async Task The_next_song_from_jellyfin_does_not_cancel_a_parked_film_either()
    {
        string film = await PlayedAsync();
        var song = new JellyfinPlayback(FakeJellyfin.SongStream("s1"), "Air", 0);
        _titles.Remember(song);
        using var release = new ManualResetEventSlim();
        Core["play"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return Stream(resumeAt: 0);
        };
        var back = ReopenAsync(film);
        await ReopenAsync(song.Stream); // what the player does for the next entry, and then opens it
        Assert.Equal(film, _titles.Opening);
        _titles.MovesOn(parked: film);
        release.Set();
        Assert.NotNull((await back).Playback);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task A_film_the_viewer_chose_opens_although_the_queue_moved_on(bool editions)
    {
        await _app.SignInAsync();
        using var release = new ManualResetEventSlim();
        Core["play"] = request =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return editions && !request.TryGetProperty("version", out _)
                ? """{"versions":[{"id":"v1","label":"MKV"},{"id":"v2","label":"MP4"}]}""" : Stream(resumeAt: 0);
        };
        Task<JellyfinReopened> ChooseAsync() => _titles.OpenAsync(new JellyfinVideo("a1", "Night", "Movie"), versions =>
        {
            _titles.MovesOn(parked: null); // while the viewer reads the list
            return Task.FromResult<JellyfinVersion?>(versions[1]);
        });

        var film = ChooseAsync();
        _titles.MovesOn(parked: null);
        release.Set();
        Assert.Equal(editions ? "v2" : null, (await film).Playback!.Version);

        release.Reset();
        film = ChooseAsync();
        _titles.Cancel(); // a later choice still wins
        release.Set();
        Assert.Equal(new JellyfinReopened(null, null), await film);
    }

    [Fact]
    public async Task A_title_removed_from_the_queue_meanwhile_does_not_play()
    {
        string film = await PlayedAsync();
        Core["play"] = _ =>
        {
            _queue!.Remove(0);
            return Stream(resumeAt: 0);
        };
        Assert.Equal(new JellyfinReopened(null, null), await ReopenAsync(film));
        Assert.Equal([Song], _queue!.Items);
    }

    // ---- the core plays only what it has listed ----

    [Fact]
    public async Task A_title_the_core_has_not_listed_lately_is_looked_up_first()
    {
        string film = await PlayedAsync();
        bool listed = false;
        Core["search"] = _ =>
        {
            listed = true;
            return FakeJellyfin.Items(FakeJellyfin.Video("b7", "Night"), FakeJellyfin.Video("a1", "Night", position: 300));
        };
        Core["play"] = _ => listed ? Stream(resumeAt: 300) : FakeJellyfin.Error(JellyfinRequests.Refused);

        Assert.Equal(300, (await ReopenAsync(film)).Playback!.Start);
        Assert.Equal("Night", Core.Requests("search").Single().GetProperty("query").GetString());
        Assert.Equal("a1", Core.Requests("play")[^1].GetProperty("id").GetString());
    }

    [Fact]
    public async Task A_title_that_left_the_library_is_not_mistaken_for_another()
    {
        string film = await PlayedAsync();
        Core["search"] = _ => FakeJellyfin.Items(FakeJellyfin.Video("b7", "Night"));
        Core["play"] = _ => FakeJellyfin.Error(JellyfinRequests.Refused);

        Assert.Contains("not in your Jellyfin libraries", (await ReopenAsync(film)).Problem);
        Assert.Equal([film, Song], _queue!.Items);
    }
}
