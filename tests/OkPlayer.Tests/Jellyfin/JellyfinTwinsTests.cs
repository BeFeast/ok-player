using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>A film that is there as a file and on the server is one film on Home.</summary>
public sealed class JellyfinTwinsTests
{
    private static readonly JellyfinVideo Dune = new("a", "Dune: Part One", "Movie", 2021, Duration: 9300);
    private static readonly JellyfinVideo Rocky = new("b", "Rocky", "Movie", 1976, Duration: 7200);
    private static readonly JellyfinVideo Pilot = new("c", "Pilot", "Episode", Series: "The Office", Season: 1, Episode: 2, Duration: 1380);

    [Theory]
    [InlineData(@"D:\films\Dune.Part.One.2021.2160p.mkv", null, 9320)]
    [InlineData("/films/dune - part one (2021).mkv", null, 0)]        // its length is not known yet
    [InlineData(@"D:\films\Dune Part One 1080p.mkv", null, 9300)]
    [InlineData(@"D:\films\movie.mkv", "Dune: Part One", 9300)]       // named by its .nfo
    public void A_file_with_the_name_and_the_length_is_the_film(string path, string? title, double duration) =>
        Assert.True(JellyfinTwins.Same(Dune, new LocalFilm(path, title, duration)));

    [Theory]
    [InlineData(@"D:\films\Dune.Part.One.2021.mkv", 8000)]            // another cut, or another film
    [InlineData(@"D:\films\Dune.Part.Two.2024.mkv", 9300)]
    [InlineData(@"D:\films\Dune.Part.One.1984.mkv", 9300)]
    [InlineData(@"D:\films\The Making of Dune Part One.mkv", 9300)]
    [InlineData("https://example.org/Dune.Part.One.2021.mkv", 9300)]
    public void Another_film_is_not(string path, double duration) =>
        Assert.False(JellyfinTwins.Same(Dune, new LocalFilm(path, null, duration)));

    [Fact]
    public void A_sequel_of_the_same_length_is_another_film()
    {
        Assert.False(JellyfinTwins.Same(Rocky, new LocalFilm("/films/Rocky II.mkv", "Rocky II", 7190)));
        Assert.True(JellyfinTwins.Same(Rocky, new LocalFilm("/films/Rocky.mkv", null, 7190)));
    }

    [Theory]
    [InlineData("/tv/The.Office.S01E02.720p.mkv", true)]
    [InlineData("/tv/The Office 2005 1x02.mkv", true)]
    [InlineData("/tv/The.Office.S01E03.mkv", false)]
    [InlineData("/tv/The.Office.S02E02.mkv", false)]
    [InlineData("/tv/Pilot.mkv", false)] // of which show?
    public void An_episode_is_known_by_its_show_and_number(string path, bool same) =>
        Assert.Equal(same, JellyfinTwins.Same(Pilot, new LocalFilm(path, null, 1380)));

    [Fact]
    public void A_show_that_was_made_again_has_its_year_in_the_name_only_on_the_server()
    {
        var episode = Pilot with { Series = "Doctor Who (2005)", Season = 5, Episode = 1 };
        Assert.True(JellyfinTwins.Same(episode, new LocalFilm("/tv/Doctor.Who.S05E01.mkv", null, 1380)));
        Assert.True(JellyfinTwins.Same(episode, new LocalFilm("/tv/Doctor.Who.2005.S05E01.mkv", null, 1380)));
        Assert.False(JellyfinTwins.Same(episode, new LocalFilm("/tv/Doctor.Strange.S05E01.mkv", null, 1380)));
    }

    [Fact]
    public void Accents_and_apostrophes_do_not_make_two_films()
    {
        var amelie = new JellyfinVideo("d", "Am\u00E9lie", "Movie");
        Assert.True(JellyfinTwins.Same(amelie, new LocalFilm("/films/Amelie.2001.mkv", null, 0)));
        Assert.True(JellyfinTwins.Same(amelie, new LocalFilm("/films/AME\u0301LIE.mkv", null, 0))); // as macOS writes it
        var tree = new JellyfinVideo("f", "\u0401\u043B\u043A\u0438 \u0439", "Movie"); // Cyrillic, composed
        Assert.True(JellyfinTwins.Same(tree, new LocalFilm("/films/\u0415\u0308\u043B\u043A\u0438 \u0438\u0306.mkv", null, 0)));
        var ocean = new JellyfinVideo("e", "Ocean\u2019s Eleven", "Movie", 2001);
        Assert.True(JellyfinTwins.Same(ocean, new LocalFilm("/films/Oceans.Eleven.2001.mkv", null, 0)));
        Assert.False(JellyfinTwins.Same(ocean, new LocalFilm("/films/\uD800.mkv", null, 0))); // not valid Unicode
    }

    [Fact]
    public void Only_the_twins_are_left_out() =>
        Assert.Equal([Rocky], JellyfinTwins.Without([Dune, Rocky], [new LocalFilm("/films/Dune Part One.mkv", null, 9300)]));
}
