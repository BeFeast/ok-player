using OkPlayer.Core;
using OkPlayer.Core.InFocus;

namespace OkPlayer.Tests.InFocus;

public sealed class InFocusToggleTests
{
    private static InFocusToggle Ask(bool open = false, bool hasMedia = true, bool audio = false,
        PlayerPage page = PlayerPage.Video, bool mini = false)
        => InFocusToggles.Decide(open, hasMedia, audio, page, mini);

    [Fact]
    public void It_opens_over_the_film() => Assert.Equal(InFocusToggle.Open, Ask());

    [Theory]
    [InlineData(PlayerPage.Home)]
    [InlineData(PlayerPage.History)]
    [InlineData(PlayerPage.Loading)]
    public void It_does_not_open_on_another_page_while_the_film_plays_on(PlayerPage page) =>
        Assert.Equal(InFocusToggle.NotOnVideoPage, Ask(page: page));

    [Fact]
    public void It_does_not_open_in_the_mini_player() => Assert.Equal(InFocusToggle.MiniPlayer, Ask(mini: true));

    [Fact]
    public void It_needs_a_film()
    {
        Assert.Equal(InFocusToggle.NoFilm, Ask(hasMedia: false, page: PlayerPage.Home));
        Assert.Equal(InFocusToggle.NotVideo, Ask(audio: true));
    }

    [Theory]
    [MemberData(nameof(EveryState))]
    public void An_open_panel_always_closes(PlayerPage page, bool hasMedia, bool audio, bool mini) =>
        Assert.Equal(InFocusToggle.Close, Ask(open: true, hasMedia, audio, page, mini));

    public static IEnumerable<object[]> EveryState() =>
        from page in Enum.GetValues<PlayerPage>()
        from flags in Enumerable.Range(0, 8)
        select new object[] { page, (flags & 1) != 0, (flags & 2) != 0, (flags & 4) != 0 };
}
