using System.Text.Json;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Jellyfin through the real library, against a small server on this computer.</summary>
public sealed class JellyfinTests : IDisposable
{
    private const string Film = "51d0a6ed629f4ef78fbe19b4c451952b";
    private const string Library = "00000000000000000000000000000001";
    private const string Edition = "abcdeabcdeabcdeabcdeabcdeabcde00";
    private const string Actor = "0123456789abcdef0123456789abcdef";

    /// <summary>128 by 64 pixels: red, green, blue and yellow cells of 64 by 32.</summary>
    private static readonly byte[] Sheet = Convert.FromBase64String(
        "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAMCAgMCAgMDAwMEAwMEBQgFBQQEBQoHBwYIDAoMDAsKCwsNDhIQDQ4RDgsLEBYQERMUFRUVDA8XGBYUGBIUFRT/2wBDAQMEBAUEBQkFBQkUDQsNFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBT/wAARCABAAIADAREAAhEBAxEB/8QAFwABAQEBAAAAAAAAAAAAAAAAAAgKCf/EABQQAQAAAAAAAAAAAAAAAAAAAAD/xAAYAQEBAQEBAAAAAAAAAAAAAAAABwoICf/EABQRAQAAAAAAAAAAAAAAAAAAAAD/2gAMAwEAAhEDEQA/AJ0Qx6pgAAAAAALGRJmPAAAAAAARytrTgAAAAAAAsZEmY8AAAAAABHK2tOAAAAAAACxkSZjwAAAAAAEcra04AAAAAAALGRJmPAAAAAAAcvGjN3KAAAAAAA0Gsq64AAAAAAAM+TVQh4AAAAAADQayrrgAAAAAAAz5NVCHgAAAAAANBrKuuAAAAAAADPk1UIeAAAAAAA0Gsq64AAAAAAAP/9k=");

    private readonly LoopbackServer _server;
    private readonly JellyfinClient _client = new();

    public JellyfinTests() => _server = new LoopbackServer(Answer);

    public void Dispose()
    {
        _client.Dispose();
        _server.Dispose();
    }

    private static HttpAnswer Answer(HttpCall call) => call.Target switch
    {
        "/Users/AuthenticateByName" => HttpAnswer.Json("""{"User":{"Name":"Ада"},"AccessToken":"private-token"}"""),
        "/Sessions/Logout" => HttpAnswer.Json("", 204),
        $"/Items/{Film}/PlaybackInfo" => HttpAnswer.Json(
            $$"""{"MediaSources":[{"Id":"{{Edition}}","Protocol":"File","SupportsDirectPlay":true,"Container":"mkv"}]}"""),
        var target when target.StartsWith($"/Items/{Actor}/Images/") || target.Contains("/Trickplay/") => new(200, Sheet),
        var target when target.Contains("personIds=") => HttpAnswer.Json(
            $$"""{"Items":[{"Id":"{{Edition}}","Name":"Другой","Type":"Movie","ProductionYear":2001}]}"""),
        var target when target.Contains("fields=Trickplay") => HttpAnswer.Json(
            $$$"""
            {"Items":[{"Id":"{{{Film}}}","Trickplay":{"{{{Edition}}}":{"64":{"Width":64,"Height":32,
            "TileWidth":2,"TileHeight":2,"ThumbnailCount":4,"Interval":2500} } } }]}
            """),
        var target when target.Contains("Views") => HttpAnswer.Json(
            $$"""{"Items":[{"Id":"{{Library}}","Name":"Films","Type":"CollectionFolder","CollectionType":"movies"}]}"""),
        var target when target.EndsWith("/Ancestors") => HttpAnswer.Json(
            $$"""[{"Id":"{{Library}}","Name":"Films","Type":"CollectionFolder","CollectionType":"movies"}]"""),
        var target when target.StartsWith("/Items?") => HttpAnswer.Json(
            $$"""
            {"Items":[{"Id":"{{Film}}","Name":"Ночь в море","Type":"Movie","RunTimeTicks":100000000,
            "People":[{"Id":"{{Actor}}","Type":"Actor","Name":"Bea","Role":"Captain"},{"Type":"Actor","Name":"Cy"}],
            "Chapters":[{"Name":"Начало","StartPositionTicks":0},{"Name":"End","StartPositionTicks":25000000}]}]}
            """),
        _ => HttpAnswer.Json("", 404),
    };

    private JellyfinReply Request(object request) => _client.Request(JsonSerializer.Serialize(request));

    private void SignIn()
    {
        var reply = Request(new { action = "login", server = _server.Address, username = "Ada", password = "p" });
        Assert.Null(reply.Error);
        Assert.Equal("Ада", reply.Body.GetProperty("user").GetString());
    }

    /// <summary>Open the film's page. Its key works as a location.</summary>
    private string OpenPage()
    {
        SignIn();
        Assert.Equal(Film, Request(new { action = "recent" }).Body.GetProperty("items")[0].GetProperty("id").GetString());
        return Request(new { action = "details", id = Film }).Body.GetProperty("details").GetProperty("key").GetString()!;
    }

