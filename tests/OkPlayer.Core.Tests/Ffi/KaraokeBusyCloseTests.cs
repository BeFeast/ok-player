using OkPlayer.Mpv;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>By itself: it takes every thread that other tests would need.</summary>
[CollectionDefinition(nameof(KaraokeBusyCloseTests), DisableParallelization = true)]
public sealed class KaraokeByItself;

/// <summary>Closing the player during karaoke while everything else waits for something (#1671).</summary>
[Collection(nameof(KaraokeBusyCloseTests))]
public sealed class KaraokeBusyCloseTests : IDisposable
{
    private readonly MediaScratch _files = new();
    private readonly LoopbackServer _service;
    private readonly ManualResetEventSlim _speaks = new();
    private volatile string? _silentAbout;

    static KaraokeBusyCloseTests() => MpvContext.SetLibraryPath(LibmpvFactAttribute.Path);

    public KaraokeBusyCloseTests() => _service = new LoopbackServer(call =>
    {
        if (call.Target == _silentAbout)
            _speaks.Wait();
        return call.Target switch
        {
            "/jobs/upload" or "/jobs/7/status" =>
                HttpAnswer.Json("""{"id":7,"job_token":"tok","status":"separating","progress":40}"""),
            "/jobs/7/cancel" => HttpAnswer.Json("{}"),
            _ => HttpAnswer.Json("", 404),
        };
    });

    public void Dispose()
    {
        _speaks.Set();
        _service.Dispose();
        _files.Dispose();
    }

    private bool Saw(string target) => _service.Calls.Any(call => call.Target == target);

    /// <summary>A session whose song is at the service.</summary>
    private async Task<KaraokeSession> InWorkAsync()
    {
        _files.Write("song.mp3", "song");
        var karaoke = new KaraokeSession(_files.Path, _files.File("cache"), () => null, _ => { });
        karaoke.Attach(() => """[{"id":1,"type":"audio","selected":true}]""", _ => { });
        Assert.Null(await karaoke.SaveServiceAsync(_service.Address, "a-long-service-token-1234"));
        await karaoke.ObserveAsync(_files.File("song.mp3"), "Song", isPrivate: false);
        await karaoke.StartAsync();
        for (var start = DateTime.UtcNow; karaoke.View.State != KaraokeState.Processing; await Task.Delay(10))
            Assert.True(DateTime.UtcNow - start < TimeSpan.FromSeconds(40), $"No job: {karaoke.View}");
        return karaoke;
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)] // the player is about to be replaced by an update
    public async Task The_service_knows_also_when_every_shared_thread_is_taken(bool restarts)
    {
        using var karaoke = await InWorkAsync();
        using var free = new ManualResetEventSlim();
        // The pool gets one or two threads more in a second, so these last for longer than closing waits.
        Task[] taken = [.. Enumerable.Range(0, ThreadPool.ThreadCount + 200).Select(_ => Task.Run(() => free.Wait()))];
        try
        {
            if (restarts)
                karaoke.Stop();
            else
                karaoke.Dispose();

            Assert.True(Saw("/jobs/7/cancel"));
        }
        finally
        {
            free.Set();
            await Task.WhenAll(taken);
        }
    }

    /// <summary>It waits 5 s in the core and 6 s in all. The rest is for a slow machine.</summary>
    [Theory]
    [InlineData("/jobs/7/cancel")]
    [InlineData("/jobs/7/status")]
    public async Task A_service_that_is_silent_does_not_hold_up_closing(string about)
    {
        _silentAbout = about;
        using var karaoke = await InWorkAsync();
        if (about == "/jobs/7/status") // the question that is on its way when the player closes
            for (var start = DateTime.UtcNow; !Saw(about); await Task.Delay(10))
                Assert.True(DateTime.UtcNow - start < TimeSpan.FromSeconds(40), "No question.");

        var watch = System.Diagnostics.Stopwatch.StartNew();
        karaoke.Dispose();

        Assert.InRange(watch.Elapsed.TotalSeconds, 4, 9);
    }
}
