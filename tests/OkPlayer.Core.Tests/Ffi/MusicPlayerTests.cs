using System.Text.Json;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>An album from a small server on this computer, decoded by the real engine without a sound
/// device.</summary>
[Collection(RealEngine.Name)]
public sealed class MusicPlayerTests : IDisposable
{
    private const string Library = "00000000000000000000000000000001";
    private const string Album = "00000000000000000000000000000002";
    private const string Edition = "abcdeabcdeabcdeabcdeabcdeabcde00";

    private static readonly string[] Songs =
        ["00000000000000000000000000000003", "00000000000000000000000000000004", "00000000000000000000000000000005"];

    // Short enough to play through. A test that needs a song to go on asks for a longer one.
    private byte[] _tone = MediaScratch.Tone(1.5);
    private readonly LoopbackServer _server;
    private readonly JellyfinClient _client = new();

    public MusicPlayerTests()
    {
        _server = new LoopbackServer(Answer);
        Ask(new { action = "login", server = _server.Address, username = "Ada", password = "p" });
        Ask(new { action = "visibility", libraries = true, show_adult = false, private_libraries = Array.Empty<string>() });
        Ask(new { action = "children", root = Library, parent = Library, music = true });
        Ask(new { action = "children", root = Library, parent = Album, music = true });
    }

    public void Dispose()
    {
        _client.Dispose();
        _server.Dispose();
    }

    private HttpAnswer Answer(HttpCall call)
    {
        if (call.Target == "/Users/AuthenticateByName")
            return HttpAnswer.Json("""{"User":{"Name":"Ada"},"AccessToken":"t"}""");
        if (call.Target.StartsWith("/Audio/"))
            return HttpAnswer.Part(call, _tone);
        if (call.Target.EndsWith("/PlaybackInfo"))
            return HttpAnswer.Json(
                $$"""{"MediaSources":[{"Id":"{{Edition}}","Container":"wav","Protocol":"File","SupportsDirectPlay":true,"MediaStreams":[{"Type":"Audio","Codec":"pcm","Index":0}]}]}""");
        object[] rows =
            call.Target.Contains($"parentId={Album}") ? [.. Songs.Select((id, i) =>
                new { Id = id, Name = $"Песня {i}", Type = "Audio", ParentId = Album, IndexNumber = i + 1 })]
            : call.Target.Contains($"parentId={Library}") ? [new { Id = Album, Name = "Dawn", Type = "MusicAlbum", ParentId = Library }]
            : [new { Id = Library, Name = "Studio", Type = "CollectionFolder", CollectionType = "music" }];
        return HttpAnswer.Json(JsonSerializer.Serialize(new { Items = rows, TotalRecordCount = rows.Length }));
    }

    private JsonElement Ask(object request)
    {
        var reply = _client.Request(JsonSerializer.Serialize(request));
        Assert.Null(reply.Error);
        return reply.Body;
    }

    private string Stream(int song) =>
        Ask(new { action = "playmusic", root = Library, parent = Album, id = Songs[song] }).GetProperty("stream").GetString()!;

    private static MusicState Until(MusicPlayer player, Func<MusicState, bool> condition, string what)
    {
        var state = player.State();
        Eventually.True(() => condition(state = player.State()), () => $"{what}; last {state}");
        return state;
    }

    [LiveMpvFact]
    public void An_album_plays_through_to_its_end()
    {
        using var player = MusicPlayer.Open(Stream(1), start: 1, count: 3, volume: 50, silent: true);
        var playing = Until(player, state => state.Position > 0, "the first song plays");
        Assert.Equal(1, playing.Index);
        Assert.Equal(2, playing.Next);
        Assert.Null(playing.Prepared);
        Assert.Null(playing.Order);
        Assert.StartsWith("pcm", playing.Codec);
        Assert.False(playing.Paused || playing.Finished || playing.Failed);

        var appended = player.Append(2, Stream(2));
        Assert.Equal(2, appended.Prepared);
        Assert.Null(appended.Next);

        var ended = Until(player, state => state.Finished, "the album ends");
        Assert.Equal(2, ended.Index);
        Assert.False(ended.Failed);
    }

