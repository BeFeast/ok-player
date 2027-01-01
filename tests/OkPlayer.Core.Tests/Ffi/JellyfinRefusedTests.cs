using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Mpv;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>A library that the server lists and does not open, through the real library: what came from the others goes on,
/// and what came from this one ends.</summary>
public sealed class JellyfinRefusedTests : IDisposable
{
    private const string User = "51d0a6ed629f4ef78fbe19b4c451952b";
    private static readonly string Records = Item(1), Films = Item(2), Attic = Item(3), Album = Item(4), Song = Item(5),
        Second = Item(6), Night = Item(7);

    private static readonly byte[] Tone = JellyfinStreamProtocolTests.Tone(); // a minute

    static JellyfinRefusedTests() => MpvContext.SetLibraryPath(LibmpvFactAttribute.Path);

    private readonly string _directory = Directory.CreateTempSubdirectory("okp-refused").FullName;
    private readonly HashSet<string> _refused = [];
    private readonly LoopbackServer _server;
    private readonly JellyfinService _player;
    private bool _private;

    public JellyfinRefusedTests()
    {
        _server = new LoopbackServer(Answer);
        _player = new JellyfinService(() => new CoreJellyfinTransport(), new NoStore(), () => _private, _ => { },
            new JellyfinHistoryPlace(_directory, () => 0)) { KeepQueuePlaying = () => true };
    }

    public void Dispose()
    {
        _player.Shutdown(TimeSpan.FromSeconds(20));
        _server.Dispose();
        TestFolder.Delete(_directory);
    }

    private static string Item(int number) => number.ToString("x32");

