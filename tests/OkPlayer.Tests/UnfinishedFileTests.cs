using System.Diagnostics;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>What a clip and a send to Scribe leave when the player closes in the middle of them (#1688). With the tests of the
/// programs of the player, which take every shared thread too.</summary>
[Collection(nameof(PlayerToolsTests))]
public sealed class UnfinishedFileTests : IDisposable
{
    private readonly string _folder = Directory.CreateTempSubdirectory("okplayer-unfinished-").FullName;
    private readonly CancellationTokenSource _cancel = new();
    private readonly UnfinishedFile _unfinished = new();

    public void Dispose()
    {
        _cancel.Dispose();
        Directory.Delete(_folder, recursive: true);
    }

    private string[] Left(string pattern) => Directory.GetFiles(_folder, pattern);

    /// <summary>Close the player, as its window does, while no other thread gets a turn.</summary>
    private async Task CloseAsync(Func<string[]> left, Task job)
    {
        for (var clock = Stopwatch.StartNew(); !left().Any(file => new FileInfo(file).Length > 0); await Task.Delay(10))
            Assert.True(clock.Elapsed < TimeSpan.FromSeconds(40), "It has not begun.");
        using var free = new ManualResetEventSlim();
        Task[] taken = [.. Enumerable.Range(0, ThreadPool.ThreadCount + 200).Select(_ => Task.Run(() => free.Wait()))];
        try
        {
            _cancel.Cancel();
            PlayerTools.EndAll();
            Assert.True(_unfinished.RemoveAtClose(TimeSpan.FromSeconds(5)));

            Assert.Empty(left());
        }
        finally
        {
            free.Set();
            await Task.WhenAll(taken);
        }
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => job.WaitAsync(TimeSpan.FromSeconds(40)));
        Assert.Empty(left());
    }

    // As ffmpeg: it writes, and ends only when it is called off.
    private static async Task WritesFor(string path, CancellationToken ct)
    {
        File.WriteAllText(path, "half"); // the thread that would end a write may be taken by then
        await Task.Delay(Timeout.Infinite, ct).ConfigureAwait(false);
    }

    [Fact]
    public async Task An_unfinished_clip_goes_as_the_player_closes_also_when_every_shared_thread_is_taken()
    {
        string source = Path.Combine(_folder, "film.mkv"), clip = Path.Combine(_folder, "clip.mp4");
        File.WriteAllText(source, "film");
        Task<ClipResult> job = Task.Run(() => ClipExportJob.RunAsync(
            new ClipRequest(source, 60, new ClipRange(10, 14), ClipFormat.Video, true, clip),
            (args, _, ct) => WritesFor(args[^1], ct), null, _cancel.Token, _unfinished));
        await CloseAsync(() => Left(".ok-player-clip-*"), job);
        Assert.Equal([source], Directory.GetFiles(_folder));
    }

    /// <summary>With the real one, which holds the file until Windows has ended it.</summary>
    [FfmpegFact]
    public async Task A_clip_that_ffmpeg_is_writing_goes_as_the_player_closes()
    {
        string film = Path.Combine(_folder, "film.mkv"), clip = Path.Combine(_folder, "clip.mp4");
        await FfmpegRunner.RunAsync(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=60:d=60",
            "-c:v", "libx264", "-preset", "ultrafast", film], _ => { }, CancellationToken.None);
        Task<ClipResult> job = Task.Run(() => ClipExportJob.RunAsync(
            new ClipRequest(film, 60, new ClipRange(0, 59), ClipFormat.Video, false, clip),
            FfmpegRunner.RunAsync, null, _cancel.Token, _unfinished));
        await CloseAsync(() => Left(".ok-player-clip-*"), job);
        Assert.Equal([film], Directory.GetFiles(_folder));
    }

    [Fact]
    public async Task The_audio_for_Scribe_goes_as_the_player_closes_also_when_every_shared_thread_is_taken()
    {
        using var client = new ScribeClient("https://scribe.example.invalid", "fixture", null, new FakeScribe(_ => FakeScribe.Json("{}")));
        var send = new ScribeSend(client, WritesFor, () => false);
        Task<ScribeJob> job = Task.Run(() => send.RunAsync(90, _folder, null, _cancel.Token, _unfinished));
        await CloseAsync(() => Left("okp-transcription-*"), job);
    }

    /// <summary>A program that has just been ended holds its file for a moment more. One that never lets go costs the limit.</summary>
    [Fact]
    public void It_tries_again_while_the_file_is_held_but_not_for_ever()
    {
        if (!OperatingSystem.IsWindows())
            return; // elsewhere a file that is open can be removed
        string path = Path.Combine(_folder, "held");
        _unfinished.Begins(path);
        using (File.Create(path))
            Assert.False(_unfinished.RemoveAtClose(TimeSpan.FromMilliseconds(200)));
        Assert.True(_unfinished.RemoveAtClose(TimeSpan.FromSeconds(5)));
        Assert.False(File.Exists(path));
    }

    [Fact]
    public void Nothing_begins_once_the_player_closes_and_nothing_to_remove_is_fine()
    {
        Assert.True(_unfinished.RemoveAtClose(TimeSpan.Zero));
        Assert.Throws<OperationCanceledException>(() => _unfinished.Begins(Path.Combine(_folder, "late")));
    }
}
