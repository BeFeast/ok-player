using System.Text.Json;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.InFocus;

namespace OkPlayer.Tests.InFocus;

public sealed class FilmPageTests
{
    private const string Details = """
        {"details":{"key":"page:1","director":"Dee","certificate":"PG","community":7.25,"critic":88.0,
          "studios":["North","South"],"cast":[],"crew":[],"chapters":[],
          "trailers":[{"video":"aqz-KE-bpKQ","name":null,"url":"https://www.youtube.com/watch?v=aqz-KE-bpKQ"},
                      {"video":"x","name":"Bad","url":"http://www.youtube.com/watch?v=x"}],
          "links":[{"name":"IMDb","url":"https://www.imdb.com/title/tt0000001"}]},
         "versions":[],"multiple":false}
        """;
    private const string Similar = """{"items":[{"id":"1","title":"Ground","year":2001},{"id":"2","title":"Sea","year":null}]}""";

    private readonly List<string> _requests = [];

    private static JellyfinReply Reply(string json, string? error = null) =>
        new(JsonDocument.Parse(json).RootElement, error, false, false);

    private Task<FilmPage?> Read(JellyfinReply details, JellyfinReply similar, CancellationToken cancel = default) =>
        FilmPageReader.ReadAsync((request, _) =>
        {
            _requests.Add(request);
            return Task.FromResult(_requests.Count == 1 ? details : similar);
        }, "a\"b", " Plot ", cancel);

    [Fact]
    public async Task A_page_has_facts_trailers_and_similar_films()
    {
        FilmPage page = (await Read(Reply(Details), Reply(Similar)))!;
        Assert.Equal(["""{"action":"details","id":"a\u0022b"}""", """{"action":"similar","id":"a\u0022b"}"""], _requests);
        Assert.Equal("Plot", page.Overview);
        Assert.Equal("Directed by Dee \u00B7 PG \u00B7 7.3/10 \u00B7 Critics 88% \u00B7 North \u00B7 South", page.Facts);
        var trailer = Assert.Single(page.Trailers); // the one without https is left out
        Assert.Equal(("Trailer", "https://www.youtube.com/watch?v=aqz-KE-bpKQ"), (trailer.Name, trailer.Address.AbsoluteUri));
        Assert.Equal("IMDb", Assert.Single(page.Links).Name);
        Assert.Equal([new SimilarFilm("Ground", 2001), new SimilarFilm("Sea", null)], page.Similar);
    }

    [Fact]
    public async Task Similar_films_are_optional()
    {
        FilmPage page = (await Read(Reply(Details), Reply("{}", "The server is busy.")))!;
        Assert.Empty(page.Similar);
        Assert.Single(page.Trailers);
    }

    [Theory]
    [InlineData("""{"details":{}}""")]
    [InlineData("""{"details":{"director":" ","certificate":7,"community":11,"critic":-1,"studios":"North","trailers":[1,{"url":3},null],"links":{}}}""")]
    public async Task Missing_and_malformed_fields_are_left_out(string details)
    {
        FilmPage page = (await Read(Reply(details), Reply("""{"items":[7,{"title":""},{"year":2001}]}""")))!;
        Assert.Equal("", page.Facts);
        Assert.Empty(page.Studios);
        Assert.Empty(page.Trailers);
        Assert.Empty(page.Links);
        Assert.Empty(page.Similar);
    }

    [Theory]
    [InlineData("{}", "Not found.")]
    [InlineData("{}", null)]
    [InlineData("""{"details":[]}""", null)]
    [InlineData("[]", null)]
    [InlineData(Details, "Sign in again.")]
    public async Task Without_details_there_is_no_page(string details, string? error)
    {
        Assert.Null(await Read(Reply(details, error), Reply(Similar)));
        if (error is not null)
            Assert.Single(_requests); // nothing more is asked after a refusal
    }

    [Fact]
    public async Task A_canceled_page_sends_no_further_request()
    {
        using var cancel = new CancellationTokenSource();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => FilmPageReader.ReadAsync((request, _) =>
        {
            _requests.Add(request);
            cancel.Cancel();
            return Task.FromResult(Reply(Details));
        }, "1", null, cancel.Token));
        Assert.Single(_requests);
    }
}
