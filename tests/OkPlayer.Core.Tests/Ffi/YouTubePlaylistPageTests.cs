using System.Text.Json;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Playlist pages through the real library. A script stands in for yt-dlp, so nothing leaves this
/// computer.</summary>
public sealed class YouTubePlaylistPageTests : IDisposable
{
    /// <summary>Only a step that never happens uses this up.</summary>
    private static readonly TimeSpan Never = TimeSpan.FromSeconds(60);

    private const string Page = "https://www.youtube.com/playlist?list=PL_A-123";

    private readonly string _folder = Directory.CreateTempSubdirectory("okp-playlist-").FullName;

    public void Dispose() => Directory.Delete(_folder, recursive: true);

    private string File_(string name) => Path.Combine(_folder, name);

    private int Calls => File.Exists(File_("calls")) ? File.ReadAllLines(File_("calls")).Length : 0;

    /// <summary>A program that notes each run and then does what the script says.</summary>
    private string Tool(string name, string script)
    {
        string path = File_(name);
        File.WriteAllText(path, $"#!/bin/sh\necho run >> '{File_("calls")}'\n{script}\n");
        if (!OperatingSystem.IsWindows())
            File.SetUnixFileMode(path, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
        return path;
    }

    private static YouTubePlaylist Read(params string[] tools) => YouTubePlaylistPage.Read(Page, tools, Never);

    [Theory]
    [InlineData("https://www.youtube.com/playlist?list=PL_A-123")]
    [InlineData("  https://music.youtube.com/playlist?si=tracking&list=PL_A-123\n")]
    public void A_playlist_link_names_one_page(string text)
    {
        Assert.Equal(YouTubeLinkKind.Refused, YouTubeLink.Classify(text, out _)); // so the player asks about it
        Assert.Equal(Page, YouTubePlaylistOpener.PageOf(text));
    }

    [Theory]
    [InlineData("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL_A-123")]
    [InlineData("https://youtu.be/dQw4w9WgXcQ?list=PL_A-123")]
    [InlineData("https://www.youtube.com/@channel/videos")]
    [InlineData("https://youtube.com.evil.test/playlist?list=PL_A-123")]
    [InlineData("https://www.youtube.com/playlist?list=PL_A-123 --exec calc.exe")]
    [InlineData("evening playlist")]
    [InlineData("\ud800")]
    public void Everything_else_names_none(string text) => Assert.Null(YouTubePlaylistOpener.PageOf(text));

    [Fact]
    public void Without_yt_dlp_the_reason_is_its_absence()
    {
        var error = Assert.Throws<YouTubePlaylistException>(() => Read());
        Assert.Equal("tool-missing", error.Class);
    }

    [UnixFact]
    public async Task A_long_playlist_takes_one_run_and_each_video_its_own_when_it_is_reached()
    {
        var entries = Enumerable.Range(0, 501).Select(i => new { id = $"fixture{i:0000}", title = $"Песня {i}" });
        File.WriteAllText(File_("page.json"), JsonSerializer.Serialize(new { title = "Вечер", entries }));
        string tool = Tool("yt-dlp", $$"""
            case "$*" in
                *--flat-playlist*) cat '{{File_("page.json")}}' ;;
                *) echo '{"url":"https://media.test/stream","title":"Resolved"}' ;;
            esac
            """);
        var opener = new YouTubePlaylistOpener((page, cancel) => YouTubePlaylistPage.Read(page, [tool], Never, cancel));

        var answer = await opener.ReadAsync(Page, () => false);

        Assert.Null(answer!.Problem);
        var queue = answer.Queue!;
        Assert.Equal(500, queue.Count);
        Assert.Contains("500", answer.Notice);
        Assert.Equal("Вечер", queue.Origin.Name);
        Assert.Equal("Песня 499", opener.TitleOf(queue.Items[499]));
        Assert.Equal(1, Calls);

        var resolver = new YouTubeResolver(() => tool, () => null, BoundedProcess.RunAsync, Never);
        Assert.Equal(YouTubeLinkKind.Video, YouTubeLink.Classify(queue.Current, out var link));
        Assert.Equal(queue.Current, link!.WatchUrl); // so that the queue finds what is played
        Assert.Equal("Resolved", (await resolver.ResolveAsync(link)).Title);
        Assert.Equal(2, Calls);
    }

    [UnixFact]
    public void The_next_copy_is_used_when_one_does_not_work()
    {
        string good = Tool("good", """echo '{"entries":[{"id":"dQw4w9WgXcQ"}]}'""");
        var playlist = Read(File_("missing"), Tool("broken", "exit 1"), good);
        Assert.Equal(new YouTubePlaylistEntry("https://www.youtube.com/watch?v=dQw4w9WgXcQ", null), Assert.Single(playlist.Entries));
        Assert.Null(playlist.Title);
    }

    [UnixFact]
    public async Task Failures_are_told_apart()
    {
        Assert.Equal("No playable playlist entries",
            await Title("""echo '{"entries":[{"id":"dQw4w9WgXcQ","availability":"private"}]}'"""));
        Assert.Equal("Could not read YouTube playlist",
            await Title("echo 'ERROR: [youtube:tab] PL1: YouTube said: The playlist does not exist.' >&2; exit 1"));
        Assert.Equal("Couldn't reach YouTube",
            await Title("echo 'ERROR: [youtube:tab] PL1: Unable to download API page: [Errno 11001] getaddrinfo failed' >&2; exit 1"));

        async Task<string> Title(string script)
        {
            string tool = Tool("yt-dlp", script);
            var opener = new YouTubePlaylistOpener((page, cancel) => YouTubePlaylistPage.Read(page, [tool], Never, cancel));
            return (await opener.ReadAsync(Page, () => false))!.Problem!.Value.Title;
        }
    }

    [UnixFact]
    public async Task Cancelling_stops_yt_dlp()
    {
        string tool = Tool("yt-dlp", $"echo $$ > '{File_("pid.new")}'\nmv '{File_("pid.new")}' '{File_("pid")}'\nexec sleep 600");
        using var cancel = new CancellationTokenSource();
        var reading = Task.Run(() => YouTubePlaylistPage.Read(Page, [tool], TimeSpan.FromMinutes(9), cancel.Token));
        using var limit = new CancellationTokenSource(Never);
        while (!File.Exists(File_("pid")))
            await Task.Delay(5, limit.Token);
        int pid = int.Parse(File.ReadAllText(File_("pid")));

        cancel.Cancel();

        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => reading.WaitAsync(Never));
        Assert.Throws<ArgumentException>(() => System.Diagnostics.Process.GetProcessById(pid));
    }
}
