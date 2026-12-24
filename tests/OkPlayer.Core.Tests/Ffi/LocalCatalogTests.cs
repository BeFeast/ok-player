using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

public sealed class LocalCatalogTests : IDisposable
{
    private readonly MediaScratch _media = new();
    private readonly string _videos;

    public LocalCatalogTests()
    {
        _videos = Directory.CreateDirectory(_media.File("видео")).FullName;
        foreach (var name in new[] { "Episode.S01E10.mkv", "Episode.S01E2.mp4", "Feature.2021.1080p.mkv", "Album.flac" })
            File.WriteAllText(Path.Combine(_videos, name), "");
        File.WriteAllText(Path.Combine(_videos, "Feature.2021.1080p.nfo"), "<movie><title>Имя 🎬</title></movie>");
    }

    public void Dispose() => _media.Dispose();

    private string Video(string name) => Path.Combine(_videos, name);

    [LiveMpvFact]
    public void Folders_are_kept_and_scanned()
    {
        using (var catalog = new LocalCatalog(_media.File("profile")))
        {
            catalog.SetPrivate(false);
            var added = catalog.Add(_videos, online: false);
            Assert.Equal([new(_videos, Online: false, Available: true, Partial: false)], added.Folders);
            Assert.False(added.Partial);
            Assert.Equal(["Episode.S01E2.mp4", "Episode.S01E10.mkv", "Feature.2021.1080p.mkv"], added.Items.Select(item => item.Filename));
            Assert.Equal(
                new LocalVideo(Video("Feature.2021.1080p.mkv"), "Feature.2021.1080p.mkv", "Имя 🎬", LocalVideoKind.Movie, 2021, null, "2021 имя 🎬"),
                added.Items[2]);
            Assert.Equal(LocalVideoKind.Episode, added.Items[0].Kind);
            Assert.Null(added.Items[0].Year);
        }

        using var next = new LocalCatalog(_media.File("profile"));
        Assert.Equal(3, next.Scan().Items.Count);
        next.Check(Video("Episode.S01E2.mp4"));
        next.SetPrivate(false);
        var online = next.SetOnline(_videos, true);
        Assert.True(Assert.Single(online.Folders).Online);
        Assert.Equal("Feature", online.Items[2].LookupTitle);
        Assert.Empty(next.Remove(_videos).Folders);
        Assert.Empty(next.Scan().Items);
    }

    [LiveMpvFact]
    public void A_private_session_changes_nothing()
    {
        using var catalog = new LocalCatalog(_media.File("profile"));

        Assert.Contains("private", Assert.Throws<LocalCatalogException>(() => catalog.Add(_videos, false)).Message);
        catalog.SetPrivate(false);
        catalog.Add(_videos, true);
        catalog.SetPrivate(true);
        Assert.Contains("private", Assert.Throws<LocalCatalogException>(() => catalog.Remove(_videos)).Message);
        Assert.Contains("private", Assert.Throws<LocalCatalogException>(() => catalog.Details(Video("Feature.2021.1080p.mkv"))).Message);
        Assert.Single(catalog.Scan().Folders);
    }

    [LiveMpvFact]
    public void A_shell_that_reads_folders_itself_gets_only_the_list()
    {
        string profile = _media.File("profile"), settings = Path.Combine(profile, "library-folders.json");
        using (var catalog = new LocalCatalog(profile))
        {
            Assert.Empty(catalog.Folders());
            Assert.Contains("private", Assert.Throws<LocalCatalogException>(() => catalog.Choose(_videos)).Message);
            catalog.SetPrivate(false);
            Assert.Equal([new ChosenFolder(_videos, Online: false)], catalog.Choose(_videos));
            string inside = Directory.CreateDirectory(Path.Combine(_videos, "2024")).FullName;
            Assert.Contains("overlap", Assert.Throws<LocalCatalogException>(() => catalog.Choose(inside)).Message);
        }

        using var next = new LocalCatalog(profile);
        next.SetPrivate(false);
        Assert.Equal([new ChosenFolder(_videos, Online: false)], next.Folders());
        Assert.Empty(next.Forget(_videos));
        Assert.True(File.Exists(Video("Album.flac")));

        File.WriteAllText(settings, "{");
        Assert.Contains("not been changed", Assert.Throws<LocalCatalogException>(() => next.Folders()).Message);
        Assert.Throws<LocalCatalogException>(() => next.Choose(_videos));
        Assert.Equal("{", File.ReadAllText(settings));
    }

