using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Library;

namespace OkPlayer.Tests.Library;

/// <summary>The chosen folders on a file system in memory. A test that waits does so for an event, never for a time.</summary>
public sealed class FolderLibraryTests : IDisposable
{
    private sealed class Chosen : IChosenFolders
    {
        public List<ChosenFolder> List { get; } = [];
        public string? Broken { get; set; }
        public bool Private { get; private set; }
        public bool Disposed { get; private set; }

        public IReadOnlyList<ChosenFolder> Folders() => Broken is null ? [.. List] : throw new LocalCatalogException(Broken);

        public IReadOnlyList<ChosenFolder> Choose(string path) => Change(() => List.Add(new ChosenFolder(path, false)));

        public IReadOnlyList<ChosenFolder> Forget(string path) => Change(() => List.RemoveAll(folder => folder.Path == path));

        public void SetPrivate(bool enabled) => Private = enabled;

        public void Dispose() => Disposed = true;

        private IReadOnlyList<ChosenFolder> Change(Action change)
        {
            Folders();
            if (Private)
                throw new LocalCatalogException("private");
            change();
            return Folders();
        }
    }

    private static readonly TimeSpan Forever = TimeSpan.FromMinutes(1); // only a broken test takes this long

    private readonly FakeFolderFiles _files = new();
    private readonly Chosen _chosen = new();
    private readonly List<FolderLibrary> _opened = [];

    public void Dispose()
    {
        _files.Dispose();
        _opened.ForEach(library => library.Dispose());
    }

    private FolderLibrary Open(TimeSpan? patience = null, bool isPrivate = false)
    {
        var library = new FolderLibrary(() => _chosen, isPrivate, _files, new Patience(), new FolderScan { RootPatience = patience ?? Forever });
        _opened.Add(library);
        return library;
    }

    private async Task<FolderLibrary> OpenAsync(params string[] folders)
    {
        _chosen.List.AddRange(folders.Select(folder => new ChosenFolder(_files[folder], false)));
        var library = Open();
        await library.ReloadAsync();
        await Until(library, IsRead);
        return library;
    }

    private static bool IsRead(FolderLibrary library) =>
        library.Folders.All(folder => folder.State is not (FolderState.Waiting or FolderState.Reading));

    private static async Task Until(FolderLibrary library, Func<FolderLibrary, bool> isSo)
    {
        var changed = new SemaphoreSlim(0);
        void Count() => changed.Release();
        library.Changed += Count;
        while (!isSo(library))
            Assert.True(await changed.WaitAsync(Forever), "It never came to that");
        library.Changed -= Count;
    }

    private FolderPage Page(FolderLibrary library, string folder, string? level = null) =>
        library.Page(new LibraryPlace(_files[folder], level is null ? null : _files[level]));

    private static string[] Names(FolderPage page) => [.. page.Rows.Select(row => row.Name)];

    private FolderState State(FolderLibrary library, string folder) =>
        library.Folders.Single(row => row.Path == _files[folder]).State;

    [Fact]
    public async Task A_folder_shows_its_subfolders_and_then_its_videos()
    {
        _files.Folder("films", "ep10.mkv", "ep2.mkv", "song.mp3", "notes.txt", "._ep2.mkv")
            .Folder("films/Show", "s1.mkv").Folder("films/Show/Season 1", "a.mkv", "b.mkv").Folder("films/Empty")
            .Folder("films/$RECYCLE.BIN", "deleted.mkv");
        var library = await OpenAsync("films");

        var top = Page(library, "films");
        Assert.Equal(["Show", "ep2.mkv", "ep10.mkv"], Names(top));
        Assert.Equal(5, top.Videos);
        Assert.Equal("3 videos", top.Rows[0].Detail);
        Assert.Equal(["Season 1", "s1.mkv"], Names(Page(library, "films", "films/Show")));
        Assert.Equal(["a.mkv", "b.mkv"], Names(Page(library, "films", "films/Show/Season 1")));
        Assert.Equal("5 videos", LibraryText.Caption(Assert.Single(library.Folders)));
    }

    [Fact]
    public async Task The_way_up_ends_at_the_chosen_folder()
    {
        _files.Folder("films").Folder("films/Show").Folder("films/Show/Season 1", "a.mkv");
        var library = await OpenAsync("films");
        string shown = Assert.Single(library.Folders).Shown;

        var place = new LibraryPlace(_files["films"], _files["films/Show/Season 1"]);
        var above = place.Up(shown);
        Assert.Equal(_files["films/Show"], above?.Level);
        var top = above?.Up(shown);
        Assert.Equal(new LibraryPlace(_files["films"]), top);
        Assert.Null(top?.Up(shown));
    }

