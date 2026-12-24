using OkPlayer.Core;
using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

public sealed class MusicLibraryTests : MusicFiles
{
    private static MusicGroup Album(MusicLibrary library, string title) => Assert.Single(library.Groups(MusicView.Albums), album => album.Title == title);

    private static IEnumerable<string> Titles(IEnumerable<MusicSong> songs) => songs.Select(song => song.Title);

    private static IEnumerable<string> Titles(IEnumerable<MusicGroup> groups) => groups.Select(group => group.Title);

    [Fact]
    public void Names_are_read_as_in_the_shared_core()
    {
        Assert.Equal(("Annihilator", "Alice In Hell", 1989), MusicLibrary.ParseAlbumFolder("Annihilator - Alice In Hell (1989)"));
        Assert.Equal((null, "Octavarium", null), MusicLibrary.ParseAlbumFolder("Octavarium"));
        Assert.Equal((null, "Live (Remastered)", null), MusicLibrary.ParseAlbumFolder("Live (Remastered)"));
        Assert.Equal((2, "Alison Hell"), MusicLibrary.ParseFileName("02 - Alison Hell"));
        Assert.Equal((3, "W.T.Y.D."), MusicLibrary.ParseFileName("3. W.T.Y.D."));
        Assert.Equal((null, "Ligeia"), MusicLibrary.ParseFileName("Ligeia"));
        Assert.Equal((null, "1984"), MusicLibrary.ParseFileName("1984"));
        Assert.Equal((null, "07"), MusicLibrary.ParseFileName("07"));
    }

    [Fact]
    public void Untagged_files_take_their_names_from_folders()
    {
        Write("m/Annihilator - Alice In Hell (1989)/01 - Crystal Ann.mp3");
        Write("m/Dream Theater/Octavarium (2005)/1 The Root of All Evil.mp3");
        MusicLibrary library = Library(At("m"));
        Assert.Equal(["Alice In Hell", "Octavarium"], Titles(library.Groups(MusicView.Albums)));
        Assert.Equal("Annihilator \u00B7 1989", Album(library, "Alice In Hell").Detail);
        Assert.Equal("Dream Theater \u00B7 2005", Album(library, "Octavarium").Detail);
        Assert.Equal(["Annihilator", "Dream Theater"], Titles(library.Groups(MusicView.Artists)));
    }

    [Fact]
    public void Tags_win_over_names_and_set_the_order()
    {
        string[] shared = ["ALBUM=Evening Transit", "ALBUMARTIST=Night Harbour", "ARTIST=Guest", "DATE=2026"];
        Write("m/Someone - Disc (1999)/01.flac", Flac([.. shared, "TRACKNUMBER=2", "TITLE=After the Last Train"]));
        Write("m/Someone - Disc (1999)/02.flac", Flac([.. shared, "TRACKNUMBER=1", "TITLE=Between Signals"]));
        MusicLibrary library = Library(At("m"));
        MusicGroup album = Album(library, "Evening Transit");
        Assert.Equal("Night Harbour \u00B7 2026", album.Detail);
        Assert.Equal(["Between Signals", "After the Last Train"], Titles(album.Songs));
        Assert.Equal("2 songs \u00B7 1 min", album.Summary);
        Assert.Equal("Guest", album.Songs[0].Artist);
        Assert.Equal(["Night Harbour"], Titles(library.Groups(MusicView.Artists)));
    }

    [Fact]
    public void Songs_go_by_disc_then_number_then_natural_name()
    {
        foreach (var (file, tags) in new (string, string[])[]
                 {
                     ("a.flac", ["TRACKNUMBER=10", "TITLE=ten"]), ("b.flac", ["TRACKNUMBER=2", "TITLE=two"]),
                     ("c.flac", ["TRACKNUMBER=1", "DISCNUMBER=2", "TITLE=second disc"]),
                     ("x10.flac", ["TITLE=no number, later"]), ("x9.flac", ["TITLE=no number, sooner"]),
                 })
            Write($"m/A/{file}", Flac(tags));
        Assert.Equal(["two", "ten", "no number, sooner", "no number, later", "second disc"], Titles(Album(Library(At("m")), "A").Songs));
    }