    private HttpAnswer Answer(HttpCall call)
    {
        string target = call.Target;
        if (_refused.Any(id => target.Contains("parentId=" + id, StringComparison.Ordinal)))
            return HttpAnswer.Json("\"Ada is not permitted to access Library Attic.\"", 401); // as a real server says it
        string Row(string id, string name, string type, string more = "") =>
            $$"""{"Id":"{{id}}","Name":"{{name}}","Type":"{{type}}"{{more}}}""";
        HttpAnswer Page(params string[] rows) =>
            HttpAnswer.Json($$"""{"Items":[{{string.Join(',', rows)}}],"TotalRecordCount":{{rows.Length}},"StartIndex":0}""");
        string film = Row(Night, "Night", "Movie", $",\"ParentId\":\"{Films}\",\"RunTimeTicks\":72000000000");
        const string wav = """
            "MediaSources":[{"Id":"edition1","Protocol":"File","SupportsDirectPlay":true,"Container":"wav",
            "MediaStreams":[{"Type":"Audio","Codec":"pcm_s16le","Index":0}]}]
            """;
        string mkv = $$"""
            "MediaSources":[{"Id":"edition1","Protocol":"File","SupportsDirectPlay":true,"Container":"mkv",
            "RunTimeTicks":72000000000,"Size":{{Tone.Length}}}]
            """;
        if (target.Contains("?ids=", StringComparison.Ordinal)) // the titles of a saved playlist
            return Page([.. new[] { Row(Song, "Overture", "Audio", "," + wav), Row(Second, "Air", "Audio", "," + wav), Row(Night, "Night", "Movie", "," + mkv) }
                .Where(row => target.Contains(row[7..39], StringComparison.Ordinal))]);
        return target switch
        {
            "/Users/AuthenticateByName" => HttpAnswer.Json(
                $$"""{"User":{"Name":"Ada","Id":"{{User}}"},"AccessToken":"private-token","ServerId":"{{User}}"}"""),
            "/Users/Me" => HttpAnswer.Json($$"""{"Id":"{{User}}","Name":"Ada"}"""), // the account itself is let in
            "/Sessions/Logout" => HttpAnswer.Json("", 204),
            _ when target.Contains("Views") => Page(
                Row(Records, "Records", "CollectionFolder", ",\"CollectionType\":\"music\""),
                Row(Films, "Films", "CollectionFolder", ",\"CollectionType\":\"movies\""),
                Row(Attic, "Attic", "CollectionFolder", ",\"CollectionType\":\"movies\"")),
            _ when target.EndsWith("/Ancestors", StringComparison.Ordinal) => HttpAnswer.Json(
                target.Contains(Night, StringComparison.Ordinal)
                    ? $"[{Row(Films, "Films", "CollectionFolder", ",\"CollectionType\":\"movies\"")}]"
                    : $"[{Row(Album, "Dawn", "MusicAlbum", $",\"ParentId\":\"{Records}\"")},{Row(Records, "Records", "CollectionFolder", ",\"CollectionType\":\"music\"")}]"),
            _ when target.Contains("PlaybackInfo") => HttpAnswer.Json("{" + (target.Contains(Night) ? mkv : wav) + "}"),
            _ when target.StartsWith("/Audio/", StringComparison.Ordinal) => HttpAnswer.Part(call, Tone),
            _ when target.EndsWith("/UserData", StringComparison.Ordinal) => HttpAnswer.Json(
                $$"""{"ItemId":"{{Night}}","PlaybackPositionTicks":0,"PlayCount":0,"Played":false,"LastPlayedDate":null}"""),
            _ when target.StartsWith("/Videos/", StringComparison.Ordinal) => HttpAnswer.Part(call, Tone),
            _ when target.Contains("parentId=" + Records) => Page(Row(Album, "Dawn", "MusicAlbum", $",\"ParentId\":\"{Records}\"")),
            _ when target.Contains("parentId=" + Album) => Page(
                Row(Song, "Overture", "Audio", $",\"ParentId\":\"{Album}\""), Row(Second, "Air", "Audio", $",\"ParentId\":\"{Album}\"")),
            _ => Page(film),
        };
    }

    private async Task<string[]> PlayAlbumAsync()
    {
        await _player.SignInAsync(_server.Address, "Ada", "p", remember: false);
        await _player.ChildrenAsync(Records, Records, 0, music: true);
        var (songs, _) = await _player.ChildrenAsync(Records, Album, 0, music: true);
        return [.. (await _player.QueueMusicAsync(Records, Album, songs)).Select(song => song.Stream)];
    }

    [LibmpvFact]
    public Task Private_film_seek_and_close_send_no_places() => CheckPrivatePlaybackAsync(music: false);

    [LibmpvFact]
    public Task Private_song_seek_and_close_send_no_places() => CheckPrivatePlaybackAsync(music: true);

    private async Task CheckPrivatePlaybackAsync(bool music)
    {
        string[] songs = await PlayAlbumAsync();
        await _player.SetSyncAsync(true, _player.ConsentScope);
        Assert.True(_player.SyncEnabled);
        var playback = music
            ? new JellyfinPlayback(songs[0], "Overture", 0)
            : (await _player.PlayAsync((await _player.ChildrenAsync(Films, Films, 0)).Entries.Single().Video!)).Playback!;
        _player.Watch(playback);
        using var engine = new JellyfinStreamProtocolTests.Engine();
        Assert.True(engine.AddProtocol(out var problem), problem);
        engine.Open(playback.Stream);
        void ObserveAfter(double seconds)
        {
            engine.Until(() => engine.Mpv.GetPropertyDouble("time-pos") > seconds, "playback advances");
            _player.Observe(engine.Mpv.GetPropertyDouble("time-pos")!.Value, 60, playing: true);
        }
        ObserveAfter(0.2);
        Assert.True(_player.Saved(TimeSpan.FromSeconds(20)));
        int before = _server.Calls.Count;
        _private = true;
        await _player.PrivateChangedAsync();
        Assert.True(_player.DeferringPolicy);
        ObserveAfter(0.6);
        engine.Mpv.CommandAsync("seek", "45", "absolute+exact");
        ObserveAfter(45.2);
        _player.SetPlaying(false);
        _player.Shutdown(TimeSpan.FromSeconds(20));
        Assert.Empty(engine.Errors);
        Assert.DoesNotContain(_server.Calls.Skip(before), call =>
            call.Target.Contains("/Sessions/Playing") || call.Target.Contains("/UserData")
            || System.Text.Encoding.UTF8.GetString(call.Body).Contains("PositionTicks"));
    }

    private async Task RefuseAsync(string library, string? folder = null, bool music = false)
    {
        _refused.Add(folder ?? library);
        var refusal = await Assert.ThrowsAsync<JellyfinException>(() => _player.ChildrenAsync(library, folder ?? library, 0, music));
        Assert.Equal(JellyfinFailureKind.AccessDenied, refusal.Kind);
    }

    [Theory]
    [InlineData("another")]
    [InlineData("its own")]
    [InlineData("the album")]
    public async Task The_songs_of_an_album_end_only_with_their_own_library(string refused)
    {
        string[] songs = await PlayAlbumAsync();
        IReadOnlyCollection<string>? ended = null;
        _player.Refused += gone => ended = gone;
        await (refused switch
        {
            "another" => RefuseAsync(Attic),
            "its own" => RefuseAsync(Records, music: true),
            _ => RefuseAsync(Records, Album, music: true),
        });
        bool stays = refused == "another";
        Assert.Equal(stays ? [] : songs.Order(), ended!.Order());
        Assert.All(songs, song => Assert.Equal(stays, _player.OpensAgain(song)));
        Assert.Equal(3, _player.Libraries.Count);
        Assert.Single(_server.Calls, call => call.Target.Contains("Views")); // no new policy, which would end what plays
        Assert.Equal("Night", (await _player.ChildrenAsync(Films, Films, 0)).Entries.Single().Title); // the others open
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)] // it is the library of the film
    public async Task A_film_and_a_saved_playlist_go_on(bool own)
    {
        string[] songs = await PlayAlbumAsync();
        var film = (await _player.ChildrenAsync(Films, Films, 0)).Entries.Single().Video!;
        var playback = (await _player.PlayAsync(film)).Playback!;
        var saved = await _player.CapturePlaylistAsync([playback.Stream]);
        var playlist = await _player.PreparePlaylistAsync([Assert.IsType<PlaylistEntry>(Assert.Single(saved)).Source]);
        await _player.ActivatePlaylistAsync(playlist);
        _player.Watch(playback);
        _player.Observe(1800, 7200, playing: true);

        await RefuseAsync(own ? Films : Attic);
        Assert.True(_player.OpensAgain(playlist.Streams.Single()));
        Assert.All(songs, song => Assert.True(_player.OpensAgain(song)));
        _player.Observe(1834.5, 7200, playing: true);
        _player.StopWatching();
        await _player.RecentAsync(); // the place was sent before
        Assert.Equal(1834.5, (await _player.HomeAsync())!.Continuing.Single().Position);
        Assert.Null(_player.Notice);
    }

    /// <summary>The engine has read the beginning. What comes after it, and the next song, are read after the
    /// refusal.</summary>
    [LibmpvFact]
    public async Task A_song_plays_to_its_end_after_another_library_is_refused_and_the_next_one_begins()
    {
        using var engine = await PlayOverARefusalAsync(await PlayAlbumAsync());
        await RefuseAsync(Records, Album, music: true);
        engine.Mpv.CommandAsync("seek", "50", "absolute+exact");
        engine.Until(() => engine.Mpv.GetPropertyBool("eof-reached") == true, "its own library ends it");
    }

    [LibmpvFact]
    public async Task So_does_a_song_of_a_saved_playlist()
    {
        await PlayAlbumAsync();
        var playlist = await _player.PreparePlaylistAsync([.. new[] { Song, Second }.Select(song =>
            new PlaylistSource.Jellyfin(_player.PlaylistProfile!, Guid.Parse(song), "edition1"))]);
        await _player.ActivatePlaylistAsync(playlist);
        using var engine = await PlayOverARefusalAsync([.. playlist.Streams]);
    }

    private async Task<JellyfinStreamProtocolTests.Engine> PlayOverARefusalAsync(string[] songs)
    {
        var engine = new JellyfinStreamProtocolTests.Engine();
        Assert.True(engine.AddProtocol(out var problem), problem);
        engine.Open(songs[0]);
        engine.Until(() => engine.Mpv.GetPropertyDouble("time-pos") > 0.3, "the song plays");

        await RefuseAsync(Attic);
        engine.Mpv.CommandAsync("seek", "58", "absolute+exact");
        engine.Until(() => engine.Mpv.GetPropertyDouble("time-pos") > 59.5, "the song plays to its end");
        engine.Open(songs[1]);
        engine.Until(() => engine.Loaded == 2, "the next song loads");
        engine.Until(() => engine.Mpv.GetPropertyDouble("time-pos") is > 0.3 and < 50, "it plays");
        Assert.Empty(engine.Errors);
        return engine;
    }

    private sealed class NoStore : IJellyfinSessionStore
    {
        public JellyfinSavedSession? Load() => null;
        public bool Save(JellyfinSavedSession session) => false;
        public bool Forget() => true;
    }
}