    [Fact]
    public void Sign_in_browse_and_sign_out()
    {
        SignIn();

        var recent = Request(new { action = "recent" });
        Assert.Null(recent.Error);
        Assert.Equal("Ночь в море", recent.Body.GetProperty("items")[0].GetProperty("title").GetString());
        Assert.Contains("Token=\"private-token\"", _server.Calls.Last().Authorization);

        Assert.Null(Request(new { action = "logout" }).Error);
        Assert.Equal("/Sessions/Logout", _server.Calls.Last().Target);
        Assert.True(Request(new { action = "recent" }).Expired);
    }

    [Fact]
    public void A_failed_request_says_so()
    {
        var signedOut = Request(new { action = "recent" });
        Assert.True(signedOut.Expired);
        Assert.Equal("Sign in to Jellyfin again.", signedOut.Error);
        Assert.DoesNotContain("Sign in", signedOut.ToString());

        foreach (var request in new[] { "", "{", "[]", """{"action":"unknown"}""", """{"action":"recent","extra":1}""" })
        {
            var refused = _client.Request(request);
            Assert.Equal("Check the Jellyfin request and try again.", refused.Error);
            Assert.False(refused.Expired);
            Assert.False(refused.ServerChanged);
        }
        Assert.Throws<ArgumentNullException>("request", () => _client.Request(null!));
        Assert.Throws<ArgumentException>("request", () => _client.Request("{\0}"));
        Assert.Throws<ArgumentException>("request", () => _client.Request("\ud800"));
    }

    [Fact]
    public void Clients_are_independent()
    {
        SignIn();
        using var other = new JellyfinClient();

        Assert.True(other.Request("""{"action":"recent"}""").Expired);
        Assert.Null(Request(new { action = "recent" }).Error);
    }

