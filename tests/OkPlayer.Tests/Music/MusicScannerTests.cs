using OkPlayer.Core;
using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

public sealed class MusicScannerTests : MusicFiles
{
    private static IEnumerable<string> Names(MusicScan scan) => scan.Tracks.Select(track => Path.GetFileName(track.Path));

    [Fact]
    public void Every_audio_format_is_found_and_nothing_else()
    {
        foreach (string extension in MediaFormats.AudioExtensions)
            Write($"all/song{extension}");
        foreach (string other in (string[])["film.mkv", "film.mp4", "cover.jpg", "notes.txt", "list.m3u", "words.lrc", "mp3", "._song.mp3"])
            Write($"all/{other}");
        Write("all/deeper/LOUD.FLAC");

        MusicScan scan = Scan(At("all"));
        Assert.Equal(MediaFormats.AudioExtensions.Count + 1, scan.Tracks.Count);
        Assert.All(scan.Tracks, track => Assert.True(MediaFormats.IsAudio(track.Path)));
        Assert.Contains("LOUD.FLAC", Names(scan));
        Assert.DoesNotContain("._song.mp3", Names(scan));
        Assert.Empty(scan.Unread);
    }

    [Theory]
    [InlineData(".flac")]
    [InlineData(".mp3")]
    [InlineData(".m4a")]
    [InlineData(".aac")]
    [InlineData(".ogg")]
    [InlineData(".opus")]
    [InlineData(".wav")]
    [InlineData(".wma")]
    [InlineData(".aiff")]
    public void The_usual_formats_are_music(string extension)
    {
        Write($"a/song{extension}");
        Assert.Single(Scan(At("a")).Tracks);
    }

    [Fact]
    public void Songs_come_in_natural_order()
    {
        foreach (string name in (string[])["10.mp3", "2.mp3", "1.mp3"])
            Write($"a/{name}");
        Assert.Equal(["1.mp3", "2.mp3", "10.mp3"], Names(Scan(At("a"))));
    }

    [Fact]
    public void Folders_below_the_limit_are_not_read()
    {
        Write("a/0.mp3");
        Write("a/x/1.mp3");
        Write("a/x/x/2.mp3");
        Assert.Equal(["0.mp3", "1.mp3"], Names(new MusicScanner { MaxDepth = 1 }.Scan([At("a")])));
        Assert.Equal(3, Scan(At("a")).Tracks.Count);
    }

    [Fact]
    public void Folders_inside_each_other_list_a_song_once()
    {
        Write("a/x/x/1.mp3");
        Assert.Single(Scan(At("a"), At("a/x")).Tracks);
        Assert.Single(Scan(At("a/x"), At("a")).Tracks);
        // The inner one reaches deeper than the outer one, whichever comes first.
        var shallow = new MusicScanner { MaxDepth = 1 };
        Assert.Single(shallow.Scan([At("a"), At("a/x")]).Tracks);
        Assert.Single(shallow.Scan([At("a/x"), At("a")]).Tracks);
    }

    [FolderLinkFact]
    public void A_link_back_up_does_not_repeat_the_songs()
    {
        Write("a/x/1.mp3");
        Assert.True(Link(At("a/x/back"), At("a")));
        Assert.True(Directory.Exists(At("a/x/back/x")));
        MusicScan scan = Scan(At("a"));
        Directory.Delete(At("a/x/back")); // the link alone: deleting a tree with a junction in it takes more rights
        Assert.Equal(["1.mp3"], Names(scan));
        Assert.Empty(scan.Unread);
    }

