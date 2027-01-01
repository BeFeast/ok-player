using System.Text.Json;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>The JSON on both sides, as <c>okp_core::jellyfin</c> defines it. The core refuses an unknown field, so
/// requests are compared whole.</summary>
public sealed class JellyfinContractTests
{
    private static void AssertJson(string expected, string actual) =>
        Assert.True(JsonElement.DeepEquals(JsonDocument.Parse(expected).RootElement, JsonDocument.Parse(actual).RootElement), actual);

    [Fact]
    public void Requests_have_the_fields_the_core_knows()
    {
        AssertJson("""{"action":"login","server":"https://a","username":"Ада","password":"\"q\\ "}""",
            JellyfinRequests.Login("https://a", "Ада", "\"q\\ "));
        AssertJson("""{"action":"restore","server":"https://a","credential":"c"}""",
            JellyfinRequests.Restore(new JellyfinSavedSession("https://a", "c")));
        AssertJson("""{"action":"visibility","show_adult":false,"private_libraries":[],"private_session":true,"libraries":true}""",
            JellyfinRequests.Visibility(privateSession: true));
        AssertJson("""{"action":"visibility","show_adult":false,"private_libraries":[],"private_session":false,"libraries":true}""",
            JellyfinRequests.Visibility(privateSession: false));
        AssertJson("""{"action":"children","root":"r","parent":"p","offset":36}""", JellyfinRequests.Children("r", "p", 36));
        AssertJson("""{"action":"search","query":"ночь","browse":true}""", JellyfinRequests.Search("ночь"));
        AssertJson("""{"action":"artworks","ids":["a","b"]}""", JellyfinRequests.Artworks(["a", "b"]));
        AssertJson("""{"action":"play","id":"a"}""", JellyfinRequests.Play("a", null));
        AssertJson("""{"action":"play","id":"a","version":"v"}""", JellyfinRequests.Play("a", "v"));
        AssertJson("""{"action":"resume","browse":true}""", JellyfinRequests.Resume);
        AssertJson("""{"action":"recent","browse":true}""", JellyfinRequests.Recent);
        AssertJson("""{"action":"credential"}""", JellyfinRequests.Credential);
        AssertJson("""{"action":"logout","explicit":false}""", JellyfinRequests.Logout());
        AssertJson("""{"action":"logout","explicit":true,"directory":"/profile"}""",
            JellyfinRequests.Logout(true, "/profile"));
        AssertJson("""
            {"action":"visibility","show_adult":false,"private_libraries":[],"private_session":false,"libraries":true,
             "viewing":{"directory":"/a","retention_days":30}}
            """, JellyfinRequests.Visibility(privateSession: false, "/a", 30));
        AssertJson("""{"action":"visibility","show_adult":false,"private_libraries":[],"private_session":true,"libraries":true}""",
            JellyfinRequests.Visibility(privateSession: true, "/a", 30));
        AssertJson("""{"action":"observe","stream":"s","position":1.5,"duration":10,"playing":true,"stopped":false,"finished":false}""",
            JellyfinRequests.Observe("s", 1.5, 10, playing: true, stopped: false, finished: false));
        AssertJson("""{"action":"consent","enabled":true}""", JellyfinRequests.Consent(true));
        AssertJson("""{"action":"retainviewing","days":7}""", JellyfinRequests.RetainViewing(7));
        AssertJson("""{"action":"history"}""", JellyfinRequests.History);
        AssertJson("""{"action":"clearviewing"}""", JellyfinRequests.ClearViewing);
    }

