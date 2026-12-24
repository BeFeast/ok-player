using System.Text;
using OkPlayer.Core;

namespace OkPlayer.Tests;

public class YouTubeMetadataTests
{
    private const string Id = "dQw4w9WgXcQ";
    private const string Combined = """ "url":"https://media.test/v.mp4","ext":"mp4","vcodec":"avc1","acodec":"mp4a" """;

    private static YouTubeLink Link()
    {
        YouTubeLink.Classify("https://youtu.be/" + Id, out var link);
        return link!;
    }

    private static YouTubeVideo Parse(string json) => YouTubeMetadata.Parse(json, Link());

    private const string Full = """
        {
          "id": "dQw4w9WgXcQ", "title": " Concert\n Film ", "channel": "Stage Channel", "uploader": "Someone",
          "description": "Opening notes\r\n\r\nhttps://example.org/notes  ", "duration": 625.4,
          "upload_date": "20261220", "view_count": 1234567, "like_count": 890,
          "thumbnail": "https://i.ytimg.test/poster.jpg",
          "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ&token=private",
          "chapters": [
            {"start_time": 60, "end_time": 625, "title": "Second; part = #2"},
            {"start_time": 0.0, "end_time": 60, "title": "Intro"},
            {"start_time": 60, "title": "Duplicate"}, {"start_time": -5, "title": "Bad"}, {"title": "No time"}, null
          ],
          "requested_formats": [
            {"url": "https://media.test/video?sig=V", "ext": "mp4", "vcodec": "avc1", "acodec": "none",
             "http_headers": {"User-Agent": "Agent/1", "Referer": "https://www.youtube.com/"}},
            {"url": "https://media.test/audio?sig=A", "ext": "m4a", "vcodec": "none", "acodec": "mp4a",
             "http_headers": {"User-Agent": "Agent/1"}}
          ]
        }
        """;

    [Fact]
    public void Full_metadata_is_read()
    {
        YouTubeVideo video = Parse(Full);

        Assert.Equal("https://www.youtube.com/watch?v=" + Id, video.WatchUrl);
        Assert.Equal("Concert Film", video.Title);
        Assert.Equal("Stage Channel", video.Channel);
        Assert.Equal("Opening notes\n\nhttps://example.org/notes", video.Description);
        Assert.Equal(625.4, video.Duration);
        Assert.Equal(new DateOnly(2026, 12, 20), video.Published);
        Assert.Equal(1234567, video.Views);
        Assert.Equal(890, video.Likes);
        Assert.Equal("https://i.ytimg.test/poster.jpg", video.ThumbnailUrl);
        Assert.Equal("https://media.test/video?sig=V", video.MediaUrl);
        Assert.Equal("https://media.test/audio?sig=A", video.AudioUrl);
        Assert.Equal("Agent/1", video.UserAgent);
        Assert.Equal("https://www.youtube.com/", video.Referrer);
        Assert.Equal(
            new[] { new YouTubeChapter(0, "Intro"), new YouTubeChapter(60, "Second; part = #2") }, video.Chapters);
    }

    [Fact]
    public void Printing_a_video_never_shows_its_signed_addresses()
        => Assert.DoesNotContain("sig=", Parse(Full).ToString());

    [Fact]
    public void Only_a_stream_is_required()
    {
        YouTubeVideo video = Parse($$"""{ {{Combined}} }""");

        Assert.Equal("https://media.test/v.mp4", video.MediaUrl);
        Assert.Null(video.AudioUrl);
        Assert.Null(video.Title);
        Assert.Null(video.Channel);
        Assert.Null(video.Description);
        Assert.Null(video.Duration);
        Assert.Null(video.Published);
        Assert.Null(video.ThumbnailUrl);
        Assert.Empty(video.Chapters);
    }

    [Fact]
    public void Fields_of_an_unexpected_type_count_as_missing()
    {
        YouTubeVideo video = Parse($$"""
            { {{Combined}}, "title": 5, "channel": null, "uploader": "Fallback", "description": [], "duration": "long",
              "upload_date": "20261341", "view_count": -3, "chapters": {"a": 1}, "http_headers": "x",
              "thumbnail": "javascript:alert(1)" }
            """);

        Assert.Null(video.Title);
        Assert.Equal("Fallback", video.Channel);
        Assert.Null(video.Description);
        Assert.Null(video.Duration);
        Assert.Null(video.Published);
        Assert.Null(video.Views);
        Assert.Null(video.UserAgent);
        Assert.Null(video.ThumbnailUrl);
        Assert.Empty(video.Chapters);
    }

    [Fact]
    public void A_title_cut_inside_an_emoji_does_not_break_the_open()
        => Assert.Null(Parse($$"""{ {{Combined}}, "title": "Hi \ud83d" }""").Title);

    [Theory]
    [InlineData("")]
    [InlineData("not json")]
    [InlineData("{\"title\": \"cut off")]
    [InlineData("null")]
    [InlineData("[1, 2]")]
    [InlineData("{}")]
    [InlineData("""{"title":"No stream","formats":[]}""")]
    [InlineData("""{"url":"file:///C:/secret.mp4"}""")]
    [InlineData("""{"url":"https://media.test/a b"}""")]
    [InlineData("""{"url":"https://media.test/sheet","ext":"mhtml"}""")]
    [InlineData("""{"url":"https://media.test/x","vcodec":"none","acodec":"none"}""")]
    public void Malformed_or_streamless_metadata_is_one_clean_error(string json)
    {
        var error = Assert.Throws<YouTubeResolveException>(() => Parse(json));
        Assert.Equal(YouTubeErrorKind.BadMetadata, error.Kind);
    }

