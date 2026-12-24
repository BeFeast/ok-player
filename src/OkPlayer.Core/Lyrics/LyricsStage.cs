using System;

namespace OkPlayer.Core.Lyrics;

/// <summary>One line on Stage.</summary>
/// <param name="Seconds">Where a click leads. Null for a pause, which is not a line to go to.</param>
public sealed record StageLine(string Text, double? Seconds);

/// <summary>What Stage shows: the line being sung in the middle, and the one after it.</summary>
/// <param name="Next">Null after the last line.</param>
public sealed record LyricsStage(StageLine Current, StageLine? Next)
{
    private const double SmallestText = 14;

    public static LyricsStage At(LrcDocument sheet, int activeIndex)
        => new(activeIndex < 0 ? new StageLine("♪", null) : Line(sheet, activeIndex)!, Line(sheet, activeIndex + 1));

    private static StageLine? Line(LrcDocument sheet, int index)
    {
        if (index >= sheet.Lines.Count)
            return null;
        LrcLine line = sheet.Lines[index];
        return new StageLine(LyricsText.Of(line), LyricsText.IsPause(line) ? null : line.Time.TotalSeconds);
    }

    /// <summary>The size of the text of the current line in a player this large; the next line has 0.6 of it.</summary>
    public static double TextSize(double width, double height)
        => Math.Clamp(Math.Min(width / 18, height / 9), SmallestText, 96);

    /// <summary>The largest size up to <paramref name="wanted"/> at which a line fits: a long one wraps, and gets
    /// smaller only when that is not enough.</summary>
    /// <param name="heightAt">How high the wrapped line is at a size.</param>
    public static double Fit(double wanted, double room, Func<double, double> heightAt)
    {
        double size = Math.Max(SmallestText, wanted);
        while (size > SmallestText && heightAt(size) > room)
            size = Math.Max(SmallestText, size * 0.9);
        return size;
    }
}
