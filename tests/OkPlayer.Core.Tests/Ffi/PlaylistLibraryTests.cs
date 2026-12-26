using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Saved playlists, written and read back by the real library.</summary>
public sealed class PlaylistLibraryTests : IDisposable
{
    private const string Page = "https://www.youtube.com/playlist?list=PL1234567890";

    private readonly string _profile = Directory.CreateTempSubdirectory("okp-playlists-").FullName;

    public void Dispose() => TestFolder.Delete(_profile);

    private PlaylistLibrary Library => new(_profile);

    private PlaylistEntry LocalFile(string name = "Фильм 🎬.mkv") =>
        new("Фильм", new PlaylistSource.Local(Path.Combine(_profile, name)));

    private static PlaylistLibraryError Fails(Action request) =>
        Assert.Throws<PlaylistLibraryException>(request).Error;

    [Fact]
    public void Every_kind_of_playlist_and_source_round_trips()
    {
        PlaylistEntry[] entries =
        [
            LocalFile(),
            new("Clip", new PlaylistSource.YouTube("https://www.youtube.com/watch?v=dQw4w9WgXcQ")),
            new("Film", new PlaylistSource.Jellyfin(new string('a', 64), Guid.NewGuid(), "edition-1")),
            LocalFile(),
        ];
        Assert.Empty(Library.Load());

        var original = Library.SaveOriginal("Плейлист \"A\"", Page + "&index=3");
        var snapshot = Library.SaveSnapshot("Queue", entries);

        var saved = Library.Load();
        Assert.Equal([original, snapshot], saved.Select(playlist => playlist.Id));
        Assert.Equal(["Плейлист \"A\"", "Queue"], saved.Select(playlist => playlist.Label));
        Assert.Equal(new PlaylistContent.Original(Page), saved[0].Content);
        Assert.Equal(entries, Assert.IsType<PlaylistContent.Snapshot>(saved[1].Content).Entries);
    }

    [Fact]
    public void A_copy_can_be_replaced_and_removed()
    {
        var id = Library.SaveSnapshot("Queue", [LocalFile("a.mkv"), LocalFile("b.mkv")]);

        Library.ReplaceSnapshot(id, [LocalFile("b.mkv")]);
        var content = Assert.IsType<PlaylistContent.Snapshot>(Assert.Single(Library.Load()).Content);
        Assert.Equal([LocalFile("b.mkv")], content.Entries);

        Library.Remove(id);
        Assert.Empty(Library.Load());
    }

    [Fact]
    public void A_renamed_playlist_keeps_its_id_its_place_and_its_content()
    {
        var first = Library.SaveSnapshot("Queue", [LocalFile()]);
        Library.SaveOriginal("Original", Page);

        Library.Rename(first, "Вечер");

        var saved = Library.Load();
        Assert.Equal((first, "Вечер"), (saved[0].Id, saved[0].Label));
        Assert.Equal([LocalFile()], Assert.IsType<PlaylistContent.Snapshot>(saved[0].Content).Entries);
        Assert.Equal("Original", saved[1].Label);
        Assert.Equal(PlaylistLibraryError.InvalidInput, Fails(() => Library.Rename(first, "https://example.org")));
        Assert.Equal(PlaylistLibraryError.Missing, Fails(() => Library.Rename(Guid.NewGuid(), "Lost")));
        Assert.Equal("Вечер", Library.Load()[0].Label);
    }

    [Fact]
    public void Entries_a_save_would_be_refused_for_are_known_before()
    {
        PlaylistEntry[] entries =
        [
            LocalFile(),
            new("Relative", new PlaylistSource.Local("a.mkv")),
            new("Clip", new PlaylistSource.YouTube("https://youtu.be/dQw4w9WgXcQ?si=1")),
            LocalFile() with { Label = "https://example.org/a" },
            new("Stream", new PlaylistSource.YouTube("https://example.org/a.mp4")),
        ];
        Assert.Equal([1, 3, 4], Library.RefusedEntries(entries));
        Assert.False(File.Exists(Path.Combine(_profile, "playlists.json")));
        Library.SaveSnapshot("Rest", [entries[0], entries[2]]);
    }

    [Fact]
    public void A_playlist_may_hold_a_file_on_a_share_and_none_of_a_device()
    {
        if (!OperatingSystem.IsWindows())
            return; // a share has no such name elsewhere
        PlaylistEntry[] entries =
        [
            new("Share", new PlaylistSource.Local(@"\\nas.invalid\films\a.mkv")),
            new("Device", new PlaylistSource.Local(@"\\?\C:\films\a.mkv")),
            new("Pipe", new PlaylistSource.Local(@"\\nas.invalid\pipe\a.mkv")),
        ];
        Assert.Equal([1, 2], Library.RefusedEntries(entries));
        Library.SaveSnapshot("Films", [entries[0]]); // and the server is not asked
        var saved = Assert.IsType<PlaylistContent.Snapshot>(Assert.Single(Library.Load()).Content);
        Assert.Equal(entries[0], Assert.Single(saved.Entries));
    }

