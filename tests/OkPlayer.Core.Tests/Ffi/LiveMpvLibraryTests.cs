using System.Reflection;
using System.Runtime.InteropServices;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>The bindings work with both builds of the core, and know which one they have.</summary>
public class LiveMpvLibraryTests
{
    [Fact]
    public void The_core_has_every_live_mpv_function_or_none()
    {
        var library = OkpCore.Load(Path.Combine(AppContext.BaseDirectory, OkpCore.LibraryFileName), OkpCore.ExpectedAbiVersion);
        try
        {
            var names = typeof(LiveMpvMethods).GetMethods(BindingFlags.Static | BindingFlags.NonPublic)
                .Select(method => method.Name).Where(name => name.StartsWith("okp_")).ToList();
            var expected = OkpCore.HasLiveMpv;

            Assert.Equal(48, names.Count);
            Assert.All(names, name => Assert.True(NativeLibrary.TryGetExport(library, name, out _) == expected, name));
        }
        finally
        {
            NativeLibrary.Free(library);
        }
    }

    [DefaultCoreFact]
    public void Without_live_mpv_every_entry_point_says_so()
    {
        Assert.False(OkpCore.HasLiveMpv);
        var root = Path.GetTempPath();
        var offer = new SignedUpdateInstall(root, root, true, true, false, true);
        Action[] calls =
        [
            OkpCore.EnsureLiveMpv,
            () => new Session(new SessionConfig(new SessionApp("a", SessionPlatform.Linux), root, root, root)),
            () => MusicPlayer.Open("a", 0, 1),
            () => new LocalCatalog(root),
            () => LocalCatalog.IsEpisode("a"),
            () => HistoryPosters.IsYouTubeVideoPage("a"),
            () => HistoryPosters.IsPublicVideoTitle("a"),
            () => HistoryPosters.Key("a"),
            () => HistoryPosters.UrlPath("a"),
            () => HistoryPosters.UrlPaths("a"),
            () => HistoryPosters.Decode("a"),
            () => HistoryPosters.FrameAt("a", 0),
            () => new SubtitleServices(),
            () => SubtitleServices.ForStream("a"),
            () => SceneContext.Read(Path.Combine(root, "a.srt"), 1),
            () => VisualSearch.FrameTimes(1, false),
            () => VisualSearch.Find("a", 1, []),
            () => VisualSearch.FindSimilar(1, []),
            () => new SignedUpdates(new SignedUpdateConfig("1", "1.1", offer, new SignedUpdatePreferences())),
            () => VolumeEntry.Sanitize("1"),
            () => VolumeEntry.Level("1"),
        ];

        Assert.All(calls, call =>
        {
            var failure = Assert.Throws<OkpCoreException>(call);
            Assert.Equal(OkpCoreFailure.LiveMpvMissing, failure.Failure);
            Assert.Contains("live-mpv", failure.Message);
        });
        // The rest of the core goes on working.
        Assert.True(UpdatePolicy.CheckInterval > TimeSpan.Zero);
    }

    [LiveMpvFact]
    public void With_live_mpv_the_core_says_so()
    {
        Assert.True(OkpCore.HasLiveMpv);
        OkpCore.EnsureLiveMpv();
    }
}