    [Fact]
    public void A_folder_page_is_read_with_everything_the_core_adds()
    {
        var page = JsonSerializer.Deserialize(
            """
            {"entries":[
              {"id":"f","title":"Season 1","kind":"Season","folder":true,"collection":null,"artwork":true,"artworkTag":"ab"},
              {"id":"e","title":"Pilot","kind":"Episode","folder":false,"collection":null,"video":
                {"id":"e","title":"Pilot","kind":"Episode","year":2020,"series":"Space","season":1,"episode":3,
                 "overview":"…","duration":1500.5,"position":30.25,"progress":0.02,"artwork":true,"played":true,
                 "genres":["Drama"],"backdropTag":"cd","multiple":true,"favorite":true}},
              {"id":"s","title":"Song","kind":"Audio","folder":false,"collection":null,"artists":["Bea"],"year":null,
               "disc":1,"number":2,"duration":200.0}],
             "nextOffset":36,"sortable":false}
            """, JellyfinContract.Default.JellyfinChildrenReply)!;

        Assert.Equal(36, page.NextOffset);
        Assert.Equal(new JellyfinEntry("f", "Season 1", "Season", Folder: true, Artwork: true), page.Entries[0]);
        Assert.Equal(new JellyfinVideo("e", "Pilot", "Episode", 2020, "Space", 1, 3, "…", 1500.5, 30.25, 0.02, true, true),
            page.Entries[1].Video);
        Assert.Null(page.Entries[2].Video);
        Assert.Equal("Audio", page.Entries[2].Kind);
    }

    [Theory]
    [InlineData("""{"entries":null}""")]
    [InlineData("""{}""")]
    [InlineData("""{"entries":[{"title":"no id","kind":"Movie"}]}""")]
    public void A_reply_of_another_shape_is_refused(string reply) =>
        Assert.Throws<JsonException>(() => JsonSerializer.Deserialize(reply, JellyfinContract.Default.JellyfinChildrenReply));

    [Fact]
    public void Nothing_that_grants_access_prints_itself()
    {
        object[] sensitive =
        [
            new JellyfinSavedSession(FakeJellyfin.Server, FakeJellyfin.Token),
            new JellyfinCredentialReply(FakeJellyfin.Server, FakeJellyfin.Token),
            new JellyfinPlayReply(FakeJellyfin.Stream),
            new JellyfinPlayback(FakeJellyfin.Stream, "Film", 0),
            new JellyfinPlayResult(new JellyfinPlayback(FakeJellyfin.Stream, "Film", 0), []),
        ];
        Assert.All(sensitive, value => Assert.All(FakeJellyfin.Secrets, secret => Assert.DoesNotContain(secret, value.ToString())));
    }

    [Fact]
    public void Only_the_scheme_of_the_core_is_a_stream()
    {
        Assert.True(JellyfinPlayback.IsStream("okpjellyfin://a/Jellyfin.mkv"));
        Assert.False(JellyfinPlayback.IsStream("https://a/okpjellyfin://b"));
        Assert.False(JellyfinPlayback.IsStream(null));
    }

    [Fact]
    public void A_log_line_names_no_stream()
    {
        Assert.Equal("[Error] cplayer: Failed to open okpjellyfin://...",
            JellyfinPlayback.Redact($"[Error] cplayer: Failed to open {FakeJellyfin.Stream}"));
        Assert.Equal("a okpjellyfin://... b\nokpjellyfin://... c",
            JellyfinPlayback.Redact("a OKPJellyfin://one/Jellyfin.mkv b\nokpjellyfin://two'. c"));
        Assert.Equal("https://example.org/a", JellyfinPlayback.Redact("https://example.org/a"));
    }

    [Fact]
    public void Without_the_shared_core_an_engine_gets_no_streams()
    {
        Assert.False(JellyfinStreamProtocol.TryAdd(1, 1, out var problem)); // no okp_ffi next to these tests
        Assert.Contains("missing", problem);
    }

    [Fact]
    public void A_row_says_what_it_is()
    {
        static string Detail(JellyfinVideo video) => JellyfinText.Detail(JellyfinEntry.Of(video));

        Assert.Equal("1999 · 2 h 5 min", Detail(new("a", "Film", "Movie", 1999, Duration: 7500)));
        Assert.Equal("Space · S1 E3 · 25 min · Watched",
            Detail(new("a", "Pilot", "Episode", 2020, "Space", 1, 3, Duration: 1500, Played: true)));
        Assert.Equal("Space", Detail(new("a", "Special", "Episode", 2020, "Space")));
        Assert.Equal("2 h", Detail(new("a", "Film", "Movie", Duration: 7200)));
        Assert.Equal("", JellyfinText.Detail(new("f", "Folder", "Folder", Folder: true)));
        Assert.Equal("Cannot be played here yet", JellyfinText.Detail(new("p", "Photo", "Photo")));
    }
}
