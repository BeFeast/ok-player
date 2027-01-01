using System.Text.Json;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Core.Playlists;
using OkPlayer.Tests.Jellyfin;

namespace OkPlayer.Tests.Playlists;

/// <summary>What of the player's queue goes into a saved playlist, and what the viewer is told is left out.</summary>
public sealed class QueueCaptureTests : IDisposable
{
    private const string Watch = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
    private static readonly string Profile = new('a', 64);
    private static readonly Guid Film = Guid.Parse("00000000-0000-0000-0000-0000000000a1");

    private readonly JellyfinFixture _app = new();
    private readonly FakeLibrary _library = new();

    public void Dispose() => _app.Dispose();

    private Task<CapturedQueue> TakeAsync(params QueuedItem[] items) =>
        QueueCapture.TakeAsync(new PlayerQueue(items), _app.Service, _library);

    private static PlaylistEntry File(string label, string path) => new(label, new PlaylistSource.Local(path));

    /// <summary>As the core writes it: the fields sorted, so that the kind is not the first.</summary>
    private static string Captured(params string[] titles) =>
        """{"playlistEntries":[""" + string.Join(',', titles.Select(title =>
            $$$"""{"label":"{{{title}}}","source":{"edition":"e1","item":"{{{Film}}}","kind":"jellyfin","profile":"{{{Profile}}}"}}""")) + "]}";

    [Fact]
    public async Task An_unchecked_song_is_omitted_without_retrying_the_other_rows()
    {
        await _app.SignInAsync();
        string uncheckedSong = FakeJellyfin.Stream.Replace("/Jellyfin.mkv", "/Unavailable");
        _app.Core["captureplaylist"] = request => request.GetProperty("streams").GetArrayLength() == 2
            ? Captured("Night").Insert(1, "\"playlistOmitted\":[0],")
            : request.GetProperty("streams")[0].GetString() == uncheckedSong
                ? """{"playlistEntries":[],"playlistOmitted":[0]}""" : Captured("Night");

        var queue = await TakeAsync(new(uncheckedSong, "March"), new(FakeJellyfin.Stream, "Night"));

        Assert.Equal("Night", Assert.Single(queue.Entries).Label);
        Assert.Equal(new LeftOutItem("March", "Jellyfin has not checked this song yet."), Assert.Single(queue.LeftOut));
        Assert.Single(_app.Core.Requests("captureplaylist"));
    }

    [Fact]
    public async Task Files_videos_and_jellyfin_titles_are_kept_in_order_by_what_still_plays_another_day()
    {
        await _app.SignInAsync();
        _app.Core["captureplaylist"] = _ => Captured("Night");

        var queue = await TakeAsync(
            new("/films/b.mkv", "b"), new(FakeJellyfin.Stream, "Night"),
            new("https://youtu.be/dQw4w9WgXcQ?si=tracking", "Clip"), new("/films/a.mkv", "a"));

        Assert.Equal(
            [
                File("b", "/films/b.mkv"),
                new("Night", new PlaylistSource.Jellyfin(Profile, Film, "e1")),
                new("Clip", new PlaylistSource.YouTube(Watch)),
                File("a", "/films/a.mkv"),
            ], queue.Entries);
        Assert.Empty(queue.LeftOut);
        Assert.Equal("b", queue.Name);
        Assert.Equal([FakeJellyfin.Stream],
            _app.Core.Requests("captureplaylist").Single().GetProperty("streams").EnumerateArray().Select(s => s.GetString()));
        Assert.DoesNotContain("okpjellyfin", JsonSerializer.Serialize(queue.Entries.Select(entry => entry.ToString())));
    }

    [Fact]
    public async Task What_cannot_be_kept_is_named_with_a_reason_and_without_its_address()
    {
        var queue = await TakeAsync(
            new("/films/a.mkv", "a"),
            new("https://user:secret@media.example.org/live.m3u8?token=1", null),
            new(FakeJellyfin.Stream, "Night"),        // nobody is signed in
            new("//server/share/b.mkv", "b"));        // the core does not take it

        Assert.Equal([File("a", "/films/a.mkv")], queue.Entries);
        Assert.Equal(["Stream from media.example.org", "Night", "b"], queue.LeftOut.Select(item => item.Title));
        Assert.Equal([QueueCapture.TemporaryAddress, QueueCapture.JellyfinGone, QueueCapture.Refused],
            queue.LeftOut.Select(item => item.Reason));
    }