    [LiveMpvFact]
    public void What_the_core_refuses_is_explained()
    {
        using var catalog = new LocalCatalog(_media.File("profile"));
        catalog.SetPrivate(false);
        catalog.Add(_videos, false);

        Assert.Contains("overlap", Assert.Throws<LocalCatalogException>(() => catalog.Add(_videos, false)).Message);
        Assert.Throws<LocalCatalogException>(() => catalog.Add("relative", false));
        Assert.Throws<LocalCatalogException>(() => catalog.Check(Video("missing.mkv")));
        // The folder is not allowed online, so this does not touch the network.
        Assert.Throws<LocalCatalogException>(() => catalog.Details(Video("Feature.2021.1080p.mkv")));
        File.WriteAllText(Path.Combine(_media.File("profile"), "library-folders.json"), "{");
        Assert.Contains("not been changed", Assert.Throws<LocalCatalogException>(() => catalog.Scan()).Message);
    }

    [LiveMpvFact]
    public void Text_that_would_change_on_the_way_is_refused()
    {
        using var catalog = new LocalCatalog(_media.File("profile"));

        Assert.Throws<ArgumentException>("path", () => catalog.Add("/\ud800", false));
        Assert.Throws<ArgumentException>("path", () => catalog.Check(null!));
        Assert.Throws<ArgumentException>("configDirectory", () => new LocalCatalog("relative"));
        Assert.Throws<ArgumentException>("configDirectory", () => new LocalCatalog("/a\0"));
        Assert.Throws<ArgumentException>("path", () => LocalCatalog.IsEpisode("S01E01\ud800"));
    }

    [LiveMpvFact]
    public void An_episode_is_known_by_its_file_name()
    {
        Assert.True(LocalCatalog.IsEpisode("/Сериал/S01E01.mp4"));
        Assert.True(LocalCatalog.IsEpisode("/Show/Show - 2x03.mkv"));
        Assert.False(LocalCatalog.IsEpisode("/Show/S01E01/Film.mkv"));
        Assert.False(LocalCatalog.IsEpisode(""));
    }

    /// <summary>The lookup needs the internet, so the shape is checked on the JSON the core writes.</summary>
    [Fact]
    public void Details_are_understood()
    {
        var details = CoreJson.Decode("""{"details":{"overview":"О","cast":["A"],"poster":"AQI="}}""",
            LocalCatalogJson.Default.LocalDetailsReply).Details;
        Assert.Equal("О", details.Overview);
        Assert.Equal(["A"], details.Cast);
        Assert.Equal([1, 2], details.Poster);
        Assert.Null(CoreJson.Decode("""{"details":{"overview":"","cast":[]}}""",
            LocalCatalogJson.Default.LocalDetailsReply).Details.Poster);
    }

    [LiveMpvFact]
    public unsafe void Disposed_null_and_bad_utf8_are_refused()
    {
        var catalog = new LocalCatalog(_media.File("profile"));
        catalog.Dispose();
        catalog.Dispose();
        Assert.Throws<ObjectDisposedException>(() => catalog.Scan());
        Assert.Throws<ObjectDisposedException>(() => catalog.SetPrivate(true));

        using var none = new LocalCatalogHandle();
        LiveMpvMethods.okp_local_catalog_set_private(none, true);
        fixed (byte* bad = new byte[] { 0xFF, 0 }, root = Utf8Text.Encode(_media.Path, "root"), scan = "{\"action\":\"scan\"}\0"u8)
        {
            using var forNull = LiveMpvMethods.okp_local_catalog_new(null);
            using var forBad = LiveMpvMethods.okp_local_catalog_new(bad);
            Assert.True(forNull.IsInvalid && forBad.IsInvalid);
            using var live = LiveMpvMethods.okp_local_catalog_new(root);
            using var fromNone = LiveMpvMethods.okp_local_catalog_request(none, scan);
            using var ofNull = LiveMpvMethods.okp_local_catalog_request(live, null);
            Assert.True(fromNone.IsInvalid && ofNull.IsInvalid);
            using var ofBad = LiveMpvMethods.okp_local_catalog_request(live, bad);
            Assert.StartsWith("{\"error\":", ofBad.Read());
            Assert.False(LiveMpvMethods.okp_is_episode_path(null) || LiveMpvMethods.okp_is_episode_path(bad));
        }
    }
}
