using OkPlayer.Core;

namespace OkPlayer.Tests.YouTube;

public sealed class YouTubePicturesTests
{
    private static string Address(int i) => $"https://i.ytimg.com/vi/{i}/hq.jpg";

    [Theory]
    [InlineData("https://i.ytimg.com/vi/a/hq.jpg", true)]
    [InlineData("https://yt3.ggpht.com/a", true)]
    [InlineData("http://i.ytimg.com/a", false)]
    [InlineData("https://ytimg.com.example.org/a", false)]
    [InlineData("https://notytimg.com/a", false)]
    [InlineData("https://user@i.ytimg.com/a", false)]
    [InlineData("https://i.ytimg.com:8443/a", false)]
    [InlineData("//i.ytimg.com/a", false)]
    [InlineData("file:///c:/a.jpg", false)]
    public void Only_picture_servers_of_YouTube_are_asked(string address, bool allowed)
    {
        var asked = new List<Uri>();
        using var pictures = new YouTubePictures((uri, _) =>
        {
            asked.Add(uri);
            return Task.FromResult<byte[]>([1]);
        });
        Assert.Null(pictures.Get(address));
        Assert.Equal(allowed ? 1 : 0, asked.Count);
        Assert.Equal(allowed, pictures.Get(address) is not null);
    }

    [Fact]
    public void A_few_load_at_a_time_the_latest_first_and_each_once()
    {
        var waiting = new List<(string Address, TaskCompletionSource<byte[]> Answer)>();
        using var pictures = new YouTubePictures((uri, _) =>
        {
            waiting.Add((uri.AbsoluteUri, new TaskCompletionSource<byte[]>()));
            return waiting[^1].Answer.Task;
        });
        var loaded = new List<string>();
        pictures.Loaded += (address, _) => loaded.Add(address);
        for (int i = 0; i < 10; i++)
        {
            pictures.Get(Address(i));
            pictures.Get(Address(i));
        }
        Assert.Equal(YouTubePictures.MaxLoading, waiting.Count);

        waiting[0].Answer.SetResult([1]);
        Assert.Equal([Address(0)], loaded);
        Assert.Equal(Address(9), waiting[^1].Address);
        for (int i = 1; i < waiting.Count; i++)
            waiting[i].Answer.SetResult([1]);
        Assert.Equal(10, loaded.Distinct().Count());
        Assert.Equal(10, waiting.Count);
    }

    [Fact]
    public void A_picture_that_failed_is_tried_again_when_it_is_next_shown()
    {
        int tries = 0;
        using var pictures = new YouTubePictures((_, _) =>
            ++tries == 1 ? Task.FromException<byte[]>(new HttpRequestException()) : Task.FromResult<byte[]>([1]));
        pictures.Get(Address(1));
        pictures.Get(Address(1));
        Assert.Equal(2, tries);
        Assert.NotNull(pictures.Get(Address(1)));
    }

    [Fact]
    public void Old_pictures_make_room()
    {
        using var pictures = new YouTubePictures((_, _) => Task.FromResult<byte[]>([1]));
        for (int i = 0; i <= YouTubePictures.MaxKept; i++)
            pictures.Get(Address(i));
        Assert.NotNull(pictures.Get(Address(1)));
        Assert.Null(pictures.Get(Address(0)));
    }

    [Fact]
    public void Clearing_forgets_also_what_is_on_its_way()
    {
        var answer = new TaskCompletionSource<byte[]>();
        CancellationToken cancelled = default;
        using var pictures = new YouTubePictures((_, cancellation) =>
        {
            cancelled = cancellation;
            return answer.Task;
        });
        bool loaded = false;
        pictures.Loaded += (_, _) => loaded = true;
        pictures.Get(Address(1));
        pictures.Clear();
        answer.SetResult([1]);
        Assert.True(cancelled.IsCancellationRequested);
        Assert.False(loaded);
        Assert.Null(pictures.Get(Address(1)));
    }
}
