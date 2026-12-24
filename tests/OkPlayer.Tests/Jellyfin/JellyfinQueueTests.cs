using OkPlayer.Core;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>Jellyfin titles in the player's queue: what they are called.</summary>
public sealed class JellyfinQueueTests
{
    private const string Song = "/music/song.flac";

    private static readonly JellyfinPlayback Film = new(FakeJellyfin.Stream, "Night", 0);

    private readonly JellyfinQueue _titles = new();

    [Fact]
    public async Task Up_next_and_its_search_know_a_title_by_its_name_and_never_show_the_address()
    {
        _titles.Remember(Film);
        var queue = new Playlist([Film.Stream, Song], Song, sort: false);
        var drop = new FolderDrop();
        var search = new QueueSearch((text, path) => drop.Matches(text, path, _titles.TitleOf(path))) { Rest = TimeSpan.Zero };
        var rows = new UpNextRows(search, _titles.TitleOf, _ => false);

        rows.Show(queue);
        Assert.Equal(["Night", "song"], rows.Select(row => row.Title));
        Assert.Equal(["Night", Song], rows.Select(row => row.Hint));
        Assert.Equal("Night", rows.TitleOf(Film.Stream));

        await search.Type("night");
        rows.Show(queue);
        Assert.Equal("Night", Assert.Single(rows).Title);
        await search.Type("jellyfin"); // the file name in the address
        rows.Show(queue);
        Assert.Empty(rows);
    }

    [Fact]
    public void Only_a_jellyfin_location_has_a_title_here()
    {
        Assert.Null(_titles.TitleOf(Song));
        Assert.Null(_titles.TitleOf("https://example.org/a.mkv"));
        Assert.Null(_titles.TitleOf(null));
        Assert.Equal("Jellyfin title", _titles.TitleOf(FakeJellyfin.Stream)); // one nobody here opened
    }
}
