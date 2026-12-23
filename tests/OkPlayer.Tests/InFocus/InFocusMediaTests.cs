using OkPlayer.Core.Ffi;
using OkPlayer.Core.InFocus;

namespace OkPlayer.Tests.InFocus;

public sealed class InFocusMediaTests
{
    [Theory]
    [InlineData(@"C:\a.mkv", InFocusSource.LocalFile)]
    [InlineData(@"\\nas\films\a.mkv", InFocusSource.LocalFile)]
    [InlineData("okpjellyfin://grant", InFocusSource.JellyfinStream)]
    [InlineData("https://example.org/okpjellyfin://grant", InFocusSource.Other)]
    [InlineData("smb://nas/a.mkv", InFocusSource.Other)]
    public void The_location_decides_who_is_asked(string location, InFocusSource source)
    {
        var media = new InFocusMedia(location, 1);
        Assert.Equal(source, media.Source);
        Assert.DoesNotContain(location, media.ToString());
    }

    [Theory]
    [InlineData(0, "0:00")]
    [InlineData(59.99, "0:59")]
    [InlineData(3599.5, "59:59")]
    [InlineData(3600, "1:00:00")]
    [InlineData(-3, "0:00")]
    [InlineData(double.NaN, "0:00")]
    [InlineData(double.PositiveInfinity, "0:00")]
    public void Times_are_formatted_like_the_player_clock(double seconds, string text) =>
        Assert.Equal(text, InFocusTime.Format(seconds));

    [Theory]
    [InlineData(80, 0, 80)]          // unknown length
    [InlineData(80, double.NaN, 80)]
    [InlineData(80, 50, 50)]
    [InlineData(double.PositiveInfinity, double.PositiveInfinity, 0)]
    public void A_position_is_clamped_only_to_a_known_length(double seconds, double duration, double expected) =>
        Assert.Equal(expected, InFocusTime.Clamp(seconds, duration));

    [Theory]
    [InlineData(4.9, null)]
    [InlineData(5, "A")]
    [InlineData(19, "A")]
    [InlineData(20, "B")]
    [InlineData(1000, "C")]
    public void The_last_started_chapter_is_the_current_one(double seconds, string? name)
    {
        FilmChapter[] chapters = [new("C", 30), new("A", 5), new("Bad", -1), new("Worse", double.NaN), new("B", 20)];
        Assert.Equal(name, InFocusTime.ChapterAt(chapters, seconds)?.Name);
    }
}
