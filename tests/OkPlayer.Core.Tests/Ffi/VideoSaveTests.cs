using System.Collections.Concurrent;
using System.Diagnostics;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Save Video through the real core. A script stands in for yt-dlp, so nothing leaves this computer.</summary>
public sealed class VideoSaveTests : IDisposable
{
    private const string Page = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";

    // Answers the question about the video, then finds the folder to download to.
    private const string Probe = """
        case " $* " in *" --dump-single-json "*)
          echo '{"_type":"video","id":"dQw4w9WgXcQ","is_live":false}'; exit 0 ;; esac
        while [ $# -gt 0 ]; do [ "$1" = --paths ] && stage="$2"; shift; done

        """;

    private const string Film = Probe + """
        printf film > "$stage/media.mkv"
        printf 'OKP-OUTPUT\t"%s"\n' "$stage/media.mkv"
        """;

    private const string Endless = Probe + """
        printf part > "$stage/media.mkv.part"
        exec sleep 600
        """;

    private readonly string _data = Directory.CreateTempSubdirectory("okp-save-data-").FullName;
    private readonly string _videos = Directory.CreateTempSubdirectory("okp-save-videos-").FullName;
    private readonly ConcurrentQueue<VideoSaveState?> _states = new();
    private readonly ConcurrentQueue<string> _notices = new();
    private readonly ConcurrentQueue<string> _log = new();
    private volatile bool _private;

    private string Target => Path.Combine(_videos, "film.mkv");

    public void Dispose()
    {
        Directory.Delete(_data, recursive: true);
        Directory.Delete(_videos, recursive: true);
    }

    [UnixFact]
    public async Task A_video_is_saved_under_the_chosen_name()
    {
        using var save = Open(Film);
        (string, string, string?)? asked = null;

        await save.RunAsync(new VideoToSave(Page, "A film: part 1", Live: false), (name, extension, problem) =>
        {
            asked = (name, extension, problem);
            return Target;
        });

        Assert.Equal(("A film part 1.mkv", "mkv", null), asked);
        Assert.Equal("film", File.ReadAllText(Target));
        Assert.Equal([Target], Directory.GetFileSystemEntries(_videos));
        Assert.Contains(_states, state => state is { Phase: VideoSavePhase.Running, Title: "film.mkv", CanCancel: true });
        Assert.Equal(
            new VideoSaveState(VideoSavePhase.Saved, "film.mkv", "Video saved to film.mkv", SavedPath: Target),
            _states.Last());
        Assert.True(File.Exists(Path.Combine(_data, "saved-videos.json")));
    }

    /// <summary>A script stands in for ffmpeg: it describes both files, and keeps the page it was given.</summary>
    [UnixFact]
    public async Task The_chapters_playback_has_read_reach_the_file_without_another_question()
    {
        string page = Path.Combine(_data, "page");
        string seen = Path.Combine(_data, "seen"); // ffmpeg waits until the viewer was told
        string ffmpeg = WriteTool("ffmpeg", $$"""
            for out; do :; done
            case " $* " in *" -xerror "*)
              while [ $# -gt 0 ]; do case "$1" in file:*page.txt) cat "${1#file:}" > '{{page}}' ;; esac; shift; done
              while [ ! -e '{{seen}}' ]; do sleep 0.01; done
              printf chaptered > "${out#file:}"; exit 0 ;; esac
            echo '  Duration: 00:01:00.00, start: 0.000000' >&2
            case "$out" in *.partial) echo '    Chapter #0:0: start 0.000000, end 60.000000' >&2 ;; esac
            echo '  Stream #0:0: Video: h264' >&2
            exit 1
            """);
        // The address of no YouTube video, so that no picture is asked for.
        const string url = "https://example.test/chaptered-film";
        var video = new YouTubeVideo
        {
            WatchUrl = url, MediaUrl = "https://example.test/stream?sig=secret", Title = "A film", Channel = "A channel",
            Published = new DateOnly(2024, 3, 2), Description = "About it",
            Chapters = [new YouTubeChapter(0, "One"), new YouTubeChapter(30.5, null)],
        };
        using var save = Open(null, new SaveTools(WriteTool("yt-dlp", Film), null, ffmpeg));
        save.Changed += state =>
        {
            if (state?.Text == "Saving with chapters…")
                File.WriteAllText(seen, "");
        };

        await save.RunAsync(new VideoToSave(url, "Film", Live: false, video), (_, _, _) => Target);

        Assert.Equal("chaptered", File.ReadAllText(Target));
        Assert.Equal(
            ";FFMETADATA1\ntitle=A film\nartist=A channel\ndate=2024-03-02\ndescription=About it\n"
            + "[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=30500\ntitle=One\n"
            + "[CHAPTER]\nTIMEBASE=1/1000\nSTART=30500\nEND=60000\n",
            File.ReadAllText(page));
        Assert.Equal([Target], Directory.GetFileSystemEntries(_videos));
    }

