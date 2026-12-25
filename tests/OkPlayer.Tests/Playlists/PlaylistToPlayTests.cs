using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Core.Playlists;

namespace OkPlayer.Tests.Playlists;

/// <summary>A saved playlist becoming a queue: the order, and what is not there now.</summary>
public sealed class PlaylistToPlayTests
{
    private static PlaylistEntry File(string name) => new(name, new PlaylistSource.Local($"/films/{name}.mkv"));

    private static PlaylistEntry Title(string name) =>
        new(name, new PlaylistSource.Jellyfin(new string('a', 64), Guid.NewGuid(), "e1"));

    private static PlaylistEntry Video(string name) =>
        new(name, new PlaylistSource.YouTube("https://www.youtube.com/watch?v=" + name.PadRight(11, '0')));

    private static PlaylistToPlay Play(PlaylistEntry[] entries, string missing = "", string away = "", int? start = null,
        string[]? streams = null, string? problem = null) =>
        PlaylistToPlay.Of("List", entries, [.. entries.Select(entry =>
                entry.Source is not PlaylistSource.Local ? EntryState.Unknown
                : missing.Contains(entry.Label) ? EntryState.Missing
                : away.Contains(entry.Label) ? EntryState.DriveAway : EntryState.Present)],
            streams is null ? null : new JellyfinPlaylist(Guid.NewGuid(), streams), problem, start);

    private static string[] Titles(PlaylistToPlay play) => [.. play.Items.Select(item => item.Title)];

    [Fact]
    public void It_starts_with_the_first_entry_and_keeps_the_saved_order()
    {
        var play = Play([File("c"), Video("v"), Title("t"), File("a")], streams: ["okpjellyfin://1/Jellyfin.mkv"]);

        Assert.Equal(["c", "v", "t", "a"], Titles(play));
        Assert.Null(play.Notice);
        var queue = play.ToPlaylist();
        Assert.Equal(["/films/c.mkv", "https://www.youtube.com/watch?v=v0000000000", "okpjellyfin://1/Jellyfin.mkv", "/films/a.mkv"],
            queue.Items);
        Assert.Equal(0, queue.CurrentIndex);
    }

    [Fact]
    public void Missing_files_are_skipped_and_said_and_the_rest_plays()
    {
        var play = Play([File("a"), File("b"), File("c"), File("d")], missing: "a", away: "c");
        Assert.Equal(["b", "d"], Titles(play));
        Assert.Equal("b", play.First.Title);
        Assert.Equal("Skipped 2 files that cannot be found now.", play.Notice);
    }

    [Fact]
    public void The_chosen_entry_plays_or_says_why_not()
    {
        PlaylistEntry[] entries = [File("a"), File("b"), File("c")];
        var play = Play(entries, missing: "a", start: 2);
        Assert.Equal(("c", 2), (play.First.Title, play.Items.Count));
        Assert.Equal(1, play.ToPlaylist().CurrentIndex);

        Assert.Contains("moved or deleted", Assert.Throws<PlaylistProblem>(() => Play(entries, missing: "b", start: 1)).Message);
        Assert.Contains("not connected", Assert.Throws<PlaylistProblem>(() => Play(entries, away: "b", start: 1)).Message);
    }

    [Fact]
    public void Without_jellyfin_the_files_still_play()
    {
        var play = Play([Title("t"), File("a")], problem: "Could not reach Jellyfin.");
        Assert.Equal(["a"], Titles(play));
        Assert.Equal("Skipped 1 title from Jellyfin. Could not reach Jellyfin.", play.Notice);
        Assert.Equal("Could not reach Jellyfin.",
            Assert.Throws<PlaylistProblem>(() => Play([Title("t")], problem: "Could not reach Jellyfin.")).Message);
    }

    [Fact]
    public void A_title_the_server_no_longer_has_is_skipped_and_the_others_keep_their_streams()
    {
        var title = Title("t");
        var play = Play([Title("gone"), title, File("a")],
            streams: ["okpjellyfin://1/Unavailable", "okpjellyfin://2/Jellyfin.mkv"]);
        Assert.Equal([new("okpjellyfin://2/Jellyfin.mkv", "t", ((PlaylistSource.Jellyfin)title.Source).Item), new("/films/a.mkv", "a")], play.Items);
        Assert.Contains("1 title", play.Notice);
    }

    [Fact]
    public void An_entry_saved_twice_does_not_send_the_queue_round_in_circles()
    {
        PlaylistEntry[] entries = [File("a"), File("b"), File("a"), File("c")];
        var queue = Play(entries).ToPlaylist();
        Assert.Equal("/films/b.mkv", queue.Next());
        Assert.Equal("/films/c.mkv", queue.Next());
        Assert.Null(queue.Next());
        Assert.Equal("a", Play(entries, start: 2).First.Title);
    }

    [Fact]
    public void A_playlist_with_nothing_to_open_says_so() =>
        Assert.Contains("Nothing", Assert.Throws<PlaylistProblem>(() => Play([File("a")], missing: "a")).Message);

    [Fact]
    public void A_drive_that_is_away_is_asked_for_once_and_told_from_a_missing_file()
    {
        PlaylistEntry At(string path) => new(path, new PlaylistSource.Local(path));
        var folders = new List<string>();
        var files = new List<string>();

        var states = PlaylistFiles.Look([At("X:a"), At("Y:b"), At("X:c"), Video("v"), At("Y:d")],
            path => { files.Add(path); return path == "Y:b"; },
            root => { folders.Add(root); return root == "Y:"; }, path => path[..2]);

        Assert.Equal([EntryState.DriveAway, EntryState.Present, EntryState.DriveAway, EntryState.Unknown, EntryState.Missing], states);
        Assert.Equal(["X:", "Y:"], folders);
        Assert.Equal(["Y:b", "Y:d"], files);
    }
}