    [LiveMpvFact]
    public void The_queue_and_the_transport_do_what_they_are_told()
    {
        _tone = MediaScratch.Tone(300);
        using var player = MusicPlayer.Open(Stream(0), 0, 3, silent: true);
        Until(player, state => state.Position > 0, "the song plays");

        var paused = player.SetPaused(true);
        Assert.Equal([0, 1, 2], paused.Order);
        Assert.True(Until(player, state => state.Paused, "it pauses").Paused);
        player.Seek(200);
        Until(player, state => state.Position is > 199 and < 201, "it seeks");
        player.SetVolume(20);

        Assert.Equal([0, 2, 1], player.Edit(0, 2, MusicQueueEdit.PlayNext).Order);
        Assert.Equal(2, player.State().Next);
        Assert.Equal([0, 1, 2], player.Edit(0, 2, MusicQueueEdit.MoveToEnd).Order);
        Assert.Equal([0, 2], player.Edit(0, 1, MusicQueueEdit.Remove).Order);
        Assert.Equal([0, 2], player.Edit(1, 2, MusicQueueEdit.Remove).Order); // Song 1 does not play.
        Assert.Null(player.Append(1, Stream(1)).Prepared); // Song 2 is next.

        player.TogglePause();
        Until(player, state => !state.Paused, "it plays again");
    }

    [LiveMpvFact]
    public void What_is_not_a_music_stream_is_refused()
    {
        var stream = Stream(0);
        foreach (var other in new[] { "", "https://example.com/a.flac", "okpjellyfin://a/Music.flac" })
            Assert.Throws<MusicException>(() => MusicPlayer.Open(other, 0, 1, silent: true));
        Assert.Throws<MusicException>(() => MusicPlayer.Open(stream, 1, 1, silent: true));
        Assert.Throws<ArgumentOutOfRangeException>("start", () => MusicPlayer.Open(stream, -1, 1));
        Assert.Throws<ArgumentOutOfRangeException>("count", () => MusicPlayer.Open(stream, 0, -1));
        Assert.Throws<ArgumentOutOfRangeException>("volume", () => MusicPlayer.Open(stream, 0, 1, double.NaN));
        Assert.Throws<ArgumentException>("stream", () => MusicPlayer.Open("a\0", 0, 1));

        var player = MusicPlayer.Open(stream, 0, 2, silent: true);
        Assert.Throws<MusicException>(() => player.Append(1, "https://example.com/a.flac"));
        Assert.Throws<ArgumentException>("stream", () => player.Append(1, "\ud800"));
        Assert.Throws<ArgumentException>("edit", () => player.Edit(0, 1, (MusicQueueEdit)7));
        Assert.Throws<ArgumentOutOfRangeException>("target", () => player.Edit(0, -1, MusicQueueEdit.Remove));
        Assert.Throws<ArgumentOutOfRangeException>("seconds", () => player.Seek(double.PositiveInfinity));
        Assert.Throws<ArgumentOutOfRangeException>("percent", () => player.SetVolume(double.NaN));
        player.Dispose();
        player.Dispose();
        Assert.Throws<ObjectDisposedException>(() => player.State());
    }

    [LiveMpvFact]
    public void A_song_that_cannot_be_read_fails()
    {
        // Well formed, but nobody handed it out.
        using var player = MusicPlayer.Open($"okpjellyfin://{Album}/Music.flac", 0, 1, silent: true);

        Assert.False(Until(player, state => state.Failed, "the song fails").Finished);
    }

    [LiveMpvFact]
    public unsafe void The_library_itself_refuses_null_and_bad_utf8()
    {
        using var none = new MusicHandle();
        fixed (byte* bad = new byte[] { 0xFF, 0 }, empty = "{}\0"u8, stream = Utf8Text.Encode($"okpjellyfin://{Album}/Music.flac", "s"))
        {
            using var forNull = LiveMpvMethods.okp_music_new(null, 0, 1, true, 100);
            using var forBad = LiveMpvMethods.okp_music_new(bad, 0, 1, true, 100);
            using var forNaN = LiveMpvMethods.okp_music_new(stream, 0, 1, true, double.NaN);
            Assert.True(forNull.IsInvalid && forBad.IsInvalid && forNaN.IsInvalid);
            using var player = LiveMpvMethods.okp_music_new(stream, 0, 1, true, 100);
            Assert.False(player.IsInvalid);
            foreach (var reply in new[]
            {
                LiveMpvMethods.okp_music_request(none, empty), LiveMpvMethods.okp_music_request(player, null),
                LiveMpvMethods.okp_music_request(player, bad), LiveMpvMethods.okp_music_request(player, empty),
            })
                using (reply)
                    Assert.True(reply.IsInvalid);
        }
    }
}