    [Fact]
    public async Task A_search_finds_names_of_videos_and_subfolders_in_every_folder()
    {
        _files.Folder("films", "Night.mkv", "Day.mkv").Folder("films/Dark").Folder("films/Dark/Season 1", "e1.mkv")
            .Folder("night", "other.mkv").Link("night/again", "films/Night.mkv");
        var library = await OpenAsync("films", "night");

        FolderPage Find(string text) => library.Page(new LibraryPlace(null, Query: text));
        Assert.Equal(["Night.mkv"], Names(Find("night"))); // not all of the folder that is called so
        var row = Assert.Single(Find("dark E1").Rows);
        Assert.Equal(("e1.mkv", "films \u203A Dark \u203A Season 1"), (row.Name, row.Detail));
        Assert.Empty(Find("nothing").Rows);
    }

    [Fact]
    public async Task A_silent_folder_is_unavailable_and_holds_up_no_other()
    {
        _files.Folder("away", "a.mkv").Folder("here", "b.mkv").Silence("away");
        _chosen.List.AddRange([new(_files["away"], false), new(_files["here"], false)]);
        var read = new System.Collections.Concurrent.ConcurrentQueue<string>();
        _files.Listing = read.Enqueue;
        var library = Open();

        await library.ReloadAsync();
        await Until(library, it => State(it, "here") == FolderState.Ready);
        Assert.Equal(FolderState.Waiting, State(library, "away")); // it still has all its time
        Assert.Equal(["b.mkv"], Names(Page(library, "here")));
        // Its thread may be slower to start than all of the other folder was.
        await Task.Run(() => Assert.True(SpinWait.SpinUntil(() => _files.AskedSilent > 0, Forever)));

        // Asked again meanwhile, it is not given a second thread to hold.
        await library.ReloadAsync();
        await Until(library, it => State(it, "here") == FolderState.Ready);
        Assert.Equal(1, _files.AskedSilent);
        _files.Wake();
        await Until(library, IsRead);
        Assert.Equal(["a.mkv"], Names(Page(library, "away")));
        Assert.Single(read, _files["away"]); // nor by one that came after the wait
    }

    [Fact]
    public async Task A_folder_that_never_answers_is_not_called_empty()
    {
        _files.Folder("away", "a.mkv").Silence("away");
        _chosen.List.Add(new(_files["away"], false));
        var library = Open(TimeSpan.FromMilliseconds(50));

        await library.ReloadAsync();
        await Until(library, IsRead);

        var folder = Assert.Single(library.Folders);
        Assert.Equal("Unavailable", LibraryText.Caption(folder));
        Assert.Contains("Connect its disk", LibraryText.Empty(folder.State));
    }

    [Fact]
    public async Task What_was_found_stays_listed_as_unavailable_while_its_disk_is_away()
    {
        _files.Folder("films", "a.mkv").Folder("films/2024", "b.mkv");
        var library = await OpenAsync("films");

        _files.Fail("films", new DriveNotFoundException());
        _files.Forget("films");
        await library.ReloadAsync();
        await Until(library, IsRead);

        Assert.Equal("Unavailable \u00B7 2 videos", LibraryText.Caption(Assert.Single(library.Folders)));
        var page = Page(library, "films");
        Assert.Equal(["2024", "a.mkv"], Names(page));
        Assert.All(page.Rows, row => Assert.False(row.Available));
        Assert.Equal("Unavailable \u00B7 1 video", page.Rows[0].Detail);
    }

    [Theory]
    [InlineData(typeof(DirectoryNotFoundException), FolderState.Missing)]
    [InlineData(typeof(UnauthorizedAccessException), FolderState.Denied)]
    [InlineData(typeof(DriveNotFoundException), FolderState.Unavailable)]
    public async Task Why_a_folder_does_not_open_is_said(Type fault, FolderState state)
    {
        _files.Fail("films", (Exception)Activator.CreateInstance(fault)!);

        Assert.Equal(state, State(await OpenAsync("films"), "films"));
    }