    [Fact]
    public async Task Reports_can_be_cancelled_and_the_client_disposed_during_a_request()
    {
        using var arrived = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        using var slow = new LoopbackServer(call =>
        {
            arrived.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return Answer(call);
        });
        var client = new JellyfinClient();
        var login = JsonSerializer.Serialize(
            new { action = "login", server = slow.Address, username = "Ada", password = "p" });
        // Each on a thread of its own: other tests can hold every shared one for longer than these limits, which are about
        // the client.
        static Task<T> Aside<T>(Func<T> work) =>
            Task.Factory.StartNew(work, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
        var request = Aside(() => client.Request(login));
        try
        {
            Assert.True(arrived.Wait(TimeSpan.FromSeconds(10)));
            await Aside(() => { client.CancelReports(); return true; }).WaitAsync(TimeSpan.FromSeconds(5));
            await Aside(() => { client.Dispose(); return true; }).WaitAsync(TimeSpan.FromSeconds(5));
            Assert.False(request.IsCompleted);
        }
        finally
        {
            release.Set();
        }

        Assert.Equal("Ада", (await request).Body.GetProperty("user").GetString());
        Assert.Throws<ObjectDisposedException>(() => client.Request("{}"));
        Assert.Throws<ObjectDisposedException>(client.CancelReports);
    }

    [Fact]
    public void Details_of_an_open_film_round_trip()
    {
        var page = OpenPage();

        var details = JellyfinMedia.Details(page);
        Assert.NotNull(details);
        Assert.Equal("Ночь в море", details.Title);
        Assert.Equal([new("Bea", "Captain"), new("Cy")], details.Cast);
        Assert.Equal([new("Начало", 0), new("End", 2.5)], details.Chapters);
        Assert.Empty(details.OtherMovies);
        Assert.False(details.VerifiedScenes);
        Assert.False(details.Local);

        Assert.Equal([new("Другой", 2001)], JellyfinMedia.Details(page, actor: 0)!.OtherMovies);
        Assert.Null(JellyfinMedia.Details(page, actor: 2));
    }

    [Fact]
    public void Portraits_and_chapter_frames_are_images()
    {
        var page = OpenPage();

        Assert.Equal(Sheet, JellyfinMedia.Portrait(page, 0));
        Assert.Null(JellyfinMedia.Portrait(page, 1));

        AssertCentre(JellyfinMedia.ChapterFrame(page, 0, 2.5), blue: 0, green: 0, red: 255);
        AssertCentre(JellyfinMedia.ChapterFrame(page, 2.5), blue: 0, green: 255, red: 0);
        AssertCentre(JellyfinMedia.ChapterFrame(page, 5, 7), blue: 255, green: 0, red: 0);
        Assert.Null(JellyfinMedia.ChapterFrame(page, 0.1, 0.2));

        static void AssertCentre(byte[]? frame, int blue, int green, int red)
        {
            Assert.NotNull(frame);
            Assert.Equal(JellyfinMedia.FrameWidth * JellyfinMedia.FrameHeight * 4, frame.Length);
            var centre = (JellyfinMedia.FrameHeight / 2 * JellyfinMedia.FrameWidth + JellyfinMedia.FrameWidth / 2) * 4;
            Assert.InRange(frame[centre], blue - 8, blue + 8);
            Assert.InRange(frame[centre + 1], green - 8, green + 8);
            Assert.InRange(frame[centre + 2], red - 8, red + 8);
        }
    }

    [Fact]
    public void A_location_that_is_not_open_has_nothing()
    {
        var page = OpenPage();
        Request(new { action = "logout" });

        foreach (var location in new[] { page, "movie.mkv", "okpjellyfin://missing", "" })
        {
            Assert.Null(JellyfinMedia.SubtitleTracks(location));
            Assert.Null(JellyfinMedia.Subtitle(location, 0));
            Assert.Null(JellyfinMedia.Details(location));
            Assert.Null(JellyfinMedia.Portrait(location, 0));
            Assert.Null(JellyfinMedia.ChapterFrame(location, 0));
            Assert.Null(JellyfinMedia.PeopleAt(location, 0));
        }
    }

    [Fact]
    public void Values_the_abi_would_misread_are_refused()
    {
        Assert.Throws<ArgumentOutOfRangeException>("index", () => JellyfinMedia.Subtitle("a", -1));
        Assert.Throws<ArgumentOutOfRangeException>("actor", () => JellyfinMedia.Details("a", -1));
        Assert.Throws<ArgumentOutOfRangeException>("actor", () => JellyfinMedia.Portrait("a", -1));
        Assert.Throws<ArgumentOutOfRangeException>("start", () => JellyfinMedia.ChapterFrame("a", -1));
        Assert.Throws<ArgumentOutOfRangeException>("start", () => JellyfinMedia.ChapterFrame("a", double.NaN));
        Assert.Throws<ArgumentOutOfRangeException>("end", () => JellyfinMedia.ChapterFrame("a", 0, 0));
        Assert.Throws<ArgumentOutOfRangeException>("end", () => JellyfinMedia.ChapterFrame("a", 1, double.NaN));
        Assert.Throws<ArgumentException>("location", () => JellyfinMedia.Details("a\0b"));
        Assert.Throws<ArgumentNullException>("location", () => JellyfinMedia.SubtitleTracks(null!));
    }

    /// <summary>These replies need a playing stream or the <c>faces</c> feature, so their shape is checked
    /// on the JSON the core documents.</summary>
    [Fact]
    public void Replies_only_a_playing_stream_gives_are_understood()
    {
        var tracks = CoreJson.Decode("""{"tracks":[{"index":3,"language":"rus"}]}""", JellyfinJson.Default.JellyfinSubtitleTracks);
        Assert.Equal([new(3, "rus")], tracks.Tracks);
        Assert.Equal("1\n", CoreJson.Decode("""{"srt":"1\n"}""", JellyfinJson.Default.JellyfinSubtitleText).Srt);
        var people = CoreJson.Decode("""{"visible":[0,2],"state":"offline"}""", JellyfinJson.Default.JellyfinPeople);
        Assert.Equal([0, 2], people.Visible);
        Assert.Equal(JellyfinPeopleState.Offline, people.State);

        foreach (var reply in new[] { "{", "null", "{}", """{"visible":null,"state":"ready"}""", """{"visible":[],"state":"new"}""" })
            Assert.Equal(OkpCoreFailure.InvalidResponse,
                Assert.Throws<OkpCoreException>(() => CoreJson.Decode(reply, JellyfinJson.Default.JellyfinPeople)).Failure);
    }

    [Fact]
    public unsafe void The_library_itself_refuses_null_bad_utf8_and_a_short_buffer()
    {
        using var none = new JellyfinHandle();
        using var client = NativeMethods.okp_jellyfin_new();
        NativeMethods.okp_jellyfin_cancel_reports(none);
        var pixels = new byte[JellyfinMedia.FrameWidth * JellyfinMedia.FrameHeight * 4];
        fixed (byte* bad = new byte[] { 0xFF, 0 }, page = Utf8Text.Encode(OpenPage(), "page"), buffer = pixels)
        {
            OwnedUtf8Handle[] replies =
            [
                NativeMethods.okp_jellyfin_request(none, page), NativeMethods.okp_jellyfin_request(client, null),
                NativeMethods.okp_jellyfin_subtitles(null, -1), NativeMethods.okp_jellyfin_subtitles(bad, -1),
                NativeMethods.okp_jellyfin_focus(null, -1), NativeMethods.okp_jellyfin_focus(bad, -1),
                NativeMethods.okp_jellyfin_focus(page, -2),
                NativeMethods.okp_jellyfin_focus_portrait(null, 0), NativeMethods.okp_jellyfin_focus_portrait(page, -1),
                NativeMethods.okp_jellyfin_people(null, 0), NativeMethods.okp_jellyfin_people(bad, 0),
                NativeMethods.okp_local_scene_movie(null), NativeMethods.okp_local_scene_movie(bad),
            ];
            foreach (var reply in replies)
                using (reply)
                    Assert.True(reply.IsInvalid);
            Assert.False(NativeMethods.okp_jellyfin_chapter_frame(page, 0, 0, buffer, (nuint)pixels.Length - 1));
            Assert.False(NativeMethods.okp_jellyfin_chapter_frame(page, 0, 0, null, (nuint)pixels.Length));
        }
        Assert.All(pixels, value => Assert.Equal(0, value));
    }
}
