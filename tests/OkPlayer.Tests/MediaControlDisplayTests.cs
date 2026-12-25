using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Tests.Jellyfin;

namespace OkPlayer.Tests;

/// <summary>What the media panel of Windows and the lock screen are told of what plays.</summary>
public sealed class MediaControlDisplayTests
{
    private const string Film = "/films/a.mkv", Next = "/films/b.mkv", Song = "/music/a.flac";
    private const string Nameless = "OK Player||| no picture";

    /// <summary>The panel, and a player whose answers can be held back.</summary>
    private sealed class Surface : IMediaControlSurface<string>
    {
        public readonly HistoryService History = new(null);
        public readonly List<string> Shown = [];
        public TaskCompletionSource? HoldName, HoldIcon, HoldPicture;
        public int Read;

        public string? Loaded { get; set; }

        public (string Path, string Title)? Waiting { get; set; }

        public bool IsPrivate(string path) => History.IsPrivate(path);

        // None of these heeds the cancellation: an answer may be on its way when it comes.

        public async Task<MediaControlMetadata> ReadAsync(string path, CancellationToken cancellation)
        {
            Read++;
            await (HoldName?.Task ?? Task.CompletedTask);
            return new MediaControlMetadata("Name of " + path, "Artist", "Album");
        }

        public async Task<string?> PictureAsync(string path, CancellationToken cancellation)
        {
            Read++;
            await (HoldPicture?.Task ?? Task.CompletedTask);
            return "picture of " + path;
        }

        public async Task<string?> IconAsync(CancellationToken cancellation)
        {
            await (HoldIcon?.Task ?? Task.CompletedTask);
            return "icon";
        }

        public void Show(MediaControlMetadata metadata, bool isAudio, string? picture) =>
            Shown.Add($"{metadata.Title}|{metadata.Artist}|{metadata.Album}| {picture ?? "no picture"}");

        public void ShowPicture(string picture) => Shown.Add(picture);

        public void Clear() => Shown.Add("nothing");
    }

    private readonly Surface _surface = new();
    private readonly MediaControlDisplay<string> _display;

    public MediaControlDisplayTests() => _display = new MediaControlDisplay<string>(_surface);

    private Task Open(string path, bool fromPrivate = false, bool byViewer = true)
    {
        _surface.History.Opened(path, byViewer, fromPrivate: fromPrivate);
        _surface.Loaded = path;
        return _display.Refresh();
    }

    private static string[] Named(string path) => [$"Name of {path}|Artist|Album| icon", "picture of " + path];

    [Fact]
    public Task What_plays_is_named_first_and_its_picture_follows() => Ui.RunAsync(async () =>
    {
        await Open(Film);
        Assert.Equal(Named(Film), _surface.Shown);
        _surface.Loaded = null;
        await _display.Refresh();
        Assert.Equal("nothing", _surface.Shown[^1]);
    });

    [Theory]
    [InlineData(Film)]
    [InlineData(Song)]
    [InlineData("https://www.youtube.com/watch?v=abcdefghijk")]
    [InlineData("okpjellyfin://ticket/Jellyfin.mkv")]
    public Task In_a_private_session_and_after_it_what_was_open_in_it_has_no_name(string path) => Ui.RunAsync(async () =>
    {
        _surface.History.Private = true;
        await Open(path);
        _surface.History.Private = false;
        await _display.Refresh();
        await Open(path + "x", fromPrivate: true, byViewer: false); // the next one of its queue
        Assert.Equal([Nameless, Nameless, Nameless], _surface.Shown);
        Assert.Equal(0, _surface.Read); // nor is a picture of it made

        _surface.Shown.Clear();
        await Open(path); // chosen anew
        Assert.Equal(Named(path), _surface.Shown);
    });

    [Fact]
    public Task What_waits_for_Play_is_named_unless_it_is_private() => Ui.RunAsync(async () =>
    {
        _surface.Waiting = (Next, "B");
        await _display.Refresh();
        Assert.Equal(["B||| no picture"], _surface.Shown);
        Assert.True(_display.ShowsWaiting);

        _surface.History.Private = true;
        await _display.Refresh();
        Assert.Equal("nothing", _surface.Shown[^1]);
        Assert.False(_display.ShowsWaiting); // else it would stand there without a name

        _surface.History.Private = false;
        await Open(Film);
        Assert.False(_display.ShowsWaiting);
        Assert.DoesNotContain("B|", _surface.Shown[^1]);
    });

    /// <summary>The queue of a private session stopped there, and the viewer presses Play after the session.</summary>
    [Fact]
    public Task What_a_private_queue_waits_at_has_no_name_before_and_after_Play() => Ui.RunAsync(async () =>
    {
        var queue = new FakeQueueCore().Resume;
        _surface.History.Private = true;
        queue.PrivateChanged(true);
        queue.StopsAt(_surface.History, Next);
        _surface.Waiting = (Next, "B");
        _surface.History.Private = false;
        queue.PrivateChanged(false);
        await _display.Refresh();
        Assert.Equal(["nothing"], _surface.Shown);

        await Open(Next, fromPrivate: queue.OpensFromPrivate(Next, inQueue: true, new Playlist([Next], Next), front: Next,
            returning: false, _surface.History.IsFromPrivate(Next)));
        Assert.Equal(["nothing", Nameless], _surface.Shown);
        Assert.Equal(0, _surface.Read);
    });

    [Fact]
    public Task What_was_open_before_the_session_loses_its_name_at_once() => Ui.RunAsync(async () =>
    {
        await Open(Film);
        _surface.Shown.Clear();
        _surface.History.Private = true;
        Task refresh = _display.Refresh();
        Assert.Equal([Nameless], _surface.Shown); // before anything is waited for
        await refresh;
        Assert.Equal([Nameless], _surface.Shown);
    });

    /// <summary>The session begins while something of the film is still being read.</summary>
    [Theory]
    [InlineData("name", true)]
    [InlineData("name", false)] // nobody has told the panel yet
    [InlineData("icon", true)]
    [InlineData("icon", false)]
    [InlineData("picture", true)]
    [InlineData("picture", false)]
    public Task What_comes_late_is_not_shown_in_the_session(string late, bool told) => Ui.RunAsync(async () =>
    {
        var hold = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        if (late == "name")
            _surface.HoldName = hold;
        else if (late == "icon")
            _surface.HoldIcon = hold;
        else
            _surface.HoldPicture = hold;
        Task before = Open(Film);
        _surface.Shown.Clear();
        _surface.History.Private = true;
        if (told)
            await _display.Refresh();
        hold.SetResult();
        await before;
        string[] shown = told ? [Nameless] : [];
        Assert.Equal(shown, _surface.Shown);
    });

    [Fact]
    public Task What_comes_late_for_the_file_before_is_not_shown_for_the_next_one() => Ui.RunAsync(async () =>
    {
        var hold = _surface.HoldPicture = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        Task before = Open(Film);
        _surface.HoldPicture = null;
        await Open(Next);
        _surface.Shown.Clear();
        hold.SetResult();
        await before;
        Assert.Empty(_surface.Shown);
    });
}
