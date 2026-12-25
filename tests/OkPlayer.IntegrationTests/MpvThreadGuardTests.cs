using OkPlayer.Mpv;

namespace OkPlayer.IntegrationTests;

/// <summary>Real-libmpv tests of the render-thread deadlock guard contract (the open-time freeze in #33).
/// They load the actual engine, so they need libmpv-2.dll at runtime and are tagged Category=Integration —
/// the fast headless CI excludes them; they run locally and in a Windows job that has fetched the natives.
/// The guard is DEBUG-only, so the assertions that depend on it are compiled only in Debug.</summary>
[Trait("Category", "Integration")]
public class MpvThreadGuardTests
{
    [Fact]
    public void Initialize_LoadsTheRealEngine()
    {
        using var ctx = new MpvContext();
        ctx.Initialize(); // throws if libmpv-2.dll can't load or mpv_initialize fails
    }

#if DEBUG
    [Fact]
    public void BlockingCall_OnTheRenderThread_FailsFast()
    {
        using var ctx = new MpvContext();
        ctx.Initialize();
        ctx.MarkRenderThread();

        // The whole point of the guard: a synchronous (blocking) mpv call from the marked render/UI thread
        // — the exact shape that deadlocked against a busy core in #33 — throws immediately instead.
        Assert.Throws<InvalidOperationException>(() => ctx.Command("set", "volume", "50"));
        Assert.Throws<InvalidOperationException>(() => ctx.GetPropertyDouble("volume"));
        Assert.Throws<InvalidOperationException>(() => ctx.GetPropertyString("media-title"));
    }

    [Fact]
    public void AsyncPaths_OnTheRenderThread_StayAllowed()
    {
        using var ctx = new MpvContext();
        ctx.Initialize();
        ctx.MarkRenderThread();

        // The deadlock-free paths the app actually uses must NOT trip the guard.
        Assert.Null(Record.Exception(() =>
        {
            ctx.CommandAsync("seek", "0", "absolute");
            ctx.SetProperty("volume", 50.0);
            ctx.SetProperty("pause", true);
            ctx.Loadfile("does-not-exist.mkv");
        }));
    }
#endif

    [Fact]
    public void AudioDeviceList_IsReadableThroughFlatProperties()
    {
        using var ctx = new MpvContext();
        ctx.Initialize();

        // This is the exact read path PlayerViewModel.ReadAudioDevices uses to populate the output-device
        // switcher: the flat audio-device-list/count + per-index name/description sub-properties.
        long count = ctx.GetPropertyLong("audio-device-list/count") ?? -1;
        Assert.True(count >= 0, "audio-device-list/count should marshal as a readable long");
        for (long i = 0; i < count; i++)
        {
            string? name = ctx.GetPropertyString($"audio-device-list/{i}/name");
            Assert.False(string.IsNullOrEmpty(name), $"device {i} must expose a name (the id we set audio-device to)");
            _ = ctx.GetPropertyString($"audio-device-list/{i}/description"); // optional, must at least not throw
        }

        // The property the picker writes is always present (defaults to "auto") and round-trips.
        Assert.NotNull(ctx.GetPropertyString("audio-device"));
    }

    [Fact]
    public void VideoAdjustmentProperties_AreValidAndWritable()
    {
        using var ctx = new MpvContext();
        ctx.Initialize();

        // The Video surfaces write exactly these properties — assert the names are real and accept our
        // values against libmpv (a typo'd property name would otherwise fail silently in the async path).
        ctx.Command("set", "brightness", "20");
        ctx.Command("set", "contrast", "-15");
        ctx.Command("set", "saturation", "30");
        ctx.Command("set", "gamma", "-10");
        Assert.Equal(20.0, ctx.GetPropertyDouble("brightness"));
        Assert.Equal(-15.0, ctx.GetPropertyDouble("contrast"));
        Assert.Equal(30.0, ctx.GetPropertyDouble("saturation"));
        Assert.Equal(-10.0, ctx.GetPropertyDouble("gamma"));

        ctx.Command("set", "video-rotate", "90");
        Assert.Equal(90, ctx.GetPropertyLong("video-rotate"));

        ctx.Command("set", "panscan", "1.0");
        Assert.Equal(1.0, ctx.GetPropertyDouble("panscan"));

        ctx.Command("set", "video-aspect-override", "16:9");
        Assert.False(string.IsNullOrEmpty(ctx.GetPropertyString("video-aspect-override")));

        // Reset values the "Reset video" item sends — "no" restores mpv's automatic aspect handling.
        ctx.Command("set", "video-rotate", "0");
        ctx.Command("set", "panscan", "0.0");
        ctx.Command("set", "video-aspect-override", "no");
        ctx.Command("set", "brightness", "0");
        ctx.Command("set", "contrast", "0");
        ctx.Command("set", "saturation", "0");
        ctx.Command("set", "gamma", "0");
        Assert.Equal(0, ctx.GetPropertyLong("video-rotate"));
        Assert.Equal(0.0, ctx.GetPropertyDouble("panscan"));
        Assert.Equal(0.0, ctx.GetPropertyDouble("brightness"));
        Assert.Equal(0.0, ctx.GetPropertyDouble("contrast"));
        Assert.Equal(0.0, ctx.GetPropertyDouble("saturation"));
        Assert.Equal(0.0, ctx.GetPropertyDouble("gamma"));
    }