    [Fact]
    public async Task A_link_that_does_not_open_is_shown_where_it_is()
    {
        _files.Folder("films", "a.mkv").Folder("films/Show").Link("films/Show/nas", "nas")
            .Fail("films/Show/nas", new IOException()).Link("films/gone", "nowhere").Fail("films/gone", new FileNotFoundException())
            .Folder("films/own").Fail("films/own", new UnauthorizedAccessException());
        var library = await OpenAsync("films");

        Assert.Equal(FolderState.Partial, State(library, "films"));
        var rows = Page(library, "films").Rows;
        Assert.Equal(["gone", "own", "Show", "a.mkv"], rows.Select(row => row.Name));
        Assert.Equal([LibraryRowKind.Closed, LibraryRowKind.Closed, LibraryRowKind.Folder, LibraryRowKind.Video], rows.Select(row => row.Kind));
        Assert.Equal(["The original is no longer there", "No access", "Some of it could not be read", ""], rows.Select(row => row.Detail));
        Assert.Equal("Unavailable", Assert.Single(Page(library, "films", "films/Show").Rows).Detail);
    }

    [Fact]
    public async Task Links_in_a_circle_list_every_video_once()
    {
        _files.Folder("films", "a.mkv").Folder("films/Show", "b.mkv").Link("films/Show/up", "films").Link("films/self", "films");
        var read = new System.Collections.Concurrent.ConcurrentQueue<string>();
        _files.Listing = read.Enqueue;
        var library = await OpenAsync("films");

        Assert.Equal([_files["films"], _files["films/Show"]], read); // each once
        Assert.Equal(2, Page(library, "films").Videos);
        Assert.Equal(["b.mkv"], Names(Page(library, "films", "films/Show")));
    }

    [Fact]
    public async Task A_shortcut_leads_only_to_servers_of_the_chosen_folders()
    {
        _files.Folder("films").Link("films/Stranger.lnk", "strange", server: "stranger").Folder("strange", "s.mkv")
            .Link("films/Known.lnk", "known", server: "nas").Folder("known", "k.mkv")
            .On(@"\\nas\share", "nas").Folder("nas", "n.mkv");
        var library = await OpenAsync("films", "nas");

        var rows = Page(library, "films").Rows;
        Assert.Equal(["Known", "Stranger"], rows.Select(row => row.Name));
        Assert.Equal("1 video", rows[0].Detail);
        Assert.Contains("another server", rows[1].Detail);
    }

    [Fact]
    public async Task Videos_are_listed_while_the_folder_is_still_being_read()
    {
        _files.Folder("films", "a.mkv").Folder("films/slow", "b.mkv");
        using var reached = new ManualResetEventSlim();
        using var go = new ManualResetEventSlim();
        _files.Listing = folder =>
        {
            if (folder != _files["films/slow"]) return;
            reached.Set();
            go.Wait(Forever);
        };
        _chosen.List.Add(new(_files["films"], false));
        var library = Open();
        await library.ReloadAsync();
        await Task.Run(() => Assert.True(reached.Wait(Forever)));

        Assert.Equal(FolderState.Reading, State(library, "films"));
        Assert.Equal(["a.mkv"], Names(Page(library, "films")));
        go.Set();
        await Until(library, IsRead);
        Assert.Equal(["slow", "a.mkv"], Names(Page(library, "films")));
    }

    [Fact]
    public async Task A_folder_removed_while_it_is_read_does_not_come_back()
    {
        _files.Folder("films", "a.mkv").Folder("other", "b.mkv");
        using var reached = new ManualResetEventSlim();
        using var go = new ManualResetEventSlim();
        _files.Listing = folder =>
        {
            if (folder != _files["films"]) return;
            reached.Set();
            go.Wait(Forever);
        };
        _chosen.List.AddRange([new(_files["films"], false), new(_files["other"], false)]);
        var library = Open();
        await library.ReloadAsync();
        await Task.Run(() => Assert.True(reached.Wait(Forever)));

        Assert.Null(await library.RemoveAsync(_files["films"]));
        go.Set();
        await Until(library, IsRead);

        Assert.Equal(_files["other"], Assert.Single(library.Folders).Path);
        Assert.Empty(Page(library, "films").Rows);
        Assert.Empty(library.Page(new LibraryPlace(null, Query: "a.mkv")).Rows);

        // Chosen again, it starts anew instead of waiting for the scan that was given up.
        _files.Listing = null;
        Assert.Null(await library.AddAsync(_files["films"]));
        await Until(library, IsRead);
        Assert.Equal(["a.mkv"], Names(Page(library, "films")));
    }

