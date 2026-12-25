using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

public sealed class JellyfinPostersTests : IDisposable
{
    private readonly JellyfinFixture _app = new();
    private readonly JellyfinPosters _posters;
    private readonly List<string> _loaded = [];

    public JellyfinPostersTests()
    {
        _posters = new JellyfinPosters(_app.Service);
        _posters.Loaded += (id, _) => _loaded.Add(id);
    }

    public void Dispose()
    {
        _posters.Dispose();
        _app.Dispose();
    }

    private IEnumerable<string[]> Batches => _app.Core.Requests("artworks")
        .Select(r => r.GetProperty("ids").EnumerateArray().Select(id => id.GetString()!).ToArray());

    [Fact]
    public Task Posters_come_once_and_never_more_than_the_core_takes() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        string[] ids = [.. Enumerable.Range(0, 14).Select(i => $"p{i}")];
        foreach (string id in ids.Concat(ids))
            Assert.Null(_posters.Get(id));
        await _posters.Background;

        Assert.Equal([6, 6, 2], Batches.Select(batch => batch.Length)); // the view names all its rows first
        Assert.Equal(ids.Order(), Batches.SelectMany(batch => batch).Order());
        Assert.Equal(ids.Order(), _loaded.Order());
        Assert.Equal([1, 2, 3], _posters.Get("p0"));
        Assert.Equal(14, _loaded.Count);
    });

    [Fact]
    public Task A_poster_that_is_missing_or_fails_is_not_asked_for_again() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        _app.Core["artworks"] = _ => """{"images":{}}""";
        _posters.Get("a");
        await _posters.Background;
        _app.Core["artworks"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        _posters.Get("b");
        await _posters.Background;
        _posters.Get("a");
        _posters.Get("b");
        await _posters.Background;

        Assert.Equal(2, Batches.Count());
        Assert.Empty(_loaded);
    });

    [Fact]
    public Task Home_may_ask_again_for_those_that_did_not_come() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        _posters.Get("a");
        await _posters.Background;
        _app.Core["artworks"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        _posters.Get("b");
        await _posters.Background;

        _app.Core["artworks"] = _ => """{"images":{"b":"AQID"}}""";
        _posters.Retry();
        Assert.NotNull(_posters.Get("a"));
        Assert.Null(_posters.Get("b"));
        await _posters.Background;
        Assert.NotNull(_posters.Get("b"));
        Assert.Equal(3, Batches.Count());
    });

    [Fact]
    public Task Posters_do_not_outlive_the_account() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        _posters.Get("a");
        await _posters.Background;
        Assert.NotNull(_posters.Get("a"));

        await _app.Service.SignOutAsync();
        await _app.SignInAsync();

        Assert.Null(_posters.Get("a"));
        await _posters.Background;
    });
}
