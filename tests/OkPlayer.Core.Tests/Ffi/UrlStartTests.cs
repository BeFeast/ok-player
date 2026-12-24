using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

public class UrlStartTests
{
    [Theory]
    [InlineData("https://youtu.be/fixture0001?t=90", 90.0)]
    [InlineData("https://youtu.be/fixture0001?si=x&t=1h2m3s", 3723.0)]
    [InlineData("https://www.youtube.com/watch?v=fixture0001&start=90", 90.0)]
    [InlineData("https://www.youtube.com/watch?v=fixture0001#t=1:30", 90.0)]
    [InlineData("https://www.youtube.com/watch?v=fixture0001&t=0", 0.0)]
    [InlineData("https://www.youtube.com/watch?v=fixture0001&t=abc", null)]
    [InlineData("https://www.youtube.com/watch?v=fixture0001", null)]
    [InlineData("C:\\film.mkv", null)]
    public void The_core_reads_the_start_time(string address, double? seconds) => Assert.Equal(seconds, UrlStart.Of(address));

    [Fact]
    public void Text_that_would_change_on_the_way_is_refused() =>
        Assert.Throws<ArgumentException>("url", () => UrlStart.Of("https://youtu.be/\ud800"));
}