    [Fact]
    public void A_library_in_use_refuses_an_edit_and_loses_nothing()
    {
        var id = Library.SaveSnapshot("Queue", [LocalFile()]);
        var file = Path.Combine(_profile, "playlists.json");
        var before = File.ReadAllText(file);

        using (File.Open(Path.Combine(_profile, "playlists.lock"), FileMode.Open, FileAccess.ReadWrite, FileShare.None))
        {
            Assert.Equal(PlaylistLibraryError.Unavailable, Fails(() => Library.Rename(id, "New")));
            Assert.Equal(PlaylistLibraryError.Unavailable, Fails(() => Library.Remove(id)));
        }
        if (OperatingSystem.IsWindows())
            using (File.Open(file, FileMode.Open, FileAccess.Read, FileShare.Read)) // a backup or a virus scanner
                Assert.Equal(PlaylistLibraryError.Unavailable, Fails(() => Library.Remove(id)));

        Assert.Equal(before, File.ReadAllText(file));
        Assert.Equal(["playlists.json", "playlists.lock"], Directory.GetFiles(_profile).Select(Path.GetFileName).Order());
        Library.Rename(id, "New");
    }

    [Fact]
    public void Refused_requests_say_why_and_change_nothing()
    {
        var id = Library.SaveOriginal("Original", Page);
        var before = File.ReadAllText(Path.Combine(_profile, "playlists.json"));

        Assert.Equal(PlaylistLibraryError.InvalidInput, Fails(() => Library.SaveOriginal("Film", "file:///a.mkv")));
        Assert.Equal(PlaylistLibraryError.InvalidInput, Fails(() => Library.SaveOriginal("token=1", Page)));
        Assert.Equal(PlaylistLibraryError.InvalidInput, Fails(() => Library.SaveSnapshot("Empty", [])));
        Assert.Equal(PlaylistLibraryError.InvalidInput, Fails(() => Library.SaveSnapshot("Null", [null!])));
        Assert.Equal(PlaylistLibraryError.InvalidInput,
            Fails(() => Library.SaveSnapshot("Relative", [new("a", new PlaylistSource.Local("a.mkv"))])));
        Assert.Equal(PlaylistLibraryError.InvalidInput, Fails(() => Library.ReplaceSnapshot(id, [LocalFile()])));
        Assert.Equal(PlaylistLibraryError.Missing, Fails(() => Library.ReplaceSnapshot(Guid.NewGuid(), [LocalFile()])));
        Assert.Equal(PlaylistLibraryError.Missing, Fails(() => Library.Remove(Guid.NewGuid())));

        Assert.Equal(before, File.ReadAllText(Path.Combine(_profile, "playlists.json")));
    }

    [Fact]
    public void A_damaged_library_blocks_edits_and_an_unwritable_one_is_unavailable()
    {
        var file = Path.Combine(_profile, "playlists.json");
        File.WriteAllText(file, "[1, []]");
        Assert.Equal(PlaylistLibraryError.InvalidData, Fails(() => Library.Load()));
        Assert.Equal(PlaylistLibraryError.InvalidData, Fails(() => Library.SaveOriginal("Film", Page)));
        Assert.Equal("[1, []]", File.ReadAllText(file));

        File.Delete(file);
        Directory.CreateDirectory(Path.Combine(_profile, "blocked"));
        File.WriteAllText(Path.Combine(_profile, "blocked", "file"), "");
        Assert.Equal(PlaylistLibraryError.Unavailable,
            Fails(() => new PlaylistLibrary(Path.Combine(_profile, "blocked", "file", "profile")).SaveOriginal("Film", Page)));
    }

    [Fact]
    public void Text_that_would_change_on_the_way_is_refused()
    {
        Assert.Throws<ArgumentException>("entries", () => Library.SaveSnapshot("Queue", [LocalFile("\ud800.mkv")]));
        Assert.Throws<ArgumentException>("entries", () => Library.SaveSnapshot("Queue", [new("a", null!)]));
        Assert.Throws<ArgumentException>("label", () => Library.SaveOriginal("\udc00", Page));
        Assert.Throws<ArgumentNullException>("url", () => Library.SaveOriginal("Film", null!));
        Assert.Throws<ArgumentException>("profileDirectory", () => new PlaylistLibrary("relative"));
        Assert.Throws<ArgumentException>("profileDirectory", () => new PlaylistLibrary(""));
        Assert.Empty(Library.Load());
    }

    [Fact]
    public unsafe void The_library_itself_refuses_null_and_relative_directories_and_unknown_fields()
    {
        OkpCore.EnsureLoaded();
        fixed (byte* directory = Utf8Text.Encode(_profile, "profile"), relative = "relative\0"u8,
               load = "{\"op\":\"load\"}\0"u8, extra = "{\"op\":\"load\",\"extra\":1}\0"u8)
        {
            using var noDirectory = NativeMethods.okp_playlist_library_request(null, load);
            using var noRequest = NativeMethods.okp_playlist_library_request(directory, null);
            using var badDirectory = NativeMethods.okp_playlist_library_request(relative, load);
            using var badRequest = NativeMethods.okp_playlist_library_request(directory, extra);
            Assert.True(noDirectory.IsInvalid);
            Assert.True(noRequest.IsInvalid);
            Assert.True(badDirectory.IsInvalid);
            Assert.Equal("""{"error":"invalidInput"}""", badRequest.Read());
        }
    }
}
