using OkPlayer.Core;

namespace OkPlayer.Tests;

public class YouTubeLinkTests
{
    private const string Watch = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";

    [Theory]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ")]
    [InlineData("  https://www.youtube.com/watch?v=dQw4w9WgXcQ\n")]
    [InlineData("http://youtube.com/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://m.youtube.com/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://YouTube.com/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://www.youtube.com:443/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://www.youtube.com/watch?list=PL123&v=dQw4w9WgXcQ&index=4#t=10")]
    [InlineData("https://youtu.be/dQw4w9WgXcQ")]
    [InlineData("https://youtu.be/dQw4w9WgXcQ?si=trackingSecret&t=42")]
    [InlineData("https://www.youtube.com/shorts/dQw4w9WgXcQ")]
    [InlineData("https://www.youtube.com/live/dQw4w9WgXcQ?feature=share")]
    [InlineData("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=RDAMVM")]
    [InlineData("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ")]
    // punctuation that is legal unescaped in a parameter the player drops
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&ab_channel=It'sMe")]
    [InlineData("https://www.youtube.com/watch?ab_channel=Name(Official)&v=dQw4w9WgXcQ")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&ab_channel=Yahoo!*$;x")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&x=$(calc)")]
    public void Every_spelling_of_a_video_becomes_one_watch_url(string text)
    {
        Assert.Equal(YouTubeLinkKind.Video, YouTubeLink.Classify(text, out var link));
        Assert.Equal(Watch, link!.WatchUrl);
        Assert.Equal("dQw4w9WgXcQ", link.VideoId);
    }

    [Theory]
    [InlineData(null)]
    [InlineData("")]
    [InlineData("not a url")]
    [InlineData(@"C:\Videos\youtube.com\clip.mkv")]
    [InlineData("https://notyoutube.com/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://youtube.com.evil.test/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://youtube.com@evil.test/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://example.com/youtube.com/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://example.com/movie.mkv")]
    [InlineData("smb://host/share/file.mkv")]
    public void Other_addresses_and_look_alike_hosts_are_not_youtube(string? text)
    {
        Assert.Equal(YouTubeLinkKind.NotYouTube, YouTubeLink.Classify(text, out var link));
        Assert.Null(link);
    }

    [Theory]
    // options and shell syntax smuggled in with the link
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ --exec calc.exe")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ\n--exec=calc.exe")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&x= --exec calc.exe")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ;calc.exe")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ$(calc)")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9W(XcQ")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&x=`calc`")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ|calc")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ\"&calc")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&x=>out.txt")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&x=^&calc")]
    [InlineData("https://www.youtube.com/watch?v=--exec=calc")]
    [InlineData("https://youtu.be/--exec")]
    // not plain web addresses
    [InlineData("ftp://www.youtube.com/watch?v=dQw4w9WgXcQ")]
    [InlineData("javascript://www.youtube.com/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://user:pass@www.youtube.com/watch?v=dQw4w9WgXcQ")]
    [InlineData("https://www.youtube.com:8443/watch?v=dQw4w9WgXcQ")]
    // not one unambiguous video
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&v=aaaaaaaaaaa")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&%76=aaaaaaaaaaa")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXc")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQQ")]
    [InlineData("https://www.youtube.com/watch")]
    [InlineData("https://www.youtube.com/playlist?list=PL123")]
    [InlineData("https://www.youtube.com/@channel/videos")]
    [InlineData("https://www.youtube.com/")]
    [InlineData("https://youtu.be/dQw4w9WgXcQ/extra")]
    public void Unsafe_and_ambiguous_youtube_links_are_refused(string text)
    {
        Assert.Equal(YouTubeLinkKind.Refused, YouTubeLink.Classify(text, out var link));
        Assert.Null(link);
    }

    [Theory]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&ab_channel=Some%20One")]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&ab_channel=A%7CB%22C")]
    public void A_dropped_link_with_an_escaped_parameter_still_opens(string address)
    {
        Assert.Equal(YouTubeLinkKind.Video, YouTubeLink.Classify(YouTubeLink.DroppedAddress(new Uri(address)), out var link));
        Assert.Equal(Watch, link!.WatchUrl);
    }

    [Fact]
    public void Other_dropped_links_keep_their_readable_form()
        => Assert.Equal("https://example.com/my movie.mkv",
            YouTubeLink.DroppedAddress(new Uri("https://example.com/my%20movie.mkv")));
}
