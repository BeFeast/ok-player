using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>What the export leaves on the disk, with a stand-in for ffmpeg.</summary>
public sealed class ClipExportJobTests : IDisposable
{
    private readonly string _dir = Directory.CreateTempSubdirectory("okp-clip-").FullName;
    private readonly List<ClipProgress> _progress = [];
    private readonly CancellationTokenSource _cancel = new();
    private int _runs;

    private string Source => Path.Combine(_dir, "film.mkv");
    private string Clip => Path.Combine(_dir, "clip.mp4");

    public ClipExportJobTests() => File.WriteAllText(Source, "film");

    public void Dispose()
    {
        _cancel.Dispose();
        Directory.Delete(_dir, recursive: true);
    }

    private Task<ClipResult> Run(FfmpegRun ffmpeg, string? source = null, string? destination = null, ClipRange? range = null)
        => ClipExportJob.RunAsync(
            new ClipRequest(source ?? Source, 60, range ?? new ClipRange(10, 14), ClipFormat.Video, true, destination ?? Clip),
            (args, output, ct) => { _runs++; return ffmpeg(args, output, ct); },
            new Reports(_progress), _cancel.Token);

    /// <summary>Encodes "clip" into the output and then reports <paramref name="length"/> seconds for it.</summary>
    private static FfmpegRun Encoder(double length = 4, Action<string>? afterEncoding = null) => (args, output, _) =>
    {
        if (args[^1] != "-")
        {
            output("out_time_us=1000000");
            output("out_time_us=1000001"); // the same percent
            output("progress=continue");
            output("out_time_us=9000000");
            File.WriteAllText(args[^1], "clip");
            afterEncoding?.Invoke(args[^1]);
        }
        else
        {
            output(FormattableString.Invariant($"out_time_us={length * 1_000_000:0}"));
            output("progress=end");
        }
        return Task.CompletedTask;
    };

    private void AssertOnly(params string[] files)
        => Assert.Equal(files.Order(), Directory.GetFiles(_dir).Select(Path.GetFileName).Order());

    [Fact]
    public async Task The_clip_appears_only_when_it_is_complete()
    {
        string? staging = null;
        ClipResult result = await Run(Encoder(afterEncoding: path =>
        {
            staging = path;
            Assert.False(File.Exists(Clip));
        }));

        Assert.Equal(new ClipResult(Clip, 4), result);
        Assert.Equal("clip", File.ReadAllText(Clip));
        Assert.Equal(_dir, Path.GetDirectoryName(staging)); // the same volume, so the rename is one step
        Assert.EndsWith(".partial.mp4", staging);
        AssertOnly("film.mkv", "clip.mp4");
        Assert.Equal(
            [new ClipProgress(0.25, false), new ClipProgress(0.98, false), new ClipProgress(0.98, true)], _progress);
    }

    [Fact]
    public async Task A_failed_encode_leaves_nothing()
    {
        var error = await Assert.ThrowsAsync<ClipExportException>(() => Run((args, _, _) =>
        {
            File.WriteAllText(args[^1], "half");
            throw new FfmpegException("ffmpeg exited 1. No space left on device");
        }));
        Assert.Contains("No space left", error.Message);
        AssertOnly("film.mkv");
    }