    /// <summary>A junction on Windows, which needs no rights, and a symbolic link elsewhere.</summary>
    internal static bool Link(string link, string target)
    {
        if (!OperatingSystem.IsWindows())
            return Directory.CreateSymbolicLink(link, target).Exists;
        using var made = System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo("cmd.exe", $"/c mklink /J \"{link}\" \"{target}\"")
        {
            CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true,
        })!;
        made.WaitForExit();
        return made.ExitCode == 0;
    }

    [Fact]
    public void A_missing_music_folder_is_reported_and_the_others_are_read()
    {
        Write("a/1.mp3");
        MusicScan scan = Scan(At("gone"), At("a"));
        Assert.Equal(["1.mp3"], Names(scan));
        Assert.Equal([At("gone")], scan.Unread);
    }

    /// <summary>A scanner whose disk refuses some folders, after their first entry.</summary>
    private MusicScanner Refusing(Exception error, params string[] folders)
    {
        IEnumerable<FileSystemInfo> List(string folder)
        {
            bool refuse = folders.Contains(folder);
            foreach (var entry in new DirectoryInfo(folder).EnumerateFileSystemInfos().OrderBy(entry => entry.Name))
            {
                yield return entry;
                if (refuse)
                    throw error;
            }
        }
        return new MusicScanner { List = List };
    }

    [Fact]
    public void A_folder_that_does_not_open_keeps_what_was_known_in_it()
    {
        Write("a/closed/1.mp3", Flac("TITLE=First"));
        Write("a/closed/2.mp3", Flac("TITLE=Second"));
        Write("a/closed/sub/3.mp3");
        Write("a/open/4.mp3");
        Write("a/open/5.mp3");
        MusicScan before = Scan(At("a"));
        File.Delete(At("a/open/5.mp3"));

        foreach (Exception error in (Exception[])[new UnauthorizedAccessException(), new IOException()])
        {
            MusicScan scan = Refusing(error, At("a/closed")).Scan([At("a")], before);
            Assert.Equal([At("a/closed")], scan.Unread);
            Assert.Equal(["1.mp3", "2.mp3", "3.mp3", "4.mp3"], Names(scan)); // the deleted one is gone
            Assert.Equal("Second", scan.Tracks[1].Tags.Title);
        }
        // Without an earlier scan there is what could be read.
        Assert.Equal(["1.mp3", "4.mp3"], Names(Refusing(new IOException(), At("a/closed")).Scan([At("a")])));
    }

    [Fact]
    public void A_drive_that_is_away_keeps_its_songs_until_the_folder_is_taken_off()
    {
        Write("usb/1.mp3");
        Write("a/2.mp3");
        MusicScan before = Scan(At("usb"), At("a"));
        Directory.Move(At("usb"), At("away"));
        MusicScan now = new MusicScanner().Scan([At("usb"), At("a")], before);
        Assert.Equal(["2.mp3", "1.mp3"], Names(now));
        Assert.Equal([At("usb")], now.Unread);
        Assert.Equal(["2.mp3"], Names(new MusicScanner().Scan([At("a")], now)));
    }

    [Fact]
    public void A_deleted_subfolder_is_simply_gone()
    {
        Write("a/x/1.mp3");
        Write("a/2.mp3");
        MusicScan before = Scan(At("a"));
        MusicScan now = Refusing(new DirectoryNotFoundException(), At("a/x")).Scan([At("a")], before);
        Assert.Empty(now.Unread);
        Directory.Delete(At("a/x"), recursive: true);
        Assert.Equal(["2.mp3"], Names(new MusicScanner().Scan([At("a")], before)));
    }

    [Fact]
    public void Only_new_and_changed_files_are_opened_again()
    {
        Write("a/1.flac", Flac("TITLE=One"));
        Write("a/2.flac", Flac("TITLE=Two"));
        MusicScan before = Scan(At("a"));
        Write("a/2.flac", Flac("TITLE=Two again"));
        Write("a/3.flac", Flac("TITLE=Three"));
        var read = new System.Collections.Concurrent.ConcurrentBag<string>();
        MusicScan now = new MusicScanner
        {
            ReadTags = path => { read.Add(Path.GetFileName(path)); return MusicTagReader.Read(path); },
        }.Scan([At("a")], before);
        Assert.Equal(["2.flac", "3.flac"], read.Order());
        Assert.Equal(["One", "Two again", "Three"], now.Tracks.Select(track => track.Tags.Title));
    }

    [Fact]
    public void A_file_that_is_only_in_the_cloud_is_listed_but_not_opened()
    {
        if (!OperatingSystem.IsWindows())
            return; // the attribute exists there only
        string path = Write("a/01 - Cloud.flac", Flac("TITLE=Downloaded"));
        File.SetAttributes(path, FileAttributes.Offline);
        MusicTrack track = Assert.Single(new MusicScanner { ReadTags = _ => throw new InvalidOperationException("opened") }.Scan([At("a")]).Tracks);
        Assert.Null(track.Tags.Title);
        File.SetAttributes(path, FileAttributes.Normal);
        Assert.Equal("Downloaded", new MusicScanner().Scan([At("a")], new MusicScan([track], [])).Tracks[0].Tags.Title);
    }

    [Fact]
    public void A_cancelled_scan_has_no_result()
    {
        Write("a/1.mp3");
        Write("a/2.mp3");
        using var cancel = new CancellationTokenSource();
        Assert.ThrowsAny<OperationCanceledException>(() =>
            new MusicScanner().Scan([At("a")], found: _ => cancel.Cancel(), cancel: cancel.Token));
    }

    [WindowsFact]
    public void Whether_a_file_is_on_this_computer_reaches_its_song()
    {
        string cloud = Write("a/1.flac", Flac("TITLE=Cloud"));
        Write("a/2.flac", Flac("TITLE=Here"));
        MusicScan before = Scan(At("a"));
        Assert.All(new MusicLibrary(before.Tracks).Songs, song => Assert.True(song.OnThisComputer));
        File.SetAttributes(cloud, FileAttributes.Offline);
        // Its tags are known from before; that does not make it a local file.
        MusicScan now = new MusicScanner().Scan([At("a")], before);
        Assert.Equal([("Cloud", false), ("Here", true)], new MusicLibrary(now.Tracks).Songs.Select(song => (song.Title, song.OnThisComputer)));
    }

    [WindowsFact]
    public void A_picture_that_is_only_in_the_cloud_is_told_from_one_that_is_here()
    {
        string cloud = Write("a/cover.jpg"), here = Write("a/folder.jpg");
        File.SetAttributes(cloud, FileAttributes.Offline);
        Assert.Equal([("cover.jpg", false), ("folder.jpg", true)], new DirectoryInfo(At("a")).EnumerateFiles().OrderBy(file => file.Name)
            .Select(file => (file.Name, MusicScanner.IsOnThisComputer(file))));
        Assert.False(MusicScanner.IsOnThisComputer(cloud));
        Assert.True(MusicScanner.IsOnThisComputer(here));
        Assert.False(MusicScanner.IsOnThisComputer(At("a/gone.jpg")));
        File.SetAttributes(cloud, FileAttributes.Normal);
    }
}

/// <summary>A fact about links to folders; skipped where this account may not make them.</summary>
public sealed class FolderLinkFactAttribute : FactAttribute
{
    public FolderLinkFactAttribute()
    {
        string folder = Directory.CreateTempSubdirectory("okplayer-link-").FullName;
        string link = Path.Combine(folder, "link");
        try
        {
            if (!MusicScannerTests.Link(link, Directory.CreateDirectory(Path.Combine(folder, "target")).FullName))
                Skip = "Links to folders are not allowed here";
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { Skip = "Links to folders are not allowed here"; }
        if (Directory.Exists(link))
            Directory.Delete(link); // the link alone
        Directory.Delete(folder, recursive: true);
    }
}
