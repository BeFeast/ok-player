using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>A JSON call whose reply is a string the core allocates and C# must give back.</summary>
public class LibraryNavigationTests
{
    [Fact]
    public void Filters_and_toggles_like_the_rust_contract()
    {
        var navigation = LibraryNavigation.Compute(
            [new("a", "Jazz"), new("b", "Live music")], ["a", "gone"], "MUSIC", toggle: "b");

        Assert.NotNull(navigation);
        Assert.Equal(["a", "b"], navigation.Favorites);
        Assert.Equal(["b"], navigation.Pinned);
        Assert.Empty(navigation.Others);
    }

    [Fact]
    public void Without_a_toggle_the_favorites_stay()
    {
        var navigation = LibraryNavigation.Compute([new("a", "Jazz")], [], "");

        Assert.NotNull(navigation);
        Assert.Empty(navigation.Favorites);
        Assert.Empty(navigation.Pinned);
        Assert.Equal(["a"], navigation.Others);
    }

    [Fact]
    public void Text_survives_both_directions()
    {
        const string id = "фильмы-映画-🎬-\"quoted\"\n";

        var navigation = LibraryNavigation.Compute([new(id, "Кино"), new("b", "Music")], [], "КИНО");

        Assert.Equal([id], navigation!.Others);
    }

    [Fact]
    public void Input_the_core_refuses_gives_no_result() =>
        Assert.Null(LibraryNavigation.Compute([new(" ", "Music")], [], ""));

    [Fact]
    public void Text_that_would_change_on_the_way_is_refused()
    {
        Assert.Throws<ArgumentException>("libraries", () => LibraryNavigation.Compute([new("\ud800", "Music")], [], ""));
        Assert.Throws<ArgumentException>("libraries", () => LibraryNavigation.Compute([], [], "\udc00"));
    }

    [Fact]
    public unsafe void The_library_itself_refuses_null_bad_utf8_and_malformed_json()
    {
        OkpCore.EnsureLoaded();

        using var forNull = NativeMethods.okp_library_navigation(null);
        Assert.True(forNull.IsInvalid);
        Assert.Equal(OkpCoreFailure.InvalidResponse, Assert.Throws<OkpCoreException>(() => forNull.Read()).Failure);
        foreach (var input in new byte[][] { [0xFF, 0], [(byte)'{', 0], [(byte)'{', (byte)'}', 0] })
        {
            fixed (byte* json = input)
            {
                using var reply = NativeMethods.okp_library_navigation(json);
                Assert.True(reply.IsInvalid);
            }
        }
    }
}
