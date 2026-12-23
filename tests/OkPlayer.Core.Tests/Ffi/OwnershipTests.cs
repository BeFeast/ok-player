using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>What the core allocates goes back to it.</summary>
[Collection(MeasuresMemory.Name)]
public class OwnershipTests
{
    [Fact]
    public void Disposing_returns_the_memory_to_the_core()
    {
        var path = new string('a', 1 << 20);

        NativeMemory.AssertNoLeak(() =>
        {
            using var machine = new PlayerMachine();
            Assert.Equal(CommandOutcomeKind.Accepted, machine.OpenFile(path).Kind);
        });
    }

    [Fact]
    public unsafe void Replies_are_returned_to_the_core()
    {
        OkpCore.EnsureLoaded();
        var id = new string('a', 1 << 20);
        var request = Utf8Text.Encode(
            $$"""{"libraries":[{"id":"{{id}}","title":""}],"favorites":[],"query":""}""", "request");

        NativeMemory.AssertNoLeak(() =>
        {
            fixed (byte* json = request)
            {
                using var reply = NativeMethods.okp_library_navigation(json);
                Assert.False(reply.IsInvalid);
            }
        });
    }

    // The core allocates little for the ones below, so a step makes many.
    [Fact]
    public unsafe void Feedback_replies_are_returned_to_the_core()
    {
        OkpCore.EnsureLoaded();
        NativeMemory.AssertNoLeak(() =>
        {
            for (var i = 0; i < 40_000; i++)
                NativeMethods.okp_feedback_form(null, 0).Dispose(); // An error message.
        });
    }

    [Fact]
    public void Jellyfin_clients_are_returned_to_the_core()
    {
        OkpCore.EnsureLoaded();
        NativeMemory.AssertNoLeak(() =>
        {
            for (var i = 0; i < 2_000; i++)
                NativeMethods.okp_jellyfin_new().Dispose();
        });
    }

    [Fact]
    public void Playlist_previews_are_returned_to_the_core()
    {
        OkpCore.EnsureLoaded();
        NativeMemory.AssertNoLeak(() =>
        {
            for (var i = 0; i < 30_000; i++)
                NativeMethods.okp_playlist_preview_new().Dispose();
        });
    }
}