    [Fact]
    public void SubPosition_IsWritable_AndIsHowTheOscLiftWorks()
    {
        // PlayerViewModel.ApplySubtitlePosition drives the OSC-clearance lift (PRD P1-D9) through sub-pos, NOT
        // sub-margin-y: libass ignores sub-margin-y for ASS subtitles (sub-ass-override defaults to "scale"),
        // which is exactly why the earlier margin-based lift silently no-opped on ASS captions. sub-pos lifts
        // every subtitle kind. This asserts the property is real and round-trips against the actual engine;
        // SubtitleOscClearanceTests proves on rendered pixels that the lift actually clears the OSC.
        using var ctx = new MpvContext();
        ctx.Initialize();

        Assert.Equal(100.0, ctx.GetPropertyDouble("sub-pos")); // mpv default: bottom of the frame

        ctx.Command("set", "sub-pos", "84"); // 100 - OscSubtitleLift(16), the chrome-visible value
        Assert.Equal(84.0, ctx.GetPropertyDouble("sub-pos"));

        ctx.Command("set", "sub-pos", "100"); // chrome hidden: back to the configured base position
        Assert.Equal(100.0, ctx.GetPropertyDouble("sub-pos"));
    }

    [Fact]
    public void SecondarySubtitleProperties_AreValidAndWritable()
    {
        using var ctx = new MpvContext();
        ctx.Initialize();

        // The dual-subtitle picker writes secondary-sid; assert the name is real on the bundled engine and
        // round-trips (a typo'd async set is otherwise silent). "no" is always valid without a loaded file.
        Assert.Equal("no", ctx.GetPropertyString("secondary-sid")); // default: no second caption
        ctx.Command("set", "secondary-sid", "no");
        Assert.Equal("no", ctx.GetPropertyString("secondary-sid"));

        // The second caption renders at the top by default, so it never collides with the bottom OSC.
        Assert.Equal(0.0, ctx.GetPropertyDouble("secondary-sub-pos"));
    }

    [Fact]
    public void CallsAfterDispose_AreNoOps_NotCrashes()
    {
        var ctx = new MpvContext();
        ctx.Initialize();
        ctx.Dispose();

        // After teardown, reads/commands must short-circuit instead of passing a freed handle to libmpv
        // (the disposal race an off-thread device read or a late device-switch click could otherwise hit).
        Assert.Null(ctx.GetPropertyLong("audio-device-list/count"));
        Assert.Null(ctx.GetPropertyString("audio-device"));
        Assert.Null(ctx.GetPropertyDouble("volume"));
        Assert.Null(ctx.GetPropertyBool("pause"));
        Assert.Null(Record.Exception(() => ctx.SetProperty("audio-device", "auto")));
        Assert.Null(Record.Exception(() => ctx.CommandAsync("af", "remove", "@okpnorm")));
    }

    [Fact]
    public void Title_NamesThePlayer_AlsoAfterTheUsersConfig()
    {
        // The audio output hands the title to the system, whose mixer shows it. mpv's own default names the media.
        using (var plain = new MpvContext())
        {
            plain.Initialize();
            Assert.Contains("media-title", plain.GetPropertyString("title"));
        }
        using var ctx = new MpvContext();
        ctx.SetOption("title", "${media-title}"); // mpv.conf
        ctx.SetOption("title", "OK Player");
        ctx.Initialize();
        Assert.Equal("OK Player", ctx.GetPropertyString("title"));
        ctx.Command("set", "force-media-title", "A film"); // as for a YouTube video
        Assert.Equal("OK Player", ctx.GetPropertyString("title"));
    }

    [Fact]
    public void ACommand_DoesNotWaitForACallOnAnotherThread_AndDisposeDoes()
    {
        var ctx = new MpvContext();
        ctx.Initialize();
        using var inside = new System.Threading.ManualResetEventSlim();
        using var release = new System.Threading.ManualResetEventSlim();
        var soon = TimeSpan.FromSeconds(4);

        // Registering a protocol runs our code inside a counted call, which stands for a read that waits for the core.
        var call = System.Threading.Tasks.Task.Run(() => ctx.AddStreamProtocol((_, _) =>
        {
            inside.Set();
            return release.Wait(TimeSpan.FromSeconds(30));
        }));
        Assert.True(inside.Wait(soon));
        Assert.True(System.Threading.Tasks.Task.Run(() => ctx.CommandAsync("set", "volume", "50")).Wait(soon));

        var dispose = System.Threading.Tasks.Task.Run(ctx.Dispose);
        Assert.False(dispose.Wait(TimeSpan.FromMilliseconds(500)));
        release.Set();
        Assert.True(dispose.Wait(TimeSpan.FromSeconds(20)));
        Assert.True(call.Result);
    }

    [Fact]
    public void BlockingReads_FromOtherThreads_AreAllowed()
    {
        using var ctx = new MpvContext();
        ctx.Initialize();
        ctx.MarkRenderThread(); // marks THIS thread only

        // The event-pump and thumbnail engines read off the render thread; those must never be guarded.
        // Use a dedicated thread, not Task.Run: the threadpool can hand back the very thread that called
        // MarkRenderThread (xUnit itself runs on the pool), which would make this assertion flaky.
        Exception? captured = null;
        var reader = new System.Threading.Thread(() =>
        {
            try { ctx.GetPropertyDouble("volume"); }
            catch (Exception ex) { captured = ex; }
        });
        reader.Start();
        reader.Join();
        Assert.Null(captured);
    }
}
