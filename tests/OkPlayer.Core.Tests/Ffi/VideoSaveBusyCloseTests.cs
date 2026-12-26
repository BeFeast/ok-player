using System.Diagnostics;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Closing the player during Save Video while everything else waits for something. With the one for karaoke, which
/// takes every shared thread too.</summary>
[Collection(nameof(KaraokeBusyCloseTests))]
public sealed class VideoSaveBusyCloseTests : IDisposable
{
    // Stands in for yt-dlp: it answers the question about the video, and then its download never ends.
    private const string Endless = """
        #!/bin/sh
        case " $* " in *" --dump-single-json "*)
          echo '{"_type":"video","id":"dQw4w9WgXcQ","is_live":false}'; exit 0 ;; esac
        while [ $# -gt 0 ]; do [ "$1" = --paths ] && stage="$2"; shift; done
        printf part > "$stage/media.mkv.part"
        exec sleep 600

        """;

    private readonly string _data = Directory.CreateTempSubdirectory("okp-save-data-").FullName;
    private readonly string _videos = Directory.CreateTempSubdirectory("okp-save-videos-").FullName;

    public void Dispose()
    {
        TestFolder.Delete(_data);
        TestFolder.Delete(_videos);
    }

    [UnixTheory]
    [InlineData(false)]
    [InlineData(true)] // the player is about to be replaced by an update
    public async Task The_unfinished_file_goes_also_when_every_shared_thread_is_taken(bool restarts)
    {
        string tool = Path.Combine(_data, "yt-dlp");
        File.WriteAllText(tool, Endless.ReplaceLineEndings("\n"));
        if (!OperatingSystem.IsWindows())
            File.SetUnixFileMode(tool, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
        using var save = new VideoSave(_data, () => new SaveTools(tool, null, "/player/ffmpeg"), () => false, _ => { });
        Task run = save.RunAsync(
            new VideoToSave("https://www.youtube.com/watch?v=dQw4w9WgXcQ", "Film", Live: false),
            (_, _, _) => Path.Combine(_videos, "film.mkv"));
        for (var clock = Stopwatch.StartNew();
            !Directory.EnumerateFiles(_videos, "media.mkv.part", SearchOption.AllDirectories).Any(); await Task.Delay(10))
            Assert.True(clock.Elapsed < TimeSpan.FromSeconds(40), "The download has not started.");

        using var free = new ManualResetEventSlim();
        // The pool gets one or two threads more in a second, so these last for longer than closing waits.
        Task[] taken = [.. Enumerable.Range(0, ThreadPool.ThreadCount + 200).Select(_ => Task.Run(() => free.Wait()))];
        try
        {
            if (restarts)
                save.Stop();
            else
                save.Dispose();

            Assert.Empty(Directory.GetFileSystemEntries(_videos));
        }
        finally
        {
            free.Set();
            await Task.WhenAll(taken);
        }
        await run.WaitAsync(TimeSpan.FromSeconds(40));
    }
}