    [Fact]
    public void A_page_that_is_not_the_videos_own_is_not_passed_on()
    {
        var video = new YouTubeVideo { WatchUrl = Page, MediaUrl = "https://example.test/stream", Title = "A film" };

        Assert.Equal("A film", SavePage.From(video)?.Title);
        Assert.Null(SavePage.From(video with { IsLive = true }));
        Assert.Null(SavePage.From(video with { IsSubstitute = true }));
        Assert.Null(SavePage.From(null));
    }

    [UnixTheory]
    [InlineData(true, true)]
    [InlineData(true, false)] // it ended while the viewer chose the file
    [InlineData(false, true)] // or began then
    public async Task A_private_session_saves_the_video_and_does_not_remember_it(bool before, bool after)
    {
        using var save = Open(Film);
        _private = before;

        await save.RunAsync(new VideoToSave(Page, "Film", Live: false), (_, _, _) =>
        {
            _private = after;
            return Target;
        });

        Assert.Equal("film", File.ReadAllText(Target));
        Assert.Empty(Directory.GetFileSystemEntries(_data).Where(file => Path.GetFileName(file) != "yt-dlp"));
    }

    [UnixFact]
    public async Task A_file_that_exists_stays_and_another_name_is_asked_for()
    {
        File.WriteAllText(Target, "mine");
        string other = Path.Combine(_videos, "other.mkv");
        using var save = Open(Film);
        var problems = new List<string?>();

        await save.RunAsync(new VideoToSave(Page, "Film", Live: false), (_, _, problem) =>
        {
            problems.Add(problem);
            return problem is null ? Target : other;
        });

        Assert.Equal([null, "A file already exists there; choose another name"], problems);
        Assert.Equal("mine", File.ReadAllText(Target));
        Assert.Equal("film", File.ReadAllText(other));
    }

    [UnixFact]
    public async Task Cancel_stops_the_download_and_leaves_nothing()
    {
        using var save = Open(Endless);
        Task run = save.RunAsync(new VideoToSave(Page, "Film", Live: false), (_, _, _) => Target);
        await DownloadStarted();

        await save.CancelAsync();
        await run.WaitAsync(TimeSpan.FromSeconds(40));

        Assert.Empty(Directory.GetFileSystemEntries(_videos));
        Assert.Null(_states.Last());
        Assert.Equal(["Save canceled"], _notices);
    }

    [UnixFact]
    public async Task Closing_the_player_stops_the_download_and_leaves_nothing()
    {
        var save = Open(Endless);
        Task run = save.RunAsync(new VideoToSave(Page, "Film", Live: false), (_, _, _) => Target);
        await DownloadStarted();

        save.Dispose();

        Assert.Empty(Directory.GetFileSystemEntries(_videos));
        await run.WaitAsync(TimeSpan.FromSeconds(40));
        Assert.Empty(_notices);
    }

    [UnixFact]
    public async Task A_restart_stops_the_download_and_leaves_nothing_and_saving_goes_on_if_it_fails()
    {
        using var save = Open(Endless);
        save.Stop(); // nothing runs
        Task run = save.RunAsync(new VideoToSave(Page, "Film", Live: false), (_, _, _) => Target);
        await DownloadStarted();

        save.Stop();

        Assert.Empty(Directory.GetFileSystemEntries(_videos));
        await run.WaitAsync(TimeSpan.FromSeconds(40));
        Assert.Null(_states.Last());
        Assert.Equal(["Save canceled"], _notices);
        WriteTool(Film);
        await save.RunAsync(new VideoToSave(Page, "Film", Live: false), (_, _, _) => Target);
        Assert.Equal("film", File.ReadAllText(Target));
    }

