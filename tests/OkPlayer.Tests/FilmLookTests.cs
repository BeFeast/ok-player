using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>A film that is loaded once more goes on as the viewer had it.</summary>
public sealed class FilmLookTests
{
    private readonly AddedSubtitles _added = new();

    [Fact]
    public void Everything_the_viewer_has_changed_is_set_again()
    {
        var look = new FilmLook
        {
            Speed = 1.25, SubtitleScale = 1.4, Rotation = 90, Aspect = "2.35:1", Fill = true, Audio = 2, Subtitle = 4, SecondSubtitle = 1,
        };
        Assert.Equal(
            [("speed", "1.25"), ("sub-scale", "1.4"), ("video-rotate", "90"), ("video-aspect-override", "2.35:1"), ("panscan", "1"),
             ("aid", "2"), ("sid", "4"), ("secondary-sid", "1")], look.Properties);
        Assert.Equal([("sid", "4"), ("secondary-sid", "1")], look.SubtitleTracks);
    }

    [Fact]
    public void Subtitles_that_were_off_stay_off_and_what_is_not_known_is_left_alone()
    {
        Assert.Equal([("sid", "no"), ("secondary-sid", "no")], new FilmLook { Subtitle = -1, SecondSubtitle = -1 }.SubtitleTracks);
        Assert.Empty(new FilmLook().SubtitleTracks);
        Assert.Equal(
            [("speed", "1"), ("sub-scale", "1"), ("video-rotate", "0"), ("video-aspect-override", "no"), ("panscan", "0")],
            new FilmLook().Properties);
    }

    private void Add(string path, bool loads = true)
    {
        _added.Asked(path);
        Assert.Equal((path, false), _added.Answered(loads));
    }

    /// <summary>The numbers of the tracks are right only when they come one after another, in the old order.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // the second file is gone meanwhile
    public void The_files_come_back_one_after_another(bool there)
    {
        Add("/a.srt");
        Add("/broken.srt", loads: false);
        Add("/b.srt");
        string[] files = [.. _added.Files];
        Assert.Equal(["/a.srt", "/b.srt"], files);

        _added.Opened();
        Assert.Empty(_added.Files);
        _added.Again(files);
        for (int i = 0; i < 2; i++)
        {
            Assert.False(_added.AllAgain);
            string path = _added.NextAgain()!;
            Assert.Equal(files[i], path);
            _added.Asked(path, again: true);
            Assert.Equal((path, true), _added.Answered(there || i == 0));
        }
        Assert.Null(_added.NextAgain());
        Assert.Equal(there, _added.AllAgain);
        Assert.Equal(there ? files : files[..1], _added.Files); // and once more, should it be loaded again
    }

    [Fact]
    public void A_file_that_was_loaded_for_the_film_before_is_not_of_this_one()
    {
        _added.Asked("/a.srt");
        _added.Opened();
        Assert.Equal(("/a.srt", false), _added.Answered(true));
        Assert.Empty(_added.Files);
        Assert.Null(_added.Answered(true));
    }
}