    [Fact]
    public void Discs_in_folders_of_their_own_are_one_album()
    {
        foreach (string file in (string[])["CD 2/01 c", "CD 1/02 b", "CD 1/01 a", "cd10/01 z"])
            Write($"m/Artist/Long Album/{file}.mp3");
        Write("m/Artist/CDs/01 other.mp3");
        MusicLibrary library = Library(At("m"));
        Assert.Equal(["CDs", "Long Album"], Titles(library.Groups(MusicView.Albums)));
        MusicGroup album = Album(library, "Long Album");
        Assert.Equal(["a", "b", "c", "z"], Titles(album.Songs));
        Assert.Equal("Artist", album.Detail);
        Assert.Equal(4, library.Groups(MusicView.Folders).Count);
    }

    [Fact]
    public void A_compilation_belongs_to_nobody_but_its_artists_are_listed()
    {
        foreach (var (file, artist) in new[] { ("1", "Zed"), ("2", "Ana") })
            Write($"m/Highlights (2024)/{file}.flac", Flac($"ARTIST={artist}", $"ALBUM={artist} Live"));
        MusicLibrary library = Library(At("m"));
        Assert.Equal("Various artists \u00B7 2024", Album(library, "Highlights").Detail);
        Assert.Equal(["Ana", "Zed"], Titles(library.Groups(MusicView.Artists)));
    }

    [Fact]
    public void One_folder_with_everything_in_it_is_split_into_its_albums()
    {
        foreach (var (album, n) in new[] { ("One", 1), ("One", 2), ("Two", 1), ("Two", 2), ("Single", 1) })
            Write($"m/{album}{n}.flac", Flac($"ALBUM={album}", $"ARTIST=By {album}", $"TRACKNUMBER={n}"));
        MusicLibrary library = Library(At("m"));
        Assert.Equal(["One", "Single", "Two"], Titles(library.Groups(MusicView.Albums)));
        Assert.Equal("By Two", Album(library, "Two").Detail);
        Assert.Equal(5, library.Songs.Count);
        Assert.Equal(5, Assert.Single(library.Groups(MusicView.Folders)).Songs.Count);
        Assert.Equal(3, library.Groups(MusicView.Albums).Select(album => album.Id).Distinct().Count());
    }

    [Fact]
    public void An_artist_lists_albums_by_year_and_is_one_in_any_case()
    {
        Write("m/New/1.flac", Flac("ARTIST=MUSE", "DATE=2009", "TITLE=new"));
        Write("m/Old/2.flac", Flac("ARTIST=MUSE", "DATE=1999", "TITLE=old 2", "TRACKNUMBER=2"));
        Write("m/Old/1.flac", Flac("ARTIST=Muse", "DATE=1999", "TITLE=old 1", "TRACKNUMBER=1"));
        MusicGroup artist = Assert.Single(Library(At("m")).Groups(MusicView.Artists));
        Assert.Equal("2 albums", artist.Detail);
        Assert.Equal(["old 1", "old 2", "new"], Titles(artist.Songs));
    }

    [Fact]
    public void Files_without_an_artist_are_still_listed() =>
        Assert.Equal([MusicLibrary.UnknownArtist], Titles(Library(Path.GetDirectoryName(Write("m/noise.wav"))!).Groups(MusicView.Artists)));

    [Fact]
    public void Folders_are_named_from_the_music_folder_and_list_files_by_name()
    {
        Write("m/Mixes/10.flac", Flac("TRACKNUMBER=1", "TITLE=ten"));
        Write("m/Mixes/9.flac", Flac("TRACKNUMBER=2", "TITLE=nine"));
        Write("m/0.mp3");
        var folders = Library(At("m")).Groups(MusicView.Folders);
        Assert.Equal(["m", Path.Combine("m", "Mixes")], Titles(folders));
        Assert.Equal(["nine", "ten"], Titles(folders[1].Songs));
    }

    // ---- search ----

    private MusicLibrary Searchable()
    {
        Write("m/rock/Annihilator - Alice In Hell (1989)/02 - Alison Hell.mp3");
        Write("m/rock/Annihilator - Alice In Hell (1989)/01 - Crystal Ann.mp3");
        Write("m/Кино - Группа крови/01 - Группа крови.mp3");
        return Library(At("m"));
    }

