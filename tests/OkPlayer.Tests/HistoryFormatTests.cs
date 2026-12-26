using System.Globalization;
using OkPlayer.App.Services;

namespace OkPlayer.Tests;

public class HistoryFormatTests
{
    private static readonly DateTime Now = new(2026, 6, 26, 12, 0, 0, DateTimeKind.Local);

    private const string Film = @"C:\media\film.mkv";

    // ---- DeriveState ----

    [Fact]
    public void DeriveState_Finished_IsAChipWithNoLabel()
    {
        var s = HistoryFormat.DeriveState(Film, position: 0, duration: 600, finished: true);
        Assert.Equal(HistoryStateKind.Finished, s.Kind);
        Assert.Equal("", s.Label);
    }

    [Fact]
    public void DeriveState_PastFivePercent_ShowsTimeLeft_CeilingMinutes()
    {
        // 6840/7920 watched -> 18 minutes remain (1080s, ceil to 18m).
        var s = HistoryFormat.DeriveState(Film, position: 6840, duration: 7920, finished: false);
        Assert.Equal(HistoryStateKind.Progress, s.Kind);
        Assert.Equal("18m left", s.Label);
    }

    [Fact]
    public void DeriveState_UnderFivePercent_ShowsBarelyStartedHint()
    {
        // 120/3240 = 3.7% -> "2m in · 4%" (matches the design's interview record).
        var s = HistoryFormat.DeriveState(Film, position: 120, duration: 3240, finished: false);
        Assert.Equal(HistoryStateKind.Barely, s.Kind);
        Assert.Equal("2m in · 4%", s.Label);
    }

    [Fact]
    public void DeriveState_ExactlyFivePercent_IsBarely_AsTheFileOpensFromTheStart()
    {
        var s = HistoryFormat.DeriveState(Film, position: 50, duration: 1000, finished: false);
        Assert.Equal(HistoryStateKind.Barely, s.Kind);
        Assert.Equal("1m in · 5%", s.Label);
        s = HistoryFormat.DeriveState(Film, position: 50.5, duration: 1000, finished: false);
        Assert.Equal(HistoryStateKind.Progress, s.Kind);
        Assert.Equal("16m left", s.Label); // ceil(949.5/60) = 16
    }

    [Fact]
    public void DeriveState_NearlyDone_ClampsTimeLeftToOneMinute()
    {
        var s = HistoryFormat.DeriveState(Film, position: 595, duration: 600, finished: false);
        Assert.Equal("1m left", s.Label);
    }

    [Theory]
    [InlineData(600, 125, "8m left")]     // 7:55
    [InlineData(600, 120, "8m left")]
    [InlineData(600, 595, "1m left")]
    [InlineData(3600, 200, "57m left")]
    public void Home_AndHistory_SayTheSameTimeLeft(double duration, double position, string expected)
    {
        Assert.Equal(expected, HistoryFormat.TimeLeft(duration - position));
        Assert.Equal(expected, HistoryFormat.DeriveState("film.mkv", position, duration, finished: false).Label);
    }

    [Theory]
    [InlineData(6720, "1h 52m left")]
    [InlineData(7199, "2h 0m left")] // not "1h 60m"
    [InlineData(-5, "1m left")]
    public void TimeLeft_OnHome_NamesTheHours(double seconds, string expected) =>
        Assert.Equal(expected, HistoryFormat.TimeLeft(seconds));

    [Fact]
    public void DeriveState_ZeroDuration_IsBarely_WithClampedMinute()
    {
        var s = HistoryFormat.DeriveState(Film, position: 0, duration: 0, finished: false);
        Assert.Equal(HistoryStateKind.Barely, s.Kind);
        Assert.Equal("1m in · 0%", s.Label);
    }

    [Theory]
    [InlineData(-1)]
    [InlineData(double.NaN)]
    [InlineData(double.PositiveInfinity)]
    public void DeriveState_WithoutALength_CountsNothingDown(double duration)
    {
        var s = HistoryFormat.DeriveState(Film, position: 3600, duration, finished: false);
        Assert.Equal((HistoryStateKind.Barely, 0d), (s.Kind, s.Percent));
    }

    // ---- HasCardBadge ----

    [Theory]
    [InlineData(null)]
    [InlineData(0d)]
    [InlineData(-1d)]
    [InlineData(double.NaN)]
    [InlineData(double.PositiveInfinity)]
    public void ACard_WithoutALength_HasNoBadge_UnlessItIsFinishedOrGone(double? duration)
    {
        Assert.False(HistoryFormat.HasCardBadge(HistoryStateKind.Barely, duration, available: true));
        Assert.True(HistoryFormat.HasCardBadge(HistoryStateKind.Finished, duration, available: true));
        Assert.True(HistoryFormat.HasCardBadge(HistoryStateKind.Barely, duration, available: false));
    }

