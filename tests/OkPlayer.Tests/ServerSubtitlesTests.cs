using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests;

public sealed class ServerSubtitlesTests
{
    private static readonly JellyfinSubtitleTrack[] Files = [.. new JellyfinSubtitleTracks(
        [new(4, "rus", Forced: true), new(6, "rus", HearingImpaired: true)], "film", "edition").Identified()];

    [Fact]
    public void Private_listing_downloads_only_the_viewers_choice()
    {
        var files = new ServerSubtitles { Tracks = Files };
        Assert.Equal(["Русский · Jellyfin · Forced", "Русский · Jellyfin · SDH"], files.Tracks.Select(t => t.Label));
        Assert.All(files.Tracks, track => Assert.False(files.Request(track, inPrivate: true, byHand: false)));
        Assert.True(files.Request(Files[1], inPrivate: true, byHand: true));
        Assert.Equal([Files[0]], files.Tracks.Where(track => files.Request(track, inPrivate: false, byHand: false)));
    }

    [Fact]
    public void A_private_return_reuses_only_the_chosen_text_of_the_same_edition()
    {
        var before = new ServerSubtitles();
        before.Loaded(Files[0].Key, "first text");
        before.Loaded(Files[1].Key, "second text");
        var look = before.KeepChosen(new FilmLook { SecondSubtitleFile = Files[1].Key });
        var back = new ServerSubtitles(look);
        Assert.Null(back.Reuse(Files[0]));
        Assert.Null(back.Reuse(Files[1] with { Identity = "jellyfin-subtitle:film:other:6" }));
        Assert.Equal("second text", back.Reuse(Files[1]));
        Assert.False(back.Request(Files[1], inPrivate: true, byHand: false));
        Assert.Equal(7, back.Arrived([new(7, File: Files[1].Key)]).SecondSubtitle);
        Assert.Null(back.Reuse(Files[1]));
        Assert.DoesNotContain("second text", look.ToString());
    }

    [Fact]
    public void A_local_file_cannot_take_the_returning_server_tracks_number()
    {
        var look = new FilmLook { Subtitle = 3, SubtitleFile = Files[1].Key, SubtitleFiles = ["mine.srt"] };
        Assert.Null(look.OfFilm.Subtitle);
        Assert.Null(look.WithFiles([(3, "mine.srt")]).Subtitle);
        var files = new ServerSubtitles(look);
        Assert.Null(files.Arrived([new(3, File: "mine.srt"), new(4, File: Files[0].Key)]).Subtitle);
        Assert.Equal(5, files.Arrived([new(5, File: Files[1].Key)]).Subtitle);
        Assert.Null(files.Arrived([new(5, File: Files[1].Key)]).Subtitle);
        var changed = new ServerSubtitles(look);
        changed.Choose(null, second: false);
        Assert.Null(changed.Arrived([new(5, File: Files[1].Key)]).Subtitle);
    }

    [Fact]
    public void Both_embedded_choices_follow_to_the_next_episode_before_its_server_tracks_arrive()
    {
        var film = new FilmTracks();
        MediaTrack[] inside = [new(1, "eng"), new(2, "fra")];
        MediaTrack[] listed = [.. inside, new(3, "rus", External: true, File: Files[0].Key)];
        film.Opened();
        film.Loaded([], inside);
        film.ChoseSubtitle(2, listed);
        film.ChoseSubtitle(1, listed, second: true);
        var next = film.Next(new(), recorded: false, inQueue: true);
        Assert.Equal(new TrackChoice(null, 2, 1), next.First);
        film.Opens(next);
        Assert.Equal(next.First, film.Loaded([], inside));
    }
}
