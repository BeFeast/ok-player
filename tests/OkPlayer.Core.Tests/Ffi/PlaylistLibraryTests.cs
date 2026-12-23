using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Saved playlists, written and read back by the real library.</summary>
public sealed class PlaylistLibraryTests : IDisposable
{
    private const string Page = "https://www.youtube.com/playlist?list=PL1234567890";

    private readonly string _profile = Directory.CreateTempSubdirectory("okp-playlists-").FullName;

    public void Dispose() => Directory.Delete(_profile, recursive: true);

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
