using System.Diagnostics;
using System.Runtime.CompilerServices;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>What a core with <c>live-mpv</c> allocates goes back to it, and callbacks are let go.</summary>
[Collection(MeasuresMemory.Name)]
public sealed class LiveMpvOwnershipTests : IDisposable
{
    // A leak of one a step is far above what the runtime's own memory comes and goes by.
    private static readonly string Long = new('a', 4 << 20);

    private readonly MediaScratch _media = new();

    public void Dispose() => _media.Dispose();

    // The requests are encoded once: garbage of this size would drown the measurement.
    [LiveMpvFact]
    public unsafe void Local_catalogs_are_returned()
    {
        OkpCore.EnsureLiveMpv();
        var directory = Utf8Text.EncodeAbsolutePath(Path.Combine(Path.GetTempPath(), Long), "directory");
        NativeMemory.AssertNoLeak(() =>
        {
            fixed (byte* text = directory)
            {
                using var catalog = LiveMpvMethods.okp_local_catalog_new(text);
                Assert.False(catalog.IsInvalid);
            }
        });
    }

    [LiveMpvFact]
    public unsafe void Subtitle_services_are_returned()
    {
        OkpCore.EnsureLiveMpv();
        var location = Utf8Text.Encode(Long, "location");
        NativeMemory.AssertNoLeak(() =>
        {
            fixed (byte* text = location)
            {
                using var services = LiveMpvMethods.okp_subtitle_services_for_stream(text);
                Assert.False(services.IsInvalid);
            }
        });
    }

    [LiveMpvFact]
    public void Cancel_tokens_are_returned()
    {
        OkpCore.EnsureLiveMpv();
        using var services = LiveMpvMethods.okp_subtitle_services_new();
        NativeMemory.AssertNoLeak(() =>
        {
            for (var i = 0; i < 40_000; i++)
                LiveMpvMethods.okp_subtitle_services_cancel_token(services).Dispose();
        });
    }

    [LiveMpvFact]
    public unsafe void Signed_updates_are_returned()
    {
        OkpCore.EnsureLiveMpv();
        var config = CoreJson.Encode(
            new SignedUpdateConfig(Long, "1.1",
                new SignedUpdateInstall("/a", "/", false, false, false, false), new SignedUpdatePreferences()),
            SignedUpdateJson.Default.SignedUpdateConfig, "config");
        NativeMemory.AssertNoLeak(() =>
        {
            fixed (byte* json = config)
            {
                using var updates = LiveMpvMethods.okp_zip_updates_new(json);
                Assert.False(updates.IsInvalid);
            }
        });
    }

    // An engine keeps threads, which are easier to count than its memory.
    [LiveMpvFact]
    public void Sessions_stop_their_engine() => AssertThreadsEnd(() => Start().Dispose());

    [LiveMpvFact]
    public void Music_players_stop_their_engine() => AssertThreadsEnd(() =>
        MusicPlayer.Open("okpjellyfin://00000000000000000000000000000002/Music.flac", 0, 1, silent: true).Dispose());

    [LiveMpvFact]
    public void A_disposed_session_lets_its_wakeup_go()
    {
        var target = Woken(replace: false);
        var replaced = Woken(replace: true);
        for (var i = 0; i < 5; i++)
        {
            GC.Collect();
            GC.WaitForPendingFinalizers();
        }
        Assert.False(target.IsAlive);
        Assert.False(replaced.IsAlive);
    }

    private Session Start() => new(SessionTests.Config(_media, new SessionOption("vo", "null")));

    [MethodImpl(MethodImplOptions.NoInlining)]
    private WeakReference Woken(bool replace)
    {
        var target = new Target();
        using var session = Start();
        session.SetWakeup(target.Wake);
        if (replace)
            session.SetWakeup(() => { });
        return new WeakReference(target);
    }

    private static void AssertThreadsEnd(Action step)
    {
        step();
        var before = Threads();
        for (var i = 0; i < 20; i++)
            step();
        // Every engine has several, so a leak would be far above the runtime's own coming and going.
        Eventually.True(() => Threads() < before + 10, "the engines' threads end");
    }

    private static int Threads()
    {
        using var process = Process.GetCurrentProcess();
        return process.Threads.Count;
    }

    private sealed class Target
    {
        private int _count;

        public void Wake() => Interlocked.Increment(ref _count);
    }
}