    [Fact]
    public async Task A_folder_deleted_from_the_disk_while_it_is_read_ends_the_scan()
    {
        _files.Folder("films", "a.mkv").Folder("films/2024", "b.mkv").Fail("films/2024", new DirectoryNotFoundException());

        var library = await OpenAsync("films");

        Assert.Equal(FolderState.Ready, State(library, "films"));
        Assert.Equal(["2024", "a.mkv"], Names(Page(library, "films"))); // what was read before it went
    }

    [Fact]
    public async Task A_list_that_cannot_be_read_is_a_problem_and_not_an_empty_library()
    {
        _chosen.Broken = "Could not read the folder list. It has not been changed.";
        var library = Open();

        Assert.Equal(_chosen.Broken, await library.ReloadAsync());
        Assert.Equal((_chosen.Broken, false), (library.Problem, library.Loaded));
        Assert.Equal(_chosen.Broken, await library.AddAsync(_files["films"]));
        Assert.Empty(_chosen.List);

        _chosen.Broken = null;
        Assert.Null(await library.ReloadAsync());
        Assert.Equal((null, true), (library.Problem, library.Loaded));
    }

    [Fact]
    public async Task A_private_session_shows_the_folders_and_changes_nothing()
    {
        _files.Folder("films", "a.mkv");
        _chosen.List.Add(new(_files["films"], false));
        var library = Open(isPrivate: true);
        await library.ReloadAsync();
        await Until(library, IsRead);

        Assert.Equal(["a.mkv"], Names(Page(library, "films")));
        Assert.NotNull(await library.RemoveAsync(_files["films"]));
        Assert.Single(library.Folders);
        library.SetPrivate(false);
        Assert.Null(await library.RemoveAsync(_files["films"]));
        Assert.Empty(library.Folders);
    }

    [Fact]
    public async Task A_place_without_a_path_is_not_added()
    {
        var library = Open();
        Assert.NotNull(await library.AddAsync(""));
        Assert.Empty(_chosen.List);
    }

    [Fact]
    public async Task A_video_is_looked_for_before_it_plays()
    {
        _files.Folder("films", "a.mkv", "gone.mkv", "away.mkv").Link("films/link.mkv", "store/real.mkv").Folder("store", "real.mkv")
            .Fail("films/gone.mkv", new FileNotFoundException());
        var library = await OpenAsync("films");
        LibraryRow Row(string name) => Page(library, "films").Rows.Single(row => row.Name == name);

        Assert.Equal(new VideoToOpen(_files["films/a.mkv"], null), await library.FindAsync(Row("a.mkv")));
        Assert.Equal(new VideoToOpen(_files["store/real.mkv"], null), await library.FindAsync(Row("link.mkv")));
        var gone = await library.FindAsync(Row("gone.mkv"));
        Assert.Null(gone.Path);
        Assert.Contains("no longer there", gone.Problem);
    }

    [Fact]
    public async Task A_silent_video_does_not_keep_the_player_waiting()
    {
        _files.Folder("films", "a.mkv").Silence("films/a.mkv");
        _chosen.List.Add(new(_files["films"], false));
        var library = Open(TimeSpan.FromMilliseconds(200));
        await library.ReloadAsync();
        await Until(library, IsRead);
        var row = Assert.Single(Page(library, "films").Rows);

        Assert.Contains("does not answer", (await library.FindAsync(row)).Problem);
        Assert.Contains("does not answer", (await library.FindAsync(row)).Problem);
        Assert.Equal(1, _files.AskedSilent);
    }

    [Fact]
    public async Task A_server_behind_a_link_has_as_long_to_wake_up_as_any_disk()
    {
        _files.Folder("films", "a.mkv").Link("films/nas", "nas").On(@"\\nas\share", "nas").Folder("nas", "n.mkv").Silence("films/nas");
        _chosen.List.Add(new(_files["films"], false));
        var patience = new Patience();
        var asked = new SemaphoreSlim(0);
        // For a dropped folder this server would be given up at once.
        var library = new FolderLibrary(() => _chosen, false, _files, patience,
            new FolderScan { RootPatience = Forever, LinkPatience = TimeSpan.Zero });
        _opened.Add(library);
        await library.ReloadAsync();
        await Task.Run(() => Assert.True(SpinWait.SpinUntil(() => _files.AskedSilent > 0, Forever)));

        Assert.False(patience.IsSilent(@"\\nas\share"));
        _files.Wake();
        await Until(library, IsRead);
        Assert.Equal(FolderState.Ready, State(library, "films"));
        Assert.Equal(["n.mkv"], Names(Page(library, "films", "films/nas")));
    }

