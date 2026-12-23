using OkPlayer.Core;

namespace OkPlayer.Tests;

public class ClipExportTests
{
    private const double Film = 600;

    [Theory]
    [InlineData(0, 10)]
    [InlineData(590, 600)]
    [InlineData(5, 6)]       // the shortest
    [InlineData(5, 305)]     // the longest
    [InlineData(1.1, 2.1)]   // one second that comes out a hair under it
    public void Accepts_a_range_inside_the_film(double start, double end)
        => Assert.Equal(new ClipRange(start, end), ClipExport.Check(start, end, Film).Range);

    [Theory]
    [InlineData(-1, 8, "after start")]
    [InlineData(8, 8, "after start")]
    [InlineData(9, 8, "after start")]
    [InlineData(double.NaN, 8, "after start")]
    [InlineData(1, double.NaN, "after start")]
    [InlineData(1, double.PositiveInfinity, "after start")]
    [InlineData(double.NegativeInfinity, 8, "after start")]
    [InlineData(5, 5.9, "at least 1 second")]
    [InlineData(5, 305.1, "5 minutes or less")]
    [InlineData(590, 600.1, "exceeds media duration (10:00)")]
    public void Refuses_a_range_with_a_reason(double start, double end, string reason)
    {
        ClipCheck check = ClipExport.Check(start, end, Film);
        Assert.Null(check.Range);
        Assert.Contains(reason, check.Problem);
    }

    [Theory]
    [InlineData(0)]
    [InlineData(-5)]
    [InlineData(double.NaN)]
    [InlineData(double.PositiveInfinity)]
    public void Refuses_an_unknown_duration(double duration)
    {
        Assert.Null(ClipExport.Check(0, 5, duration).Range);
        Assert.Contains("unknown duration", ClipExport.SourceProblem("film.mkv", duration, true));
    }

    [Fact]
    public void An_end_just_past_the_duration_is_the_end_of_the_film()
        => Assert.Equal(new ClipRange(590, 600), ClipExport.Check(590, 600.04, Film).Range);

    [Fact]
    public void Reads_typed_times()
        => Assert.Equal(new ClipRange(62.5, 90), ClipExport.CheckText(" 1:02.5", "90", Film).Range);

    [Theory]
    [InlineData("", "10", "start")]
    [InlineData("NaN", "10", "start")]
    [InlineData("-1", "10", "start")]
    [InlineData("1", "ten", "end")]
    [InlineData("1", "Infinity", "end")]
    [InlineData("1", "1:2:3:4", "end")]
    public void Refuses_text_that_is_not_a_time(string start, string end, string field)
    {
        ClipCheck check = ClipExport.CheckText(start, end, Film);
        Assert.Null(check.Range);
        Assert.Equal($"Enter a valid {field} time", check.Problem);
    }

    [Theory]
    [InlineData("https://example.com/film.mp4")]
    [InlineData("rtsp://camera/1")]
    [InlineData("smb://host/share/film.mkv")]
    [InlineData("file:///C:/film.mkv")]
    public void Refuses_a_stream_address(string url)
    {
        Assert.False(ClipExport.IsLocalFile(url));
        Assert.Contains("Network streams", ClipExport.SourceProblem(url, Film, true));
    }

    [Theory]
    [InlineData(@"C:\Films\film.mkv")]
    [InlineData(@"\\server\share\film.mkv")]
    public void Takes_a_local_file(string path)
    {
        Assert.Null(ClipExport.SourceProblem(path, Film, true));
        Assert.Contains("FFmpeg", ClipExport.SourceProblem(path, Film, false));
        Assert.Contains("shorter", ClipExport.SourceProblem(path, 0.5, true));
    }

    [Fact]
    public void Asks_for_media_when_there_is_none()
        => Assert.Contains("Open a local media file", ClipExport.SourceProblem(null, Film, true));

    [Theory]
    [InlineData(20.0, 45.0, 20, 45)]
    [InlineData(45.0, 20.0, 20, 45)]    // mpv loops points set in either order
    [InlineData(20.0, null, 20, 30)]
    [InlineData(595.0, null, 595, 600)]
    [InlineData(600.0, null, 599, 600)] // a point at the very end still gives a valid clip
    [InlineData(null, 45.0, 35, 45)]
    [InlineData(null, 4.0, 0, 4)]
    [InlineData(null, null, 100, 110)]  // from the playhead
    public void Offers_the_loop_or_ten_seconds(double? a, double? b, double start, double end)
        => Assert.Equal(new ClipRange(start, end), ClipExport.DefaultRange(a, b, 100, Film));

    [Theory]
    [InlineData(0, "00:00")]
    [InlineData(double.NaN, "00:00")]
    [InlineData(65, "01:05")]
    [InlineData(3725.25, "01:02:05.25")]
    [InlineData(1.9999999, "00:02")]
    [InlineData(12.345678, "00:12.345678")]
    public void Formats_times_for_the_fields(double seconds, string text)
    {
        Assert.Equal(text, ClipExport.FormatTime(seconds));
        if (double.IsFinite(seconds))
            Assert.Equal(seconds, TimeCode.Parse(text)!.Value, 6);
    }

    [Theory]
    [InlineData(3, "3.0 s")]
    [InlineData(65, "1m 05s")]
    public void Formats_a_length(double seconds, string text) => Assert.Equal(text, ClipExport.FormatDuration(seconds));

