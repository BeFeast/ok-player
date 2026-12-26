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
        Assert.Empty(new FilmLook().Properties); // it is as Settings and mpv.conf say then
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

    private static readonly MediaTrack[] Two = [new(1), new(2)];

    /// <summary>What was chosen before the private session and after it goes on in the queue. What was chosen in it does so
    /// until the viewer goes on outside of it.</summary>
    [Fact]
    public void Only_what_was_chosen_in_a_private_session_ends_with_it()
    {
        _tracks.ChoseAudio(2, Two);
        _tracks.Private = true;
        _tracks.ChoseSubtitle(-1, Two);
        _tracks.ChoseSubtitle(2, Two, second: true);
        _tracks.Private = false;
        static (int?, int?, int?) Numbers(HandTracks chosen) => (chosen.Audio?.Number, chosen.Subtitle?.Number, chosen.SecondSubtitle?.Number);
        Assert.Equal((2, -1, 2), Numbers(_tracks.ByHand));
        HandTracks before = new(Subtitle: new(1, Two));
        Assert.Equal((2, null, null), Numbers(_tracks.ByHand.Outside()));
        Assert.Equal((2, 1, null), Numbers(_tracks.ByHand.Outside(before)));
        _tracks.ChoseSubtitle(-1, Two);
        Assert.Equal((2, -1, null), Numbers(_tracks.DropSession(before)));
        Assert.Equal((2, -1, null), Numbers(_tracks.ByHand));
    }

    /// <summary>A film that a song has parked in the session. The way back brings it as it was, also after the session. When the
    /// viewer chooses the film itself, it is opened anew.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void A_film_parked_in_a_private_session_opens_anew_without_what_was_chosen_in_it(bool anew)
    {
        _tracks.ChoseAudio(2, Two);
        _tracks.Private = true;
        _tracks.ChoseSubtitle(-1, Two);
        _tracks.Private = false;
        var look = new FilmLook { Speed = 1.5, Subtitle = -1, SubtitleDelay = 0.5, OfSession = true };
        var parked = new ParkedLane(MediaLane.Video, "/a.mkv", null) { Look = look, ByHand = _tracks.ByHand };
        var open = _tracks.Next(new(1, 1), recorded: true, inQueue: false, parked.Look, parked, anew: anew);
        Assert.Equal((anew ? null : look, anew ? new TrackChoice(1, 1) : look.OfFilm), (open.Look, open.Choice));
        Assert.Equal((2, anew ? null : -1), (open.ByHand.Audio!.Number, open.ByHand.Subtitle?.Number));

        // One that was left like this outside of a session keeps it.
        look = look with { OfSession = false };
        Assert.Equal(look, _tracks.Next(new(), recorded: false, inQueue: false, look, parked, anew: anew).Look);
    }

    /// <summary>It was brought back in the session and did not load. Retry has what it was to have, and an open after the
    /// session does not.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void A_film_that_did_not_load_in_a_private_session_opens_anew_without_what_it_was_to_have(bool anew)
    {
        _tracks.Private = true;
        _tracks.ChoseSubtitle(-1, Two);
        var look = new FilmLook { Speed = 1.5, Subtitle = -1, OfSession = true };
        var parked = new ParkedLane(MediaLane.Video, "/a.mkv", null) { Look = look, ByHand = _tracks.ByHand };
        _tracks.Opens(_tracks.Next(new(), recorded: false, inQueue: false, parked.Look, parked));
        _tracks.Private = false;
        var open = _tracks.Next(new(), recorded: false, inQueue: false, same: true, anew: anew);
        Assert.Equal((anew ? null : look, anew ? null : -1), (open.Look, open.ByHand.Subtitle?.Number));
    }

    [Fact]
    public void A_launch_comes_before_History_which_may_be_read_late()
    {
        Assert.Equal(new TrackChoice(2, 5), new TrackChoice(2).Or(new(1, 5)));
        _tracks.Opened(new(Audio: 2));
        _tracks.Remembered(new(1, 5));
        Assert.Equal(new TrackChoice(2, 5), _tracks.Choice);
        _tracks.ChoseAudio(2, Sounds);
        _tracks.ChoseSubtitle(1, Texts);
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
        _tracks.ChoseSubtitle(1, Texts);
        Assert.Equal(("/a.srt", true), _tracks.Answered(true));
        Assert.Null(_tracks.NextAgain());
        Assert.False(_tracks.Returns);
        Assert.Equal((new TrackChoice(Audio: 2), new TrackChoice()), (_tracks.Choice, _tracks.Returned([(3, "/a.srt"), (4, "/b.srt")])));
    }

    /// <summary>They are chosen apart from each other.</summary>
    [Fact]
    public void Choosing_a_sound_does_not_cost_the_subtitle_files_that_come_back()
    {
        FilmLook look = Look("/a.srt", "/b.srt");
        _tracks.Opened(look.OfFilm, look);
        _tracks.ChoseAudio(1, Sounds);
        Assert.Equal(new TrackChoice(null, null, 1), _tracks.Choice); // the subtitle that was above stays
        foreach (string file in look.SubtitleFiles)
        {
            Assert.Equal(file, _tracks.NextAgain());
            _tracks.Asked(file, again: true);
            _tracks.Answered(true);
        }
        Assert.Equal(new TrackChoice(null, 4, 1), _tracks.Returned([(1, null), (2, null), (3, "/a.srt"), (4, "/b.srt")]));

        _tracks.Opened();
        _tracks.ChoseAudio(1, Sounds);
        _tracks.Remembered(new(2, 5)); // History was read late
        Assert.Equal(new TrackChoice(null, 5), _tracks.Choice);
        _tracks.Opened();
        _tracks.AddsSubtitle();
        _tracks.Remembered(new(2, 5));
        Assert.Equal(new TrackChoice(2), _tracks.Choice);
    }

    private static readonly MediaTrack[] Sounds = [new(1, "jpn"), new(2, "eng", Default: true)];
    private static readonly MediaTrack[] Texts = [new(1, "jpn"), new(2, "eng", Default: true)];

    private FilmOpen Next(TrackChoice? own = null, bool recorded = false, bool inQueue = true, FilmLook? look = null, ParkedLane? back = null)
    {
        FilmOpen film = _tracks.Next(own ?? new(), recorded, inQueue, look, back);
        _tracks.Opens(film);
        return film;
    }

    private void Choose()
    {
        _tracks.Opened();
        _tracks.Loaded(Sounds, Texts);
        _tracks.ChoseAudio(1, Sounds);
        _tracks.ChoseSubtitle(1, Texts);
        _tracks.ChoseSubtitle(2, Texts, second: true);
    }

    [Fact]
    public void What_the_viewer_chose_by_hand_plays_in_the_next_episodes()
    {
        Choose();
        for (int episode = 2; episode < 4; episode++)
        {
            Assert.Equal(new TrackChoice(1, 1, 2), Next().First); // from its first moment on
            Assert.Equal(new TrackChoice(1, 1, 2), _tracks.Loaded(Sounds, Texts));
        }

        // Chosen on Home, in History or from a file: it begins with its own, and so does what follows it.
        Assert.Equal(new TrackChoice(), Next(inQueue: false).First);
        Assert.Equal(new TrackChoice(), _tracks.Loaded(Sounds, Texts));
        Assert.Equal(new TrackChoice(), Next().First);
        Assert.Equal(new TrackChoice(), _tracks.Loaded(Sounds, Texts));
    }

    [Fact]
    public void An_episode_that_was_watched_before_has_its_own_tracks_and_the_one_after_it_those_of_the_viewer()
    {
        Choose();
        Assert.Equal(new TrackChoice(2, -1), Next(new(2, -1), recorded: true).First);
        Assert.Equal(new TrackChoice(2, -1), _tracks.Loaded(Sounds, Texts));
        Assert.Equal(new TrackChoice(1, 1, 2), Next().First);
        Assert.Equal(new TrackChoice(1, 1, 2), _tracks.Loaded(Sounds, Texts));

        Next();
        _tracks.Remembered(new(2, -1)); // History was read only now, and the second subtitles were given with it
        Assert.Equal(new TrackChoice(2, -1, -1), _tracks.Loaded(Sounds, Texts));
        Next();
        _tracks.Remembered(new()); // and knows nothing of it
        Assert.Equal(new TrackChoice(1, 1, 2), _tracks.Loaded(Sounds, Texts));
        Assert.Equal(new TrackChoice(2, 1, 2), Next(new(2)).First); // a launch names one
    }

    [Theory]
    [InlineData("another language")]
    [InlineData("another default")]
    [InlineData("one more")]
    [InlineData("a file beside it")]
    public void A_number_is_of_no_use_among_other_tracks(string difference)
    {
        MediaTrack[] others = difference switch
        {
            "another language" => [new(1, "fra"), new(2, "eng", Default: true)],
            "another default" => [new(1, "jpn", Default: true), new(2, "eng")],
            "one more" => [.. Texts, new(3, "eng")],
            _ => [Texts[0], Texts[1] with { External = true, File = "/films/2.srt" }],
        };
        Choose();
        Next();
        Assert.Equal(new TrackChoice(1, TrackChoice.Auto, -1), _tracks.Loaded(Sounds, others));
        Assert.Equal(new TrackChoice(Audio: 1), Next().First); // perhaps that one is like this
        Assert.Equal(new TrackChoice(1, 1, 2), _tracks.Loaded(Sounds, Texts));
        Next();
        Assert.Equal(new TrackChoice(TrackChoice.Auto, 1, 2), _tracks.Loaded(others, Texts));
    }

    /// <summary>From Home, from History or after a restart. The viewer chose its tracks when they watched it before.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // History is read only after it has loaded
    public void A_series_goes_on_with_the_tracks_that_History_has_for_the_episode_it_goes_on_with(bool late)
    {
        void Continue(TrackChoice own)
        {
            Next(late ? null : own, recorded: !late, inQueue: false);
            _tracks.Loaded(Sounds, Texts);
            if (late)
                _tracks.Remembered(own);
        }
        Continue(new(1, -1));
        Assert.Equal(new TrackChoice(1, -1), Next().First);
        Assert.Equal(new TrackChoice(1, -1), _tracks.Loaded(Sounds, Texts));
        Next(new(2, 1), recorded: true); // another one that was watched
        _tracks.Loaded(Sounds, Texts);
        Assert.Equal(new TrackChoice(2, 1), Next().First);

        // What the viewer chooses now comes before all of that.
        _tracks.Loaded(Sounds, Texts);
        _tracks.ChoseAudio(1, Sounds);
        Next(new(2, 2), recorded: true);
        _tracks.Loaded(Sounds, Texts);
        Assert.Equal(new TrackChoice(1, 2), Next().First);

        Continue(new(1, -1));
        Assert.Equal(new TrackChoice(), Next(inQueue: false).First); // a film from elsewhere
    }

    [Fact]
    public void What_History_has_for_tracks_that_are_not_there_is_no_choice()
    {
        Next(new(-1, -1), recorded: true, inQueue: false);
        _tracks.Loaded([], []);
        Assert.Equal(new TrackChoice(), Next().First);
        Assert.Equal(new TrackChoice(), _tracks.Loaded(Sounds, Texts));
        Next(new(-1), recorded: true); // the viewer cannot turn the sound off that way
        _tracks.Loaded(Sounds, Texts);
        Assert.Equal(new TrackChoice(), Next().First);
        Next(new(5, 5), recorded: true);
        _tracks.Loaded(Sounds, Texts);
        Assert.Equal(new TrackChoice(), Next().First);
    }

    /// <summary>libmpv keeps the number it was given when a song has played since the track was chosen.</summary>
    [Fact]
    public void A_number_that_came_with_a_file_of_other_tracks_is_taken_back()
    {
        MediaTrack[] others = [new(1, "fra"), new(2, "eng", Default: true)];
        Choose();
        Assert.Equal(new TrackChoice(1, 1, 2), Next().First);
        TrackChoice set = _tracks.Loaded(others, others);
        Assert.Equal(new TrackChoice(TrackChoice.Auto, TrackChoice.Auto, -1), set);
        // It would not choose the one that the second subtitles still have.
        Assert.Equal([("secondary-sid", "no"), ("aid", "auto"), ("sid", "auto")], set.Among([1, 2], [1, 2]));
        Next();
        Assert.Equal(new TrackChoice(), _tracks.Loaded(others, others)); // none was given with it
    }

    /// <summary>Settings may change while a song plays over the film.</summary>
    [Fact]
    public void A_speed_and_a_size_that_are_those_of_Settings_are_not_kept_for_the_film()
    {
        Assert.Null(FilmLook.Changed(1.25, 1.25));
        Assert.Null(FilmLook.Changed(1.1 + 0.1, 1.2)); // as libmpv counts
        Assert.Equal(1.0, FilmLook.Changed(1, 1.25));
    }

    [Fact]
    public void An_episode_from_History_has_the_second_subtitles_that_were_chosen_by_hand()
    {
        Choose();
        Assert.Equal(new TrackChoice(2, 1, 2), Next(new(2, 1), recorded: true).First);
        Assert.Equal(new TrackChoice(2, 1, 2), _tracks.Loaded(Sounds, Texts));
        Assert.Equal(new TrackChoice(2, 2), Next(new(2, 2), recorded: true).First); // they are its first ones
        Assert.Equal(new TrackChoice(2, -1), Next(new(2, -1), recorded: true).First);
        Assert.Equal(new TrackChoice(2, 1), Next(new(2, 1), recorded: true, inQueue: false).First);
    }

    [Fact]
    public void A_subtitle_file_that_could_not_be_read_does_not_cost_the_choice()
    {
        Choose();
        _tracks.AddsSubtitle();
        Add("/broken.srt", loads: false);
        Assert.Equal(new TrackChoice(1, 1, 2), Next().First);
        _tracks.Loaded(Sounds, Texts);
        _tracks.AddsSubtitle();
        _tracks.Asked("/a.srt");
        _tracks.ChoseSubtitle(1, Texts); // before libmpv has read it
        _tracks.Answered(true);
        Assert.Equal(new TrackChoice(1, 1, 2), Next().First);
    }

    [Fact]
    public void The_viewer_is_told_of_the_loop_only_when_they_change_it()
    {
        var loop = new AbLoop { From = 65 };
        Assert.Equal("A\u2013B loop: start at 1:05", loop.News(loaded: true));
        loop.To = 3700;
        Assert.Equal("A\u2013B loop: 1:05 \u2013 1:01:40", loop.News(loaded: true));
        loop.From = loop.To = null;
        Assert.Equal("A\u2013B loop cleared", loop.News(loaded: true));
        Assert.Null(loop.News(loaded: true));

        (loop.From, loop.To) = (1, 2);
        loop.News(loaded: true);
        loop.Ends(); // the film is closed, and libmpv says so a little later
        Assert.Null(loop.News(loaded: true));

        loop.Returns(new FilmLook { LoopFrom = 1, LoopTo = 2 });
        (loop.From, loop.To) = (1, 2);
        Assert.Null(loop.News(loaded: true));
        loop.Toggled();
        loop.From = loop.To = null;
        Assert.Equal("A\u2013B loop cleared", loop.News(loaded: true));
    }

    /// <summary>It is the reason of the failure that the viewer has to read.</summary>
    [Fact]
    public void Nothing_is_said_of_the_loop_when_the_file_has_failed()
    {
        var loop = new AbLoop { From = 1, To = 2 };
        loop.News(loaded: true);
        loop.From = loop.To = null;
        Assert.Null(loop.News(loaded: false));
        Assert.Null(loop.News(loaded: true)); // nor with the next one
    }

    /// <summary>YouTube asks for a sign-in first, or the server did not give the file.</summary>
    [Fact]
    public void A_film_that_did_not_load_has_at_the_second_attempt_what_it_was_to_have_at_the_first()
    {
        FilmLook look = Look("/a.srt") with { SubtitleDelay = 0.5, Speed = 1.25 };
        Choose();
        HandTracks byHand = _tracks.ByHand;
        Next(inQueue: false, back: new ParkedLane(MediaLane.Video, "/films/1.mkv", null) { ByHand = byHand }, look: look);
        for (int attempt = 0; attempt < 2; attempt++)
        {
            FilmOpen again = _tracks.Next(new(1), recorded: true, inQueue: true, same: true);
            Assert.Same(look, again.Look);
            Assert.Equal(look.OfFilm, again.First);
            _tracks.Opens(again);
        }
        Assert.Same(byHand, _tracks.ByHand);
        Assert.Equal("/a.srt", _tracks.NextAgain());

        Assert.Null(_tracks.Next(new(), recorded: false, inQueue: true).Look); // another one
        _tracks.Loaded(Sounds, Texts);
        Assert.Null(_tracks.Next(new(), recorded: false, inQueue: true, same: true).Look); // it is the viewer's from here on
    }

    [Fact]
    public void The_subtitle_file_beside_each_episode_is_the_same_track()
    {
        MediaTrack[] Beside(int episode) => [new(1, "eng"), new(2, External: true, File: $"/films/{episode}.srt")];
        _tracks.Loaded(Sounds, Beside(1));
        _tracks.ChoseSubtitle(2, Beside(1));
        Assert.Equal(new TrackChoice(null, 2), Next().First);
        Assert.Equal(new TrackChoice(null, 2), _tracks.Loaded(Sounds, Beside(2)));
    }

    [Fact]
    public void Subtitles_that_are_off_stay_off_in_the_queue()
    {
        Choose();
        _tracks.ChoseSubtitle(-1, Texts);
        _tracks.ChoseSubtitle(-1, Texts, second: true);
        Assert.Equal(new TrackChoice(1, -1, -1), Next().First);
        Assert.Equal(new TrackChoice(TrackChoice.Auto, -1, -1), _tracks.Loaded([], [new(1)]));
    }

    [Fact]
    public void A_subtitle_file_of_the_viewer_belongs_to_one_episode()
    {
        MediaTrack[] all = [.. Texts, new(3, External: true, File: "/a.srt")];
        Choose();
        _tracks.AddsSubtitle();
        Add("/a.srt");
        Assert.Equal(new TrackChoice(1, null, 2), Next().First);
        _tracks.Loaded(Sounds, Texts);
        _tracks.AddsSubtitle();
        Add("/a.srt");
        _tracks.ChoseSubtitle(3, all, second: true);
        Assert.Equal(new TrackChoice(Audio: 1), Next().First);

        _tracks.Loaded(Sounds, Texts);
        _tracks.AddsSubtitle();
        Add("/a.srt");
        _tracks.ChoseSubtitle(1, all); // one that the next episode has too
        Assert.Equal(new TrackChoice(1, 1), Next().First);
        Assert.Equal(new TrackChoice(1, 1), _tracks.Loaded(Sounds, Texts));
    }

    /// <summary>The episodes after it go on with what the viewer chose, also after a song.</summary>
    [Fact]
    public void An_episode_that_is_loaded_once_more_has_what_it_had()
    {
        Choose();
        FilmLook look = new() { Audio = 2, Subtitle = -1 };
        Assert.Equal(new TrackChoice(2, -1), Next(look: look).First);
        Assert.Equal(new TrackChoice(2, -1), _tracks.Loaded(Sounds, Texts));
        Assert.Equal(new TrackChoice(1, 1, 2), Next().First);

        var parked = new ParkedLane(MediaLane.Video, "/films/1.mkv", null) { ByHand = _tracks.ByHand }.Copy(position: 5);
        Next(inQueue: false); // the song
        _tracks.Loaded([new(1)], []);
        Assert.Equal(new TrackChoice(2), Next(new(2), recorded: true, inQueue: false, back: parked).First);
        Assert.Equal(new TrackChoice(2), _tracks.Loaded(Sounds, Texts));
        Assert.Equal(new TrackChoice(1, 1, 2), Next().First);
        Next(inQueue: false, back: new ParkedLane(MediaLane.Video, "/films/1.mkv", null));
        Assert.Equal(new TrackChoice(), Next().First);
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
