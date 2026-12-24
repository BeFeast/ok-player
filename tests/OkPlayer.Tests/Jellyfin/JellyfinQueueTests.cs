using OkPlayer.Core;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>Jellyfin titles in the player's queue: what they are called, and opening one again.</summary>
public sealed class JellyfinQueueTests : IDisposable
{
    private const string Song = "/music/song.flac";

    private readonly JellyfinFixture _app = new();
    private readonly JellyfinQueue _titles;
    private Playlist? _queue;
    private bool _canPlay = true;
    private int _streams;

    private FakeJellyfin Core => _app.Core;

    public JellyfinQueueTests()
    {
        _titles = new JellyfinQueue(() => _app.Service, () => _canPlay);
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
