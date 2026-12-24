using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Search in what was said and shown so far.</summary>
public sealed class SceneAndPictureTests : IDisposable
{
    private readonly MediaScratch _media = new();

    public void Dispose() => _media.Dispose();

    private string Subtitles() => _media.Write("фильм.srt",
        "1\n00:00:02,000 --> 00:00:04,000\nПисьмо пришло 📨\n\n2\n00:00:05,000 --> 00:00:07,000\nThe answer.\n");

    [LiveMpvFact]
    public void A_recap_ends_at_the_position()
    {
        var file = Subtitles();

        var scene = SceneContext.Read(file, position: 6, delay: 0.5);
        Assert.NotNull(scene);
        Assert.Equal([new(2.5, 4.5, 0.5, "Письмо пришло 📨")], scene.Lines);
        Assert.Equal([new(0, 0, SceneMatch.Quote)], scene.Picks);
        Assert.False(scene.Truncated || scene.Lyrics);
        Assert.Equal(2, SceneContext.Read(file, 8)!.Lines.Count);
        Assert.Equal("The answer.", Assert.Single(SceneContext.Read(file, 8, since: 4.5)!.Lines).Text);
    }

    [LiveMpvFact]
    public void A_search_finds_words()
    {
        var file = Subtitles();

        Assert.Equal([new(0, 0, SceneMatch.Phrase)], SceneContext.Read(file, 8, query: "ПИСЬМО пришло")!.Picks);
        Assert.Equal([new(0, 0, SceneMatch.Words)], SceneContext.Read(file, 8, query: "пришло письмо")!.Picks);
        Assert.Empty(SceneContext.Read(file, 8, query: "later")!.Picks);
        var lyrics = SceneContext.Read(_media.Write("song.lrc", "[00:01.00]La la\n"), 5, query: "la");
        Assert.True(lyrics!.Lyrics);
        Assert.Null(Assert.Single(lyrics.Lines).EndSeconds);
    }

    [LiveMpvFact]
    public unsafe void What_cannot_be_read_has_no_scene()
    {
        var file = Subtitles();

        Assert.Null(SceneContext.Read(_media.File("missing.srt"), 1));
        Assert.Null(SceneContext.Read(_media.Write("film.mkv", "a"), 1));
        Assert.Null(SceneContext.Read(file, double.NaN));
        Assert.Null(SceneContext.Read(file, 1, since: 2));
        Assert.Null(SceneContext.Read(file, 1, query: " "));
        Assert.Throws<ArgumentException>("path", () => SceneContext.Read("relative.srt", 1));
        Assert.Throws<ArgumentException>("query", () => SceneContext.Read(file, 1, query: "\ud800"));
        fixed (byte* path = Utf8Text.Encode(file, "file"), bad = new byte[] { 0xFF, 0 })
        {
            using var forNull = LiveMpvMethods.okp_scene_context(null, 1, 0, 0, null);
            using var forBad = LiveMpvMethods.okp_scene_context(path, 1, 0, 0, bad);
            Assert.True(forNull.IsInvalid && forBad.IsInvalid);
        }
    }

    [LiveMpvFact]
    public void Frames_are_sampled_up_to_the_position()
    {
        Assert.Equal([0.25], VisualSearch.FrameTimes(0.5, recent: false));
        var film = VisualSearch.FrameTimes(7200, recent: false);
        Assert.Equal(VisualSearch.MaxFrames, film.Count);
        Assert.Equal((7170, 30), (film[0], film[^1]));
        Assert.Equal(7080.5, VisualSearch.FrameTimes(7200, recent: true)[^1]);
        Assert.Empty(VisualSearch.FrameTimes(double.NaN, true));
    }

    [LiveMpvFact]
    public void Observations_are_ranked()
    {
        PictureObservation[] frames =
        [
            new(2, "СИНИЙ ПОРТ", "", 0.3), new(3, "Синий порт", "", 0.5), new(10, "порт", "синий", 0.1),
            new(19, "ПОРТ", "", 0), new(22, "синий порт", "", 0), new(15, "", ""),
        ];

        Assert.Equal([1, 2], VisualSearch.Find("сИнИй  порт", 20, frames));
        Assert.Equal([2, 0], VisualSearch.FindSimilar(20, frames));
        Assert.Empty(VisualSearch.Find("a", 20, []));
    }

    [LiveMpvFact]
    public unsafe void Searches_that_would_change_on_the_way_are_refused()
    {
        var frame = new PictureObservation(1, "", "");

        Assert.Throws<ArgumentOutOfRangeException>("frames", () => VisualSearch.Find("a", 1, [.. Enumerable.Repeat(frame, 121)]));
        Assert.Throws<ArgumentException>("frames", () => VisualSearch.Find("a", 1, [frame with { Text = new string('a', 3 << 20) }]));
        Assert.Throws<ArgumentException>("frames", () => VisualSearch.Find("\ud800", 1, [frame]));
        Assert.ThrowsAny<ArgumentException>(() => VisualSearch.FindSimilar(double.NaN, [frame]));
        Assert.Throws<ArgumentNullException>("query", () => VisualSearch.Find(null!, 1, []));
        Assert.Throws<ArgumentNullException>("frames", () => VisualSearch.FindSimilar(1, null!));
        fixed (byte* bad = new byte[] { 0xFF, 0 }, empty = "{}\0"u8)
        {
            using var forNull = LiveMpvMethods.okp_picture_results(null);
            using var forBad = LiveMpvMethods.okp_picture_results(bad);
            using var forEmpty = LiveMpvMethods.okp_picture_results(empty);
            Assert.True(forNull.IsInvalid && forBad.IsInvalid && forEmpty.IsInvalid);
        }
    }
}
