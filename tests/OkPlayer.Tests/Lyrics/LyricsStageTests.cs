using OkPlayer.Core;
using OkPlayer.Core.Lyrics;

namespace OkPlayer.Tests.Lyrics;

public class LyricsStageTests
{
    private static readonly LrcDocument Sheet = Lrc.Parse("[00:10.00] one\n[00:20.00]\n[00:30.00] two");
    private static readonly LyricsView Synced = View(LyricsState.Synced);
    private static readonly LyricsView Missing = View(LyricsState.Missing);

    private static LyricsView View(LyricsState state)
        => new(state, LyricsOrigin.None, LrcDocument.Empty, null, null, LyricsAction.None);

    [Theory]
    [InlineData(0, "♪", null, "one", 10.0)]    // before the first line
    [InlineData(10, "one", 10.0, "♪", null)]
    [InlineData(29.9, "♪", null, "two", 30.0)] // a pause leads nowhere, the line after it does
    [InlineData(99, "two", 30.0, null, null)]
    public void Stage_shows_the_line_being_sung_and_the_next(
        double at, string current, double? currentSeconds, string? next, double? nextSeconds)
    {
        LyricsStage stage = LyricsStage.At(Sheet, LyricSync.ActiveIndex(Sheet.Lines, at));

        Assert.Equal(new StageLine(current, currentSeconds), stage.Current);
        Assert.Equal(next is null ? null : new StageLine(next, nextSeconds), stage.Next);
    }

    [Fact]
    public void Esc_leads_from_Stage_to_the_panel_and_then_out()
    {
        var panel = new LyricsPanel();
        Assert.False(panel.StepBack(Synced)); // Esc is for something else

        panel.Open();
        panel.OpenStage();
        Assert.True(panel.ShowsStage(Synced));

        Assert.True(panel.StepBack(Synced));
        Assert.Equal((true, false), (panel.IsOpen, panel.ShowsStage(Synced)));
        Assert.True(panel.StepBack(Synced));
        Assert.False(panel.IsOpen);
    }

    [Fact]
    public void Stage_gives_way_to_a_song_without_times_and_comes_back()
    {
        var panel = new LyricsPanel();
        panel.Open();
        panel.OpenStage();

        Assert.False(panel.ShowsStage(Missing)); // the panel is there, with its button
        Assert.False(panel.ShowsStage(View(LyricsState.Plain)));
        Assert.True(panel.ShowsStage(Synced));

        panel.StepBack(Missing); // what is seen is the panel, so Esc closes that
        Assert.False(panel.IsOpen);
        panel.Open();
        Assert.False(panel.ShowsStage(Synced));
    }

    [Fact]
    public void The_text_grows_with_the_player_and_shrinks_only_for_a_line_that_does_not_fit()
    {
        Assert.Equal(14, LyricsStage.TextSize(200, 100));
        Assert.True(LyricsStage.TextSize(1920, 1080) > LyricsStage.TextSize(960, 540));
        Assert.Equal(96, LyricsStage.TextSize(7680, 4320));

        Assert.Equal(80, LyricsStage.Fit(80, 300, size => size * 2));
        double fitted = LyricsStage.Fit(80, 300, size => size * 6);
        Assert.InRange(fitted, 40, 50);
        Assert.Equal(14, LyricsStage.Fit(80, 0, size => size)); // no room at all still ends
    }
}
