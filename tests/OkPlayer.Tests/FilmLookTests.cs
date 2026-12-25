using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>A film that is loaded once more goes on as the viewer had it. What the real libmpv does with it is in
/// TracksAfterReloadTests.</summary>
public sealed class FilmLookTests
{
    private readonly FilmTracks _tracks = new();

    [Fact]
    public void Only_what_the_viewer_has_changed_is_set_again()
    {
        var look = new FilmLook { Speed = 1.25, SubtitleScale = 1.4, Rotation = 90, Aspect = "2.35:1", Fill = true };
        Assert.Equal(
            [("speed", "1.25"), ("sub-scale", "1.4"), ("video-rotate", "90"), ("video-aspect-override", "2.35:1"), ("panscan", "1")],
            look.Properties);
        Assert.Equal([("speed", "1"), ("sub-scale", "1")], new FilmLook().Properties); // the rest may be from mpv.conf
    }

    /// <summary>Also when there was none: mpv.conf may name one.</summary>
    [Fact]
    public void The_delay_and_the_loop_wait_until_the_film_has_loaded()
    {
        var look = new FilmLook { SubtitleDelay = -0.25, LoopFrom = 1.5, LoopTo = 3 };
        Assert.Equal([("sub-delay", "-0.25"), ("ab-loop-a", "1.5"), ("ab-loop-b", "3")], look.OnceLoaded);
        Assert.Equal([("sub-delay", "0"), ("ab-loop-a", "no"), ("ab-loop-b", "no")], new FilmLook().OnceLoaded);
        Assert.DoesNotContain(look.Properties, property => property.Name is "sub-delay" or "ab-loop-a" or "ab-loop-b");
        Assert.Same(look, new ParkedLane(MediaLane.Video, "/a.mkv", null) { Look = look }.Copy(0).Look); // under a song
    }

    [Fact]
    public void A_choice_is_given_with_the_file_and_set_once_its_tracks_are_known()
    {
        var choice = new TrackChoice(2, -1, 3);
        Assert.Equal("aid=2,sid=no,secondary-sid=3", choice.LoadOptions);
        Assert.Equal([("aid", "2"), ("sid", "no"), ("secondary-sid", "3")], choice.Among([1, 2], [1, 2, 3]));
        Assert.Equal([("sid", "no")], choice.Among([1], [1, 2])); // the file has changed
        Assert.Null(new TrackChoice().LoadOptions);
        Assert.Null(new TrackChoice(0, 0, 0).LoadOptions); // "auto"
        Assert.Empty(new TrackChoice().Among([1], [1]));
    }

    [Fact]
    public void A_launch_comes_before_History_which_may_be_read_late()
    {
        Assert.Equal(new TrackChoice(2, 5), new TrackChoice(2).Or(new(1, 5)));
        _tracks.Opened(new(Audio: 2));
        _tracks.Remembered(new(1, 5));
        Assert.Equal(new TrackChoice(2, 5), _tracks.Choice);
        _tracks.ViewerChose();
        _tracks.Remembered(new(1, 5));
        Assert.Equal(new TrackChoice(), _tracks.Choice);
        _tracks.Opened();
        _tracks.Remembered(new(1, 5));
        Assert.Equal(new TrackChoice(1, 5), _tracks.Choice);
    }

    private void Add(string path, bool loads = true)
    {
        _tracks.Asked(path);
        Assert.Equal((path, false), _tracks.Answered(loads));
    }

    private static FilmLook Look(params string[] files) => new()
    {
        Audio = 2, Subtitle = 4, SubtitleFile = "/b.srt", SecondSubtitle = 1, SubtitleFiles = files,
    };

    /// <summary>The film has two subtitles of its own.</summary>
    [Theory]
    [InlineData("", 4)]
    [InlineData("/a.srt", 3)] // it is gone, and the next one has its number
    [InlineData("/b.srt", null)] // the chosen one is
    public void The_files_come_back_one_after_another_and_then_the_chosen_one_by_its_file(string gone, int? chosen)
    {
        Add("/a.srt");
        Add("/broken.srt", loads: false);
        Add("/b.srt");
        string[] files = [.. _tracks.Files];
        Assert.Equal(["/a.srt", "/b.srt"], files);

        FilmLook look = Look(files);
        Assert.Equal(new TrackChoice(2, null, 1), look.OfFilm); // /b.srt is not there while it loads
        _tracks.Opened(look.OfFilm, look);
        Assert.Empty(_tracks.Files);
        List<(long, string?)> now = [(1, null), (2, null)];
        foreach (string file in files)
        {
            Assert.True(_tracks.Returns);
            Assert.Equal(new TrackChoice(), _tracks.Returned(now)); // too early
            Assert.Equal(file, _tracks.NextAgain());
            _tracks.Asked(file, again: true);
            Assert.Equal(new TrackChoice(), _tracks.Returned(now)); // libmpv has not answered
            Assert.Equal((file, true), _tracks.Answered(file != gone));
            if (file != gone)
                now.Add((now.Count + 1, file));
        }
        Assert.Null(_tracks.NextAgain());
        Assert.Equal(files.Where(file => file != gone), _tracks.Files); // and once more, should it be loaded again
        Assert.Equal(new TrackChoice(null, chosen, 1), _tracks.Returned(now));
        Assert.False(_tracks.Returns);
        Assert.Equal(new TrackChoice(), _tracks.Returned(now)); // once
    }

    [Fact]
    public void What_the_viewer_chooses_meanwhile_ends_it()
    {
        FilmLook look = Look("/a.srt", "/b.srt");
        _tracks.Opened(look.OfFilm, look);
        _tracks.Asked(_tracks.NextAgain()!, again: true);
        _tracks.ViewerChose();
        Assert.Equal(("/a.srt", true), _tracks.Answered(true));
        Assert.Null(_tracks.NextAgain());
        Assert.False(_tracks.Returns);
        Assert.Equal((new TrackChoice(), new TrackChoice()), (_tracks.Choice, _tracks.Returned([(3, "/a.srt"), (4, "/b.srt")])));
    }

    [Fact]
    public void A_file_that_was_loaded_for_the_film_before_is_not_of_this_one()
    {
        _tracks.Asked("/a.srt");
        _tracks.Opened();
        Assert.Equal(("/a.srt", false), _tracks.Answered(true));
        Assert.Empty(_tracks.Files);
        Assert.Null(_tracks.Answered(true));
    }
}
