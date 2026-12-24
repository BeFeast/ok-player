using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The artist and album under the title of the playing song.</summary>
public sealed class NowPlayingCaptionTests
{
    private static NowPlayingCaption Playing(int open, string? artist, string? album)
    {
        var caption = new NowPlayingCaption();
        Assert.True(caption.Show(open));
        caption.Answer(caption.Ask(), open, artist, album);
        return caption;
    }

    [Fact]
    public void Late_tags_fill_the_lines_in()
    {
        var caption = Playing(1, null, null);
        Assert.Equal((null, null), (caption.Artist, caption.Album));

        Assert.True(caption.Answer(caption.Ask(), 1, "Night Harbour", null));
        Assert.True(caption.Answer(caption.Ask(), 1, "Night Harbour", "Evening Transit"));
        Assert.Equal(("Night Harbour", "Evening Transit"), (caption.Artist, caption.Album));
        Assert.False(caption.Answer(caption.Ask(), 1, "Night Harbour", "Evening Transit")); // nothing to draw
    }

    [Fact]
    public void The_next_song_never_shows_the_lines_of_the_previous_one()
    {
        var caption = Playing(1, "Night Harbour", "Evening Transit");
        int late = caption.Ask();

        Assert.False(caption.Answer(late, 2, "Night Harbour", "Remastered")); // the next one opens, and is not shown yet
        Assert.Equal("Evening Transit", caption.Album);

        Assert.True(caption.Show(2));
        Assert.Equal((null, null), (caption.Artist, caption.Album));
        Assert.False(caption.Answer(late, 2, "Night Harbour", "Evening Transit"));
        Assert.Equal((null, null), (caption.Artist, caption.Album));
    }

    [Fact]
    public void Showing_the_same_song_again_keeps_its_lines()
    {
        var caption = Playing(3, "Night Harbour", null);
        Assert.False(caption.Show(3));
        Assert.Equal("Night Harbour", caption.Artist);
        Assert.True(caption.IsFor(3));
        Assert.False(caption.IsFor(4));
    }

    [Fact]
    public void Only_the_last_question_counts()
    {
        var caption = Playing(1, null, null);
        int first = caption.Ask(), second = caption.Ask();
        Assert.True(caption.Answer(second, 1, "New", null));
        Assert.False(caption.Answer(first, 1, "Old", null));
        Assert.Equal("New", caption.Artist);
    }

    [Theory]
    [InlineData(null, null)]
    [InlineData("", null)]
    [InlineData(" \t\r\n ", null)]
    [InlineData("  Night \r\n Harbour ", "Night Harbour")]
    public void A_tag_is_one_line_or_none(string? tag, string? line)
    {
        var caption = Playing(1, tag, tag);
        Assert.Equal((line, line), (caption.Artist, caption.Album));
    }
}