    [Theory]
    [InlineData(HistoryStateKind.Finished)]
    [InlineData(HistoryStateKind.Progress)]
    [InlineData(HistoryStateKind.Barely)]
    public void ACard_WithALength_KeepsItsBadge(HistoryStateKind kind)
        => Assert.True(HistoryFormat.HasCardBadge(kind, 600, available: true));

    // ---- BucketFor ----

    [Theory]
    [InlineData(2026, 6, 26, HistoryBucket.Today)]       // same day
    [InlineData(2026, 6, 25, HistoryBucket.Yesterday)]   // 1 day
    [InlineData(2026, 6, 24, HistoryBucket.EarlierThisWeek)] // 2 days
    [InlineData(2026, 6, 20, HistoryBucket.EarlierThisWeek)] // 6 days
    [InlineData(2026, 6, 19, HistoryBucket.Earlier)]     // 7 days
    [InlineData(2026, 5, 1, HistoryBucket.Earlier)]      // long ago
    public void BucketFor_GroupsByDaysAgo(int y, int m, int d, HistoryBucket expected)
    {
        var when = new DateTime(y, m, d, 8, 0, 0, DateTimeKind.Local);
        Assert.Equal(expected, HistoryFormat.BucketFor(when, Now));
    }

    [Fact]
    public void BucketFor_FutureTimestamp_FoldsIntoToday()
    {
        var future = new DateTime(2026, 6, 27, 8, 0, 0, DateTimeKind.Local); // clock skew
        Assert.Equal(HistoryBucket.Today, HistoryFormat.BucketFor(future, Now));
    }

    [Theory]
    [InlineData(HistoryBucket.Today, "TODAY")]
    [InlineData(HistoryBucket.Yesterday, "YESTERDAY")]
    [InlineData(HistoryBucket.EarlierThisWeek, "EARLIER THIS WEEK")]
    [InlineData(HistoryBucket.Earlier, "EARLIER")]
    public void BucketHeader_MatchesDesignTable(HistoryBucket bucket, string header)
        => Assert.Equal(header, HistoryFormat.BucketHeader(bucket));

    // ---- WhenLabel ----

    [Fact]
    public void WhenLabel_Today_IsTodayPlus24HourClock()
        => Assert.Equal("Today 21:14",
            HistoryFormat.WhenLabel(new DateTime(2026, 6, 26, 21, 14, 0, DateTimeKind.Local), Now));

    [Fact]
    public void WhenLabel_Yesterday_IsAbbreviated()
        => Assert.Equal("Yest. 16:40",
            HistoryFormat.WhenLabel(new DateTime(2026, 6, 25, 16, 40, 0, DateTimeKind.Local), Now));

    [Fact]
    public void WhenLabel_WeekBucket_IsInvariantWeekdayAndTime()
    {
        var when = new DateTime(2026, 6, 23, 21, 48, 0, DateTimeKind.Local); // 3 days back
        string abbr = CultureInfo.InvariantCulture.DateTimeFormat.GetAbbreviatedDayName(when.DayOfWeek);
        Assert.Equal($"{abbr} 21:48", HistoryFormat.WhenLabel(when, Now));
    }

    [Fact]
    public void WhenLabel_Earlier_IsDayAndInvariantMonth()
        => Assert.Equal("12 Jun",
            HistoryFormat.WhenLabel(new DateTime(2026, 6, 12, 9, 0, 0, DateTimeKind.Local), Now));

    // ---- FolderLabel ----

    [Theory]
    [InlineData(@"D:\Movies\2024\Dune Part Two\Dune.2160p.mkv", "2024 › Dune Part Two")]
    [InlineData(@"E:\Footage\June\interview-raw-take3.mov", "Footage › June")]
    [InlineData(@"C:\Movies\film.mkv", "Movies")]
    [InlineData(@"C:\film.mkv", "C:")] // drive-root file: fall back to the drive
    [InlineData("D:/a/b/c/clip.mp4", "b › c")] // forward slashes
    [InlineData("", "")]
    [InlineData("https://www.youtube.com/watch?v=abcdefghijk", "YouTube")]
    public void FolderLabel_ShowsLastTwoSegments(string path, string expected)
        => Assert.Equal(expected, HistoryFormat.FolderLabel(path));
}
