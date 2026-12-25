using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

public sealed class JellyfinTextTests
{
    /// <summary>"Search all libraries" is about 125 wide in text of the usual size, beside 56 for the button and the
    /// edges, which do not grow.</summary>
    [Theory]
    [InlineData(1)]
    [InlineData(1.5)]
    [InlineData(2)]
    [InlineData(2.25)]
    public void The_words_in_the_search_box_fit(double textScale) =>
        Assert.InRange(JellyfinText.SearchWidth(textScale), Math.Max(240, 125 * textScale + 56), 350);
}
