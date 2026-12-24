using OkPlayer.Core;

namespace OkPlayer.Tests.YouTube;

public sealed class YouTubePostersTests : IDisposable
{
    private const string Watch = "https://www.youtube.com/watch?v=abcdefghijk";
    private readonly string _folder = Directory.CreateTempSubdirectory("okp-posters-").FullName;
    private readonly List<string> _asked = [];
    private readonly Dictionary<string, byte[]> _there = [];

    public void Dispose() => Directory.Delete(_folder, recursive: true);

    private Task<bool> SaveAsync(string url, string name = "a.jpg") => new YouTubePosters((address, _) =>
    {
        _asked.Add(address.AbsoluteUri);
        return _there.TryGetValue(address.Segments[^1], out var picture)
            ? Task.FromResult(picture) : Task.FromException<byte[]>(new HttpRequestException());
    }).SaveAsync(url, Path.Combine(_folder, name));

    [Fact]
    public async Task The_best_picture_that_is_there_is_kept_and_fetched_once()
    {
        _there["mqdefault.jpg"] = [0xFF, 0xD8, 0xFF, 1];
        Assert.True(await SaveAsync(Watch));
        Assert.True(await SaveAsync(Watch));
        Assert.Equal(["https://i.ytimg.com/vi/abcdefghijk/hq720.jpg", "https://i.ytimg.com/vi/abcdefghijk/mqdefault.jpg"], _asked);
        Assert.Equal(["a.jpg"], Directory.GetFiles(_folder).Select(Path.GetFileName));
    }

    [Fact]
    public async Task What_is_no_picture_or_no_video_leaves_nothing()
    {
        Assert.False(await SaveAsync("https://example.com/watch?v=abcdefghijk"));
        Assert.Empty(_asked);
        _there["hq720.jpg"] = "<html>"u8.ToArray();
        Assert.False(await SaveAsync(Watch));
        Assert.Empty(Directory.GetFiles(_folder));
    }
}