    [Fact]
    public async Task One_jellyfin_title_that_is_gone_does_not_take_the_others_with_it()
    {
        await _app.SignInAsync();
        string gone = FakeJellyfin.Stream.Replace("ticket", "gone");
        _app.Core["captureplaylist"] = request =>
            request.GetProperty("streams").EnumerateArray().Any(s => s.GetString() == gone)
                ? FakeJellyfin.Error("Check the Jellyfin request and try again.") : Captured("Night");

        var queue = await TakeAsync(new(gone, "Dawn"), new(FakeJellyfin.Stream, "Night"));

        Assert.Equal("Night", Assert.Single(queue.Entries).Label);
        Assert.Equal(new LeftOutItem("Dawn", QueueCapture.JellyfinGone), Assert.Single(queue.LeftOut));
    }

    [Fact]
    public async Task A_title_of_another_account_is_left_out_with_the_reason_of_the_core()
    {
        const string Reason = "A title in the queue is from another Jellyfin account.";
        await _app.SignInAsync();
        string foreign = FakeJellyfin.Stream.Replace("ticket", "foreign");
        _app.Core["captureplaylist"] = request =>
            request.GetProperty("streams").EnumerateArray().Any(s => s.GetString() == foreign)
                ? FakeJellyfin.Error(Reason) : Captured("Night");

        var queue = await TakeAsync(new(foreign, null), new(FakeJellyfin.Stream, "Night"));

        Assert.Equal("Night", Assert.Single(queue.Entries).Label);
        Assert.Equal(new LeftOutItem("Jellyfin title", Reason), Assert.Single(queue.LeftOut));
    }

    /// <summary>Each question may take as long as the server is given to answer.</summary>
    [Fact]
    public async Task A_server_that_does_not_answer_is_asked_once_for_all_titles()
    {
        await _app.SignInAsync();
        _app.Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        int before = _app.Core.Requests("visibility").Count;

        var queue = await TakeAsync([new("/films/a.mkv", "a"), .. Enumerable.Range(1, 5)
            .Select(n => new QueuedItem(FakeJellyfin.Stream.Replace("ticket", "ticket" + n), "Night " + n))]);

        Assert.Equal("a", Assert.Single(queue.Entries).Label);
        Assert.Equal(Enumerable.Range(1, 5).Select(n => new LeftOutItem("Night " + n, "Unreachable.")), queue.LeftOut);
        Assert.Equal(before + 1, _app.Core.Requests("visibility").Count);
        Assert.Empty(_app.Core.Requests("captureplaylist"));
    }

    [Fact]
    public async Task An_unsuitable_name_does_not_cost_the_entry()
    {
        var queue = await TakeAsync(
            new(Watch, "watch?v=dQw4w9WgXcQ"), // only the end of the address
            new(Watch.Replace('d', 'e'), "token=1"), new("/films/a.mkv", " "));
        Assert.Equal(["YouTube video 1", "YouTube video 2", "a"], queue.Entries.Select(entry => entry.Label));
        Assert.Empty(queue.LeftOut);
    }

    [Fact]
    public async Task A_file_name_that_is_not_text_is_left_out_and_the_rest_saved()
    {
        var queue = await TakeAsync(new("/films/\ud800.mkv", "broken"), new("/films/a.mkv", "a"));
        Assert.Equal("a", Assert.Single(queue.Entries).Label);
        Assert.Equal("broken", Assert.Single(queue.LeftOut).Title);
    }

    [Fact]
    public async Task A_queue_that_is_private_unfinished_or_empty_is_not_taken()
    {
        async Task<string> Why(PlayerQueue queue) =>
            (await Assert.ThrowsAsync<PlaylistProblem>(() => QueueCapture.TakeAsync(queue, _app.Service, _library))).Message;
        QueuedItem[] one = [new("/films/a.mkv", "a")];

        Assert.Contains("private", await Why(new PlayerQueue(one, Private: true)));
        Assert.Contains("Wait", await Why(new PlayerQueue(one, Loading: true)));
        Assert.Contains("Open something", await Why(new PlayerQueue([])));
        Assert.Contains("Nothing in this queue", await Why(new PlayerQueue([new("https://example.org/a.mkv", null)])));
    }
}