    [Theory]
    [InlineData("Demo", "Demo 00-02 to 00-05.gif")]
    [InlineData("  What: a / \"film\"?  ", "What a film 00-02 to 00-05.gif")]
    [InlineData("...", "clip 00-02 to 00-05.gif")]
    [InlineData("", "clip 00-02 to 00-05.gif")]
    public void Suggests_a_safe_file_name(string title, string name)
        => Assert.Equal(name, ClipExport.SuggestedName(title, new ClipRange(2.7, 5), ClipFormat.Gif));

    [Fact]
    public void A_long_title_is_cut_between_characters()
        => Assert.Equal(string.Concat(Enumerable.Repeat("🎬", 80)) + " 00-02 to 01-00-00.mp4",
            ClipExport.SuggestedName(string.Concat(Enumerable.Repeat("🎬", 90)), new ClipRange(2, 3600), ClipFormat.Video));

    [Fact]
    public void Video_arguments_seek_encode_and_keep_picture_and_sound()
    {
        const string source = @"C:\My films\a ""b"" & 100%.mkv", output = @"C:\out dir\x.mp4";
        IReadOnlyList<string> args = ClipExport.EncodeArguments(source, new ClipRange(1.5, 63.75), ClipFormat.Video, true, output);

        Assert.Equal(source, After(args, "-i")); // one untouched argument, whatever it contains
        Assert.Equal(output, args[^1]);
        Assert.Equal("1.500", After(args, "-ss"));
        Assert.Equal("62.250", After(args, "-t"));
        Assert.Equal("file", After(args, "-protocol_whitelist"));
        // These act on the input only when they stand before it.
        Assert.True(At(args, "-ss") < At(args, "-i") && At(args, "-protocol_whitelist") < At(args, "-i"));
        Assert.True(At(args, "-t") > At(args, "-i"));
        Assert.Equal(["0:V:0?", "0:a:0?"], AllAfter(args, "-map"));
        Assert.Equal("libx264", After(args, "-c:v"));
        Assert.Equal("aac", After(args, "-c:a"));
        Assert.Equal("-1", After(args, "-map_metadata"));
        Assert.Equal("-1", After(args, "-map_chapters"));
        Assert.Equal("mp4", After(args, "-f"));
        Assert.DoesNotContain("-an", args);
        Assert.Contains("-nostdin", args);
    }

    [Fact]
    public void Muted_video_has_no_sound()
    {
        IReadOnlyList<string> args = ClipExport.EncodeArguments("a", new ClipRange(0, 5), ClipFormat.Video, false, "b");
        Assert.Equal(["0:V:0"], AllAfter(args, "-map"));
        Assert.Contains("-an", args);
        Assert.DoesNotContain("-c:a", args);
    }

    [Fact]
    public void Gif_arguments_make_a_looping_picture()
    {
        IReadOnlyList<string> args = ClipExport.EncodeArguments("a", new ClipRange(0, 5), ClipFormat.Gif, true, "b");
        Assert.Equal(["0:V:0"], AllAfter(args, "-map"));
        Assert.Contains("palettegen", After(args, "-vf"));
        Assert.Equal("0", After(args, "-loop"));
        Assert.Equal("gif", After(args, "-f"));
        Assert.Contains("-an", args);
    }

    [Fact]
    public void Arguments_do_not_depend_on_the_language_of_Windows()
    {
        var before = System.Globalization.CultureInfo.CurrentCulture;
        try
        {
            var comma = (System.Globalization.CultureInfo)System.Globalization.CultureInfo.InvariantCulture.Clone();
            comma.NumberFormat.NumberDecimalSeparator = ",";
            System.Globalization.CultureInfo.CurrentCulture = comma;
            IReadOnlyList<string> args = ClipExport.EncodeArguments("a", new ClipRange(1.25, 3.5), ClipFormat.Video, true, "b");
            Assert.Equal("1.250", After(args, "-ss"));
            Assert.Equal("2.250", After(args, "-t"));
            Assert.Equal("00:01.25", ClipExport.FormatTime(1.25));
        }
        finally { System.Globalization.CultureInfo.CurrentCulture = before; }
    }

    [Theory]
    [InlineData("out_time_us=1500000", 1.5)]
    [InlineData("out_time_us=0", 0.0)]
    [InlineData("out_time_us=N/A", null)]
    [InlineData("out_time_us=-9223372036854775807", null)]
    [InlineData("frame=12", null)]
    [InlineData("progress=end", null)]
    public void Reads_progress_lines(string line, double? seconds) => Assert.Equal(seconds, ClipExport.ProgressSeconds(line));

    [Theory]
    [InlineData(2, 2.4, true)]
    [InlineData(2, 2.6, false)]
    [InlineData(2, 1.4, false)]
    [InlineData(100, 101.4, true)]
    [InlineData(100, 98, false)]
    [InlineData(1, 0, false)]
    public void Compares_the_real_length_with_the_requested_one(double requested, double actual, bool expected)
        => Assert.Equal(expected, ClipExport.IsExpectedDuration(requested, actual));

    private static int At(IReadOnlyList<string> args, string option) => args.ToList().IndexOf(option);
    private static string After(IReadOnlyList<string> args, string option) => args[At(args, option) + 1];
    private static IEnumerable<string> AllAfter(IReadOnlyList<string> args, string option)
        => args.Zip(args.Skip(1)).Where(pair => pair.First == option).Select(pair => pair.Second);
}