    [Theory]
    [InlineData("alison", "Alison Hell")] // title
    [InlineData("ANNIHILATOR", "Crystal Ann", "Alison Hell")] // artist
    [InlineData("in hell", "Crystal Ann", "Alison Hell")] // album
    [InlineData("rock", "Crystal Ann", "Alison Hell")] // folder
    [InlineData("  hell   crystal ", "Crystal Ann")] // words of different fields, in any order
    [InlineData("КРОВИ", "Группа крови")]
    [InlineData("hell крови")]
    [InlineData("nothing like it")]
    public void Search_looks_at_title_artist_album_and_folder(string search, params string[] titles)
    {
        MusicLibrary library = Searchable();
        foreach (MusicView view in Enum.GetValues<MusicView>())
        {
            Assert.Equal(titles, Titles(library.Find(view, search)));
            Assert.Equal(titles.Length > 0 ? 1 : 0, library.Groups(view, search).Count);
        }
    }

    [Fact]
    public void A_found_album_still_has_all_its_songs() =>
        Assert.Equal(["Crystal Ann", "Alison Hell"], Titles(Assert.Single(Searchable().Groups(MusicView.Albums, "alison")).Songs));

    [Theory]
    [InlineData(null)]
    [InlineData("")]
    [InlineData("  ")]
    public void No_search_lists_every_group_and_finds_no_songs(string? search)
    {
        MusicLibrary library = Searchable();
        Assert.Equal(2, library.Groups(MusicView.Albums, search).Count);
        Assert.Empty(library.Find(MusicView.Albums, search));
    }

    // ---- play ----

    private IReadOnlyList<MusicSong> ThreeSongs()
    {
        // The order of the numbers is not the order of the names.
        foreach (var (file, number) in new[] { ("c", 1), ("a", 2), ("b", 3) })
            Write($"m/A/{file}.flac", Flac($"TRACKNUMBER={number}"));
        return Album(Library(At("m")), "A").Songs;
    }

    [Fact]
    public void An_album_plays_from_the_top_in_its_order()
    {
        MusicQueue queue = MusicQueue.From(ThreeSongs())!;
        Assert.Equal(0, queue.Start);
        Playlist playlist = queue.ToPlaylist();
        Assert.Equal([At("m/A/c.flac"), At("m/A/a.flac"), At("m/A/b.flac")], playlist.Items);
        Assert.Equal(At("m/A/c.flac"), playlist.Current);
        Assert.Null(playlist.PeekPrev);
        Assert.Equal(At("m/A/a.flac"), playlist.AutoAdvanceTarget);
    }

    [Fact]
    public void A_chosen_song_starts_the_album_there()
    {
        var songs = ThreeSongs();
        MusicQueue queue = MusicQueue.From(songs, songs[1])!;
        Assert.Equal((1, At("m/A/a.flac")), (queue.Start, queue.First));
        Playlist playlist = queue.ToPlaylist();
        Assert.Equal(1, playlist.CurrentIndex);
        Assert.Equal(3, playlist.Count);
        Assert.Equal(At("m/A/c.flac"), playlist.PeekPrev);
        Assert.Equal(At("m/A/b.flac"), playlist.PeekNext);
    }

    [Theory]
    [InlineData("book.m4b", false)]
    [InlineData("BOOK.M4B", false)]
    [InlineData("song.m4a", true)]
    [InlineData("song.mp3", true)]
    [InlineData("song.flac", true)]
    public void An_audiobook_goes_on_from_its_place_and_a_song_starts_over(string name, bool fromStart)
    {
        Write("m/A/0.flac");
        Write($"m/A/{name}");
        var songs = Library(At("m")).Songs;
        MusicQueue queue = MusicQueue.From(songs, songs.Single(song => song.Path == At($"m/A/{name}")))!;
        Assert.Equal(fromStart, queue.FromStart); // the chosen one decides, not the first of the list
    }

    [Fact]
    public void Nothing_to_play_is_no_queue()
    {
        var songs = ThreeSongs();
        Assert.Null(MusicQueue.From([]));
        Assert.Null(MusicQueue.From([songs[0]], songs[1]));
    }

    [Fact]
    public void An_empty_library_has_no_groups() =>
        Assert.All(Enum.GetValues<MusicView>(), view => Assert.Empty(MusicLibrary.Empty.Groups(view)));
}