    [Fact]
    public async Task Cancelling_leaves_nothing()
    {
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => Run((args, _, ct) =>
        {
            File.WriteAllText(args[^1], "half");
            _cancel.Cancel();
            return Task.FromCanceled(ct);
        }));
        AssertOnly("film.mkv");
    }

    [Theory]
    [InlineData(1)] // ffmpeg ended before it noticed the cancellation
    [InlineData(2)] // the same while the clip was being checked
    public async Task A_cancelled_export_is_not_saved_even_when_ffmpeg_finished(int cancelInRun)
    {
        FfmpegRun encoder = Encoder();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => Run(async (args, output, ct) =>
        {
            await encoder(args, output, ct);
            if (_runs == cancelInRun)
                _cancel.Cancel();
        }));
        Assert.Equal(cancelInRun, _runs);
        AssertOnly("film.mkv");
    }

    [Theory]
    [InlineData(0)]
    [InlineData(1.5)]
    [InlineData(9)]
    public async Task A_clip_of_the_wrong_length_is_not_saved(double length)
    {
        var error = await Assert.ThrowsAsync<ClipExportException>(() => Run(Encoder(length)));
        Assert.Contains("instead of 4.00 s", error.Message);
        AssertOnly("film.mkv");
    }

    [Fact]
    public async Task An_existing_file_is_refused_before_encoding()
    {
        File.WriteAllText(Clip, "precious");
        await Assert.ThrowsAsync<ClipExportException>(() => Run(Encoder()));
        Assert.Equal(0, _runs);
        Assert.Equal("precious", File.ReadAllText(Clip));
        AssertOnly("film.mkv", "clip.mp4");
    }

    [Fact]
    public async Task A_file_that_appears_meanwhile_is_kept()
    {
        var error = await Assert.ThrowsAsync<ClipExportException>(
            () => Run(Encoder(afterEncoding: _ => File.WriteAllText(Clip, "precious"))));
        Assert.Contains("already exists", error.Message);
        Assert.Equal("precious", File.ReadAllText(Clip));
        AssertOnly("film.mkv", "clip.mp4");
    }

    [Fact]
    public async Task A_partial_file_held_for_a_moment_is_still_deleted()
    {
        await Assert.ThrowsAsync<ClipExportException>(() => Run((args, _, _) =>
        {
            var held = new FileStream(args[^1], FileMode.Open, FileAccess.Read, FileShare.None);
            if (!OperatingSystem.IsWindows()) // where an open file can be deleted, unless its folder may not be changed
                File.SetUnixFileMode(_dir, UnixFileMode.UserRead | UnixFileMode.UserExecute);
            _ = Task.Factory.StartNew(() => // on a thread of its own, as in BriefLock
            {
                Thread.Sleep(300);
                held.Dispose();
                if (!OperatingSystem.IsWindows())
                    File.SetUnixFileMode(_dir, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
            }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
            throw new FfmpegException("failed");
        }));
        AssertOnly("film.mkv");
    }

    [Theory]
    [InlineData("film.mkv", ".mp4")]          // another container than the clip has
    [InlineData("no-such-folder/clip.mp4", "folder")]
    public async Task An_unusable_destination_is_refused(string name, string reason)
    {
        var error = await Assert.ThrowsAsync<ClipExportException>(() => Run(Encoder(), destination: Path.Combine(_dir, name)));
        Assert.Contains(reason, error.Message);
        Assert.Equal(0, _runs);
        Assert.Equal("film", File.ReadAllText(Source));
    }

    [Fact]
    public async Task The_source_cannot_be_the_destination()
    {
        string film = Path.Combine(_dir, "film.mp4");
        File.WriteAllText(film, "film");
        var error = await Assert.ThrowsAsync<ClipExportException>(() => Run(Encoder(), source: film, destination: film));
        Assert.Contains("cut from", error.Message);
        Assert.Equal("film", File.ReadAllText(film));
    }

    [Fact]
    public async Task Checks_the_source_and_the_range_itself()
    {
        await Assert.ThrowsAsync<ClipExportException>(() => Run(Encoder(), source: "https://example.com/film.mp4"));
        await Assert.ThrowsAsync<ClipExportException>(() => Run(Encoder(), source: Path.Combine(_dir, "gone.mkv")));
        await Assert.ThrowsAsync<ClipExportException>(() => Run(Encoder(), range: new ClipRange(50, 70)));
        await Assert.ThrowsAsync<ClipExportException>(() => Run(Encoder(), range: new ClipRange(double.NaN, 20)));
        Assert.Equal(0, _runs);
        AssertOnly("film.mkv");
    }

    private sealed class Reports(List<ClipProgress> list) : IProgress<ClipProgress>
    {
        public void Report(ClipProgress value) => list.Add(value);
    }
}