    [UnixFact]
    public async Task A_second_save_waits_for_the_first_to_end()
    {
        using var save = Open(Endless);
        Task run = save.RunAsync(new VideoToSave(Page, "Film", Live: false), (_, _, _) => Target);
        await DownloadStarted();

        await save.RunAsync(new VideoToSave(Page, "Film", Live: false), NeverAsked);

        Assert.Equal(["A video save is already open"], _notices);
        await save.CancelAsync();
        await run.WaitAsync(TimeSpan.FromSeconds(40));
    }

    [UnixFact]
    public async Task No_chosen_file_ends_the_save_without_a_word()
    {
        using var save = Open("exit 1");

        await save.RunAsync(new VideoToSave(Page, "Film", Live: false), (_, _, _) => null);
        await save.RunAsync(new VideoToSave(Page, "Film", Live: false), (_, _, _) => null); // the first one is over

        Assert.All(_states, Assert.Null);
        Assert.Empty(_notices);
    }

    [Theory]
    [InlineData(Page, true, "live streams are not downloaded")]
    [InlineData("https://viewer:pass@example.test/film", false, "contains a password or a token")]
    [InlineData("https://example.test/film?access_token=secret", false, "contains a password or a token")]
    public async Task What_cannot_be_saved_is_refused_before_a_file_is_asked_for(string url, bool live, string reason)
    {
        using var save = Open(null, new SaveTools("yt-dlp", null, "ffmpeg"));

        await save.RunAsync(new VideoToSave(url, "Film", live), NeverAsked);

        var state = Assert.Single(_states);
        Assert.Equal(VideoSavePhase.Failed, state!.Phase);
        Assert.Contains(reason, state.Text);
        Assert.Empty(_log);
    }

    [Theory]
    [InlineData(null, "ffmpeg", "yt-dlp is required")]
    [InlineData("yt-dlp", null, "ffmpeg is required")]
    public async Task A_missing_tool_is_named(string? ytDlp, string? ffmpeg, string reason)
    {
        using var save = Open(null, new SaveTools(ytDlp, null, ffmpeg));

        await save.RunAsync(new VideoToSave(Page, "Film", Live: false), NeverAsked);

        Assert.StartsWith(reason, Assert.Single(_states)!.Text);
    }

    [Theory]
    [InlineData("https://example.test/film", true)]
    [InlineData("HTTP://example.test/film", true)]
    [InlineData("okpjellyfin://film", false)]
    [InlineData("C:\\Videos\\film.mkv", false)]
    [InlineData(null, false)]
    public void Only_a_web_address_is_offered(string? path, bool offered) =>
        Assert.Equal(offered, VideoSave.IsWebAddress(path));

    private static string? NeverAsked(string name, string extension, string? problem) =>
        throw new InvalidOperationException("No file was to be asked for.");

    private VideoSave Open(string? script, SaveTools? tools = null)
    {
        if (script is not null)
            tools = new SaveTools(WriteTool(script), null, "/player/ffmpeg");
        var save = new VideoSave(_data, () => tools!, () => _private, _log.Enqueue);
        save.Changed += _states.Enqueue;
        save.Notice += _notices.Enqueue;
        return save;
    }

    private string WriteTool(string script) => WriteTool("yt-dlp", script);

    private string WriteTool(string name, string script)
    {
        string tool = Path.Combine(_data, name);
        if (!OperatingSystem.IsWindows())
        {
            File.WriteAllText(tool, "#!/bin/sh\n" + script.ReplaceLineEndings("\n") + "\n");
            File.SetUnixFileMode(tool, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
        }
        return tool;
    }

    private async Task DownloadStarted()
    {
        var clock = Stopwatch.StartNew();
        while (!Directory.EnumerateFiles(_videos, "media.mkv.part", SearchOption.AllDirectories).Any())
        {
            Assert.True(clock.Elapsed < TimeSpan.FromSeconds(40), "The download did not start.");
            await Task.Delay(10);
        }
    }
}