    [Theory]
    [InlineData(1000, -1)] // no time for what is behind links
    [InlineData(1, 60_000)]
    public async Task Everything_behind_links_is_read_beyond_the_limits_of_a_dropped_folder(int links, int milliseconds)
    {
        _files.Folder("films").Link("films/one", "one").Folder("one", "1.mkv").Folder("one/more", "2.mkv")
            .Link("films/two", "two").Folder("two", "3.mkv");
        _chosen.List.Add(new(_files["films"], false));
        var library = new FolderLibrary(() => _chosen, false, _files, new Patience(), new FolderScan
        {
            RootPatience = Forever, MaxLinks = links, LinkedBudget = TimeSpan.FromMilliseconds(milliseconds),
        });
        _opened.Add(library);
        await library.ReloadAsync();
        await Until(library, IsRead);

        Assert.Equal(FolderState.Ready, State(library, "films"));
        Assert.Equal(3, Page(library, "films").Videos);
    }

    [Fact]
    public async Task The_window_is_not_held_up_while_a_scan_is_added_to_what_was_known()
    {
        _files.Folder("films", "a.mkv");
        _chosen.List.Add(new(_files["films"], false));
        bool free = false;
        FolderLibrary? library = null;
        library = new FolderLibrary(() => _chosen, false, _files, new Patience(), new FolderScan { RootPatience = Forever })
        {
            Merge = (result, last) =>
            {
                free = Task.Run(() => library!.Folders.Count).Wait(TimeSpan.FromSeconds(20));
                return result.KeepUnread(last);
            },
        };
        _opened.Add(library);
        await library.ReloadAsync();
        await Until(library, IsRead);

        Assert.True(free);
        Assert.Equal(["a.mkv"], Names(Page(library, "films")));
    }

    [Theory]
    [InlineData(false)] // F5
    [InlineData(true)]  // the window was closed and opened again
    public async Task What_an_unfinished_scan_found_stays_when_the_folder_is_read_again(bool closed)
    {
        _files.Folder("films", "a.mkv").Folder("films/slow", "b.mkv");
        using var reached = new SemaphoreSlim(0);
        using var go = new ManualResetEventSlim();
        string held = _files["films/slow"];
        _files.Listing = folder =>
        {
            if (folder != held) return;
            reached.Release();
            go.Wait(Forever);
        };
        _chosen.List.Add(new(_files["films"], false));
        var library = Open();
        await library.ReloadAsync();
        Assert.True(await reached.WaitAsync(Forever));

        held = _files["films"]; // the second scan finds nothing yet
        if (closed)
            library.Stop();
        await library.ReloadAsync();
        Assert.True(await reached.WaitAsync(Forever));
        Assert.Equal(["a.mkv"], Names(Page(library, "films")));
        Assert.Equal(1, Assert.Single(library.Folders).Videos);

        go.Set();
        await Until(library, IsRead);
        Assert.Equal(["slow", "a.mkv"], Names(Page(library, "films")));
    }

    [Fact]
    public void Videos_with_one_name_keep_their_order_however_they_were_found()
    {
        string root = _files["films"];
        ScannedMedia[] found = [.. new[] { "Show 1/e1.mkv", "Show 2/e1.mkv", "Show 10/e1.mkv" }
            .Select(name => new ScannedMedia(_files["films/" + name], _files["films/" + name]))];
        string[] Find(IEnumerable<ScannedMedia> media) => [.. FolderPage.Of(new LibraryPlace(null, Query: "e1"),
            [new FolderContents(root, "films", [.. media], [])]).Rows.Select(row => row.ShownPath)];

        string[] order = [.. found.Select(media => media.ShownPath)];
        Assert.Equal(order, Find(found));
        Assert.Equal(order, Find(Enumerable.Reverse(found))); // found.Reverse() is another method with C# 14
    }

    [Fact]
    public async Task Closing_the_app_gives_the_list_back()
    {
        var library = await OpenAsync();
        library.Dispose();
        Assert.True(_chosen.Disposed);
        Assert.Null(await library.ReloadAsync());
    }
}
