using OkPlayer.Core;

namespace OkPlayer.Tests;

public sealed class MergedLookupTests
{
    private sealed record Dictionary(string? Brush, params Dictionary[] Merged);

    private static string? Find(Dictionary dictionary) =>
        MergedLookup.Find(dictionary, d => d.Brush, d => (IList<Dictionary>)d.Merged);

    [Fact]
    public void TheDictionaryMergedLast_Wins_AsOnTheScreen()
    {
        var winUi = new Dictionary(null, new Dictionary("WinUI"));
        var ours = new Dictionary(null, new Dictionary("ours"), new Dictionary(null));

        Assert.Equal("ours", Find(new(null, winUi, ours)));
        Assert.Equal("WinUI", Find(new(null, winUi, new Dictionary(null)))); // a key that only WinUI has
    }

    [Fact]
    public void ItsOwnEntry_ComesBeforeWhatIsMerged()
    {
        Assert.Equal("own", Find(new("own", new Dictionary("merged"))));
        Assert.Null(Find(new(null, new Dictionary(null))));
    }
}
