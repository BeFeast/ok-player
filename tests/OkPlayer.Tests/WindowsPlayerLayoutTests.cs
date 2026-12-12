using OkPlayer.App;

namespace OkPlayer.Tests;

public class WindowsPlayerLayoutTests
{
    [Theory]
    [InlineData("https://viewer:password@media.example/secret/stream?sig=secret#id", "media.example")]
    [InlineData("rtsp://media.example:554/token/live", "media.example")]
    [InlineData("https://?key=secret", "Stream")]
    [InlineData("Part 1 / Part 2", "Part 1 / Part 2")]
    [InlineData(null, "")]
    public void PlayerTitleHidesStreamSecrets(string? title, string expected)
        => Assert.Equal(expected, PlayerText.Title(title));

    [Theory]
    [InlineData(424, 242)]
    [InlineData(440, 280)]
    [InlineData(624, 360)]
    [InlineData(720, 480)]
    [InlineData(960, 540)]
    [InlineData(1250, 700)]
    [InlineData(1920, 1080)]
    public void WelcomeFitsBothRowsAndKeepsTitlesVisible(double width, double height)
    {
        var view = PlayerLayout.Measure(width, height, 3);
        Assert.InRange(view.ContentWidth, 1, Math.Min(width - 32, 960));
        Assert.Equal(view.HeroHeight, view.SecondaryHeight * 2 + view.Gap);
        Assert.InRange(view.HeroHeight, view.HeroWidth * 9 / 16 - .5, view.HeroWidth * 9 / 16 + .5);
        Assert.True(view.HeroWidth > view.SecondaryWidth);
        Assert.True(view.ContentWidth - view.HeroWidth - view.Gap - view.SecondaryWidth >= 80);
        Assert.Equal(view, PlayerLayout.Measure(width, height, 10));
        var single = PlayerLayout.Measure(width, height, 1);
        Assert.Equal(single.HeroWidth, single.ContentWidth);
    }

    [Fact]
    public void TransportFitsEachSideOfPlayThroughEveryBreakpoint()
    {
        for (int width = 320; width <= 1200; width++)
        {
            var view = PlayerLayout.Measure(width, 540, 2);
            double centre = view.ShowSkip ? 132 : 48;
            double available = (width - centre - 40) / 2.0;
            int commands = 2 + new[] { view.ShowChapters, view.ShowSubtitles, view.ShowAudio, view.ShowCapture }.Count(v => v);
            Assert.True(40 * commands <= available, $"Right commands at {width}");
            Assert.True(40 + (view.ShowSpeed ? 56 : 0) <= available, $"Volume and speed at {width}");
        }
    }

    [Theory]
    [InlineData(440, 1)]
    [InlineData(640, 3)]
    [InlineData(879, 3)]
    [InlineData(880, 4)]
    [InlineData(1440, 4)]
    public void HistoryAdaptsToClientWidth(double width, int expected)
    {
        var (columns, cardWidth) = PlayerLayout.HistoryGrid(width);
        Assert.Equal(expected, columns);
        Assert.InRange(columns * (cardWidth + 16) + 64, Math.Min(width, 1008) - columns, Math.Min(width, 1008));
    }
}
