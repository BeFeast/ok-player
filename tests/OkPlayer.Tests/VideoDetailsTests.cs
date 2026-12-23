using OkPlayer.Core;

namespace OkPlayer.Tests;

public class VideoDetailsTests
{
    private const string Watch = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";

    private static readonly YouTubeVideo Video = new()
    {
        WatchUrl = Watch,
        MediaUrl = "https://media.test/video?sig=SECRET",
        AudioUrl = "https://media.test/audio?sig=SECRET",
        Title = "Concert Film",
        Channel = "Stage Channel",
        Description = "Opening notes\n\nLinks",
        Published = new DateOnly(2026, 12, 20),
        Duration = 3725.4,
        Views = 1234567,
        Likes = 890,
    };

    [Fact]
    public void A_youtube_video_shows_its_public_facts()
    {
        VideoDetails details = VideoDetails.For(Watch, Video)!;

        Assert.Equal("Concert Film", details.Title);
        Assert.Equal("Stage Channel", details.Channel);
        Assert.Equal("Opening notes\n\nLinks", details.Description);
        Assert.Equal(Watch, details.WatchUrl);
        Assert.Equal(new[]
        {
            ("Published", "December 20, 2026"), ("Duration", "1:02:05"), ("Views", "1,234,567"), ("Likes", "890"),
        }, details.Facts);
    }

    [Theory]
    [InlineData(null)]
    [InlineData(@"C:\Videos\movie.mkv")]
    [InlineData("https://example.com/movie.mkv")]
    [InlineData("https://www.youtube.com/watch?v=aaaaaaaaaaa")] // opened after this video was resolved
    public void Other_media_has_no_video_details(string? currentPath)
        => Assert.Null(VideoDetails.For(currentPath, Video));

    [Fact]
    public void A_local_file_has_no_video_details()
        => Assert.Null(VideoDetails.For(@"C:\Videos\movie.mkv", null));

    [Fact]
    public void Missing_facts_are_left_out()
    {
        VideoDetails details = VideoDetails.For(Watch, new YouTubeVideo { WatchUrl = Watch, MediaUrl = "https://media.test/v" })!;
        Assert.Equal("YouTube video", details.Title);
        Assert.Empty(details.Facts);
        Assert.Equal($"VIDEO DETAILS\n  Title: YouTube video\n  URL: {Watch}\n", details.ClipboardText());
    }

    [Theory]
    [InlineData(59.6, "1:00")]
    [InlineData(625, "10:25")]
    [InlineData(3599.7, "1:00:00")]
    [InlineData(90000, "25:00:00")]
    public void Duration_reads_like_the_watch_page(double seconds, string expected)
        => Assert.Contains(("Duration", expected), VideoDetails.For(Watch, Video with { Duration = seconds })!.Facts);

    [Fact]
    public void A_live_stream_says_so()
        => Assert.Contains(("Duration", "Live"), VideoDetails.For(Watch, Video with { IsLive = true, Duration = null })!.Facts);

    [Fact]
    public void Copied_text_has_the_link_and_no_signed_address()
    {
        string text = VideoDetails.For(Watch, Video)!.ClipboardText();
        Assert.Contains("  URL: " + Watch, text);
        Assert.Contains("  Channel: Stage Channel", text);
        Assert.EndsWith("Opening notes\n\nLinks\n", text);
        Assert.DoesNotContain("SECRET", text);
    }
}
