using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

[Collection(RealEngine.Name)]
public sealed class HistoryPostersTests : IDisposable
{
    private const string Video = "https://youtu.be/fixture0001?si=old#fragment";

    private readonly MediaScratch _media = new();

    public void Dispose() => _media.Dispose();

    [LiveMpvFact]
    public void Pages_and_titles_are_told_from_addresses()
    {
        Assert.True(HistoryPosters.IsYouTubeVideoPage(Video));
        Assert.False(HistoryPosters.IsYouTubeVideoPage("https://example.org/fixture0001"));
        Assert.True(HistoryPosters.IsPublicVideoTitle("Зимний прилив 🌊"));
        Assert.False(HistoryPosters.IsPublicVideoTitle("https://example.org/fixture0001"));
        Assert.False(HistoryPosters.IsPublicVideoTitle(""));
    }

    [LiveMpvFact]
    public void A_key_follows_the_file()
    {
        var film = _media.Film("фильм.y4m");

        var key = HistoryPosters.Key(film);
        Assert.Matches("^[0-9a-f]{16}$", key);
        Assert.Equal(key, HistoryPosters.Key(film));
        File.AppendAllText(film, "more");
        Assert.NotEqual(key, HistoryPosters.Key(film));
        Assert.Null(HistoryPosters.Key(_media.File("missing.mkv")));
        Assert.Null(HistoryPosters.Key(_media.Write("notes.txt", "a")));
    }

    [LiveMpvFact]
    public void Online_posters_have_a_current_and_older_places()
    {
        var paths = HistoryPosters.UrlPaths(Video);

        Assert.InRange(paths.Count, 2, 12);
        Assert.Equal(paths.Distinct(), paths);
        Assert.Equal(paths[0], HistoryPosters.UrlPath("https://www.youtube.com/watch?v=fixture0001"));
        Assert.Equal("continue-watching-posters/url-aaf7cc7848cf77dcb13b82c1d91eaf54d9744d706d6d253774cef84dbdbd08dc.jpg", paths[1]);
        Assert.Single(HistoryPosters.UrlPaths("https://example.com/a"));
        Assert.Null(HistoryPosters.UrlPath(""));
        Assert.Empty(HistoryPosters.UrlPaths(""));
    }

    [LiveMpvFact]
    public void Frames_and_posters_are_pictures_of_the_film()
    {
        var film = _media.Film("фильм.y4m");

        MediaScratch.AssertRed(MediaScratch.Centre(Patiently(() => HistoryPosters.FrameAt(film, 0.5)), HistoryPosters.FrameWidth, HistoryPosters.FrameHeight));
        MediaScratch.AssertBlue(MediaScratch.Centre(Patiently(() => HistoryPosters.FrameAt(film, 3)), HistoryPosters.FrameWidth, HistoryPosters.FrameHeight));
        foreach (var duration in new double?[] { null, 4 })
        {
            var (blue, green, red) = MediaScratch.Centre(
                Patiently(() => HistoryPosters.Decode(film, duration)), HistoryPosters.PosterWidth, HistoryPosters.PosterHeight);
            Assert.True(green < 60 && red > 200 != blue > 200, $"{(blue, green, red)}");
        }
        Assert.Null(HistoryPosters.FrameAt(_media.Write("broken.mkv", "not a film"), 0));
        Assert.Null(HistoryPosters.Decode(_media.File("missing.mkv")));

        // The core gives a decoder six seconds, which a busy computer can exceed.
        static byte[]? Patiently(Func<byte[]?> decode)
        {
            byte[]? image = null;
            Eventually.True(() => (image = decode()) is not null, "the film is decoded");
            return image;
        }
    }

    [LiveMpvFact]
    public void Values_that_would_be_misread_are_refused()
    {
        Assert.Throws<ArgumentOutOfRangeException>("duration", () => HistoryPosters.Decode("a", 0));
        Assert.Throws<ArgumentOutOfRangeException>("duration", () => HistoryPosters.Decode("a", double.NaN));
        Assert.Throws<ArgumentOutOfRangeException>("seconds", () => HistoryPosters.FrameAt("a", -1));
        Assert.Throws<ArgumentOutOfRangeException>("seconds", () => HistoryPosters.FrameAt("a", double.NaN));
        Assert.Throws<ArgumentException>("url", () => HistoryPosters.IsYouTubeVideoPage("a\0"));
        Assert.Throws<ArgumentException>("title", () => HistoryPosters.IsPublicVideoTitle("\ud800"));
        Assert.Throws<ArgumentException>("path", () => HistoryPosters.Key("\ud800"));
        Assert.Throws<ArgumentNullException>("url", () => HistoryPosters.UrlPaths(null!));
    }

    [LiveMpvFact]
    public unsafe void The_library_itself_leaves_a_buffer_of_another_size_alone()
    {
        var output = new byte[HistoryPosters.PosterWidth * HistoryPosters.PosterHeight * 4];
        fixed (byte* film = Utf8Text.Encode(_media.Film(), "film"), bad = new byte[] { 0xFF, 0 }, buffer = output)
        {
            Assert.False(LiveMpvMethods.okp_history_poster_key(film, buffer, 16));
            Assert.False(LiveMpvMethods.okp_history_url_poster_path(film, buffer, 98));
            Assert.False(LiveMpvMethods.okp_history_url_poster_path_at(film, 0, buffer, 98));
            Assert.False(LiveMpvMethods.okp_history_poster_decode(film, 4, buffer, (nuint)output.Length - 1));
            Assert.False(LiveMpvMethods.okp_media_frame_decode(film, 0, buffer, (nuint)output.Length));
            Assert.False(LiveMpvMethods.okp_history_poster_key(bad, buffer, 17));
            Assert.False(LiveMpvMethods.okp_history_poster_key(null, buffer, 17));
            Assert.False(LiveMpvMethods.okp_is_youtube_video_page(null) || LiveMpvMethods.okp_is_youtube_video_page(bad));
            Assert.False(LiveMpvMethods.okp_is_public_video_title(null) || LiveMpvMethods.okp_is_public_video_title(bad));
        }
        Assert.All(output, value => Assert.Equal(0, value));
    }
}