    [Fact]
    public void Audio_only_video_plays_its_audio()
    {
        YouTubeVideo video = Parse("""
            {"requested_formats":[{"url":"https://media.test/a","vcodec":"none","acodec":"opus"}]}
            """);
        Assert.Equal("https://media.test/a", video.MediaUrl);
        Assert.Null(video.AudioUrl);
    }

    [Fact]
    public void Audio_comes_from_the_client_that_serves_the_video()
    {
        YouTubeVideo video = Parse("""
            {
              "requested_formats": [
                {"url":"https://media.test/v","vcodec":"vp9","acodec":"none","http_headers":{"User-Agent":"One"}},
                {"url":"https://media.test/foreign","vcodec":"none","acodec":"opus","http_headers":{"User-Agent":"Two"}}],
              "formats": [
                {"url":"https://media.test/low","vcodec":"none","acodec":"opus","abr":50,"http_headers":{"User-Agent":"One"}},
                {"url":"https://media.test/high","vcodec":"none","acodec":"opus","abr":128,"http_headers":{"User-Agent":"One"}},
                {"url":"https://media.test/foreign","vcodec":"none","acodec":"opus","abr":160,"http_headers":{"User-Agent":"Two"}}]
            }
            """);
        Assert.Equal("https://media.test/high", video.AudioUrl);
        Assert.Equal("One", video.UserAgent);
    }

    [Fact]
    public void Facts_of_a_substituted_video_are_not_shown()
    {
        YouTubeVideo video = Parse($$"""
            { {{Combined}}, "id": "aaaaaaaaaaa", "title": "Trailer", "channel": "Studio", "description": "Other" }
            """);
        Assert.Equal("Trailer", video.Title);
        Assert.False(video.CanResume);
        Assert.Null(video.Channel);
        Assert.Null(video.Description);
    }

    [Theory]
    [InlineData("1e13")]
    [InlineData("1e300")]
    [InlineData("31622401")] // a second over 366 days
    [InlineData("-5")]
    public void An_impossible_duration_is_left_out_of_the_details(string duration)
    {
        YouTubeVideo video = Parse($$"""{ {{Combined}}, "duration": {{duration}} }""");
        Assert.Null(video.Duration);
        Assert.DoesNotContain(VideoDetails.For(video.WatchUrl, video)!.Facts, f => f.Label == "Duration");
    }

    [Fact]
    public void A_very_long_video_keeps_its_duration()
    {
        YouTubeVideo video = Parse($$"""{ {{Combined}}, "duration": 2146500 }"""); // 596 hours
        Assert.Contains(("Duration", "596:15:00"), VideoDetails.For(video.WatchUrl, video)!.Facts);
    }

    [Fact]
    public void Live_video_has_no_duration_or_chapters()
    {
        YouTubeVideo video = Parse($$"""
            { {{Combined}}, "live_status": "is_live", "duration": 100, "chapters": [{"start_time": 0}] }
            """);
        Assert.True(video.IsLive);
        Assert.False(video.CanResume);
        Assert.Null(video.Duration);
        Assert.Empty(video.Chapters);
    }

    // ---- the engine command ----

    [Fact]
    public void Two_streams_load_as_one_timeline_with_file_local_options()
    {
        string[] command = YouTubeLoad.Command(Parse(Full));

        Assert.Equal(
            "edl://!no_clip;!no_chapters;%30%https://media.test/video?sig=V"
            + ";!new_stream;!no_clip;!no_chapters;%30%https://media.test/audio?sig=A", command[1]);
        Assert.Equal(new[] { "loadfile", command[1], "replace", "-1", command[4] }, command);
        Assert.Contains("force-media-title=%12%Concert Film,", command[4]);
        Assert.Contains("user-agent=%7%Agent/1,", command[4]);
        Assert.Contains("referrer=%24%https://www.youtube.com/,", command[4]);
        Assert.Contains(
            "memory://;FFMETADATA1\n"
            + "[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=60000\ntitle=Intro\n"
            + "[CHAPTER]\nTIMEBASE=1/1000\nSTART=60000\nEND=625400\ntitle=Second\\; part \\= \\#2\n", command[4]);
    }

    [Fact]
    public void Option_values_are_quoted_by_their_utf8_length()
    {
        const string title = "Приві́т, a=b,sid=no";
        string[] command = YouTubeLoad.Command(Parse($$"""{ {{Combined}}, "title": "{{title}}" }"""));
        Assert.Equal("https://media.test/v.mp4", command[1]);
        Assert.Equal($"force-media-title=%{Encoding.UTF8.GetByteCount(title)}%{title}", command[4]);
    }

    [Fact]
    public void A_missing_title_never_falls_back_to_the_stream_address()
        => Assert.Equal("force-media-title=%7%YouTube", YouTubeLoad.Command(Parse($$"""{ {{Combined}} }"""))[4]);
}
