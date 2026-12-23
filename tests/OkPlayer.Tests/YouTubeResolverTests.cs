using System.ComponentModel;
using System.Diagnostics;
using OkPlayer.Core;

namespace OkPlayer.Tests;

public class YouTubeResolverTests
{
    private static readonly TimeSpan Soon = TimeSpan.FromSeconds(30);

    private static YouTubeLink Link()
    {
        YouTubeLink.Classify("https://youtu.be/dQw4w9WgXcQ?si=secret", out var link);
        return link!;
    }

    private static YouTubeResolver Resolver(YouTubeResolver.ToolRunner run, string? tool = "yt-dlp.exe")
        => new(() => tool, run, Soon);

    private static async Task<YouTubeResolveException> FailureAsync(YouTubeResolver.ToolRunner run, string? tool = "yt-dlp.exe")
        => await Assert.ThrowsAsync<YouTubeResolveException>(() => Resolver(run, tool).ResolveAsync(Link()));

    // ---- running yt-dlp ----

    [Fact]
    public async Task The_link_is_the_only_operand_after_the_end_of_options()
    {
        IReadOnlyList<string>? seen = null;
        YouTubeVideo video = await Resolver((_, arguments, _, _) =>
        {
            seen = arguments;
            return Task.FromResult(new ToolOutput(0, """{"title":"T","url":"https://media.test/v"}""", "WARNING: noise"));
        }).ResolveAsync(Link());

        Assert.Equal("T", video.Title);
        Assert.Equal(new[] { "--", "https://www.youtube.com/watch?v=dQw4w9WgXcQ" }, seen!.TakeLast(2));
        Assert.Single(seen!, a => a == "--");
        Assert.Contains("--ignore-config", seen!);
        Assert.Contains("--dump-single-json", seen!);
        Assert.DoesNotContain(seen!, a => a.Contains("secret"));
    }

    [Fact]
    public async Task A_bot_check_is_retried_once_with_other_player_clients()
    {
        var runs = new List<IReadOnlyList<string>>();
        YouTubeVideo video = await Resolver((_, arguments, _, _) =>
        {
            runs.Add(arguments);
            return Task.FromResult(runs.Count == 1
                ? new ToolOutput(1, "", "ERROR: [youtube] x: Sign in to confirm you're not a bot")
                : new ToolOutput(0, """{"url":"https://media.test/v"}""", ""));
        }).ResolveAsync(Link());

        Assert.Equal("https://media.test/v", video.MediaUrl);
        Assert.Equal(2, runs.Count);
        Assert.DoesNotContain("--extractor-args", runs[0]);
        Assert.StartsWith("youtube:player_client=tv,", runs[1][runs[1].ToList().IndexOf("--extractor-args") + 1]);
        Assert.Equal(runs[0].TakeLast(2), runs[1].TakeLast(2)); // the link stays behind the end of options
    }

    [Theory]
    [InlineData("ERROR: [youtube] x: Sign in to confirm you're not a bot", 2, YouTubeErrorKind.BotCheck)]
    [InlineData("ERROR: [youtube] x: Private video", 1, YouTubeErrorKind.PrivateVideo)]
    public async Task Only_a_bot_check_is_worth_a_second_run(string stderr, int expectedRuns, YouTubeErrorKind expected)
    {
        int runs = 0;
        var error = await FailureAsync((_, _, _, _) =>
        {
            runs++;
            return Task.FromResult(new ToolOutput(1, "", stderr));
        });
        Assert.Equal(expected, error.Kind);
        Assert.Equal(expectedRuns, runs);
    }

    [Fact]
    public async Task A_missing_tool_is_reported_without_running_anything()
    {
        bool ran = false;
        var error = await FailureAsync((_, _, _, _) => { ran = true; throw new InvalidOperationException(); }, tool: null);
        Assert.Equal(YouTubeErrorKind.ToolMissing, error.Kind);
        Assert.Contains("yt-dlp.exe", error.Message);
        Assert.False(ran);
    }

    [Fact]
    public async Task Timeout_oversized_output_and_a_blocked_tool_have_their_own_errors()
    {
        Assert.Equal(YouTubeErrorKind.TimedOut, (await FailureAsync((_, _, _, _) => throw new TimeoutException())).Kind);
        Assert.Equal(YouTubeErrorKind.BadMetadata, (await FailureAsync((_, _, _, _) => throw new InvalidDataException())).Kind);
        var blocked = await FailureAsync((_, _, _, _) => throw new Win32Exception(5, @"C:\Users\Anna\yt-dlp.exe denied"));
        Assert.Equal(YouTubeErrorKind.ToolBlocked, blocked.Kind);
        Assert.DoesNotContain("Anna", blocked.Message + blocked.LogDetail);
    }

    [Fact]
    public async Task Cancellation_is_not_an_error_message()
    {
        using var cancelled = new CancellationTokenSource();
        cancelled.Cancel();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(
            () => Resolver((_, _, _, _) => throw new InvalidOperationException()).ResolveAsync(Link(), cancelled.Token));
    }

    // ---- finding yt-dlp ----

    [Fact]
    public void The_bundled_tool_wins_then_the_managed_one_then_path()
    {
        string root = Path.GetFullPath("tool-root");
        string app = Path.Combine(root, "app"), data = Path.Combine(root, "data"), bin = Path.Combine(root, "bin");
        string bundled = Path.Combine(app, "yt-dlp.exe");
        string managed = Path.Combine(data, "OkPlayer", "tools", "yt-dlp.exe");
        string onPath = Path.Combine(bin, "yt-dlp.exe");
        string path = "relative" + Path.PathSeparator + Path.PathSeparator + "." + Path.PathSeparator + bin;
        string? Find(params string[] present) => YouTubeResolver.FindTool(app, data, path, present.Contains);

        Assert.Equal(bundled, Find(onPath, managed, bundled));
        Assert.Equal(managed, Find(onPath, managed));
        Assert.Equal(onPath, Find(onPath));
        Assert.Null(Find());
        // The current folder may hold a downloaded yt-dlp.exe: relative PATH entries are never used.
        Assert.Null(YouTubeResolver.FindTool(app, "", path, candidate => !Path.IsPathFullyQualified(candidate)));
        Assert.Null(YouTubeResolver.FindTool(app, data, null, _ => false));
    }

    // ---- error classification and privacy ----

    [Theory]
    [InlineData("ERROR: [youtube] dQw4w9WgXcQ: Sign in to confirm you’re not a bot. Use --cookies-from-browser or --cookies for the authentication.", YouTubeErrorKind.BotCheck)]
    [InlineData("ERROR: [youtube] x: Unable to download API page: HTTP Error 429: Too Many Requests", YouTubeErrorKind.BotCheck)]
    [InlineData("ERROR: [youtube] x: Sign in to confirm your age. This video may be inappropriate for some users.", YouTubeErrorKind.SignInRequired)]
    [InlineData("ERROR: [youtube] x: Join this channel to get access to members-only content like this video", YouTubeErrorKind.SignInRequired)]
    [InlineData("ERROR: [youtube] x: Private video. Sign in if you've been granted access to this video. Use --cookies for passing account cookies", YouTubeErrorKind.PrivateVideo)]
    [InlineData("WARNING: Skipping age-restricted formats\nERROR: [youtube] x: Video unavailable. This video has been removed by the uploader", YouTubeErrorKind.Unavailable)]
    [InlineData("ERROR: [youtube] x: The uploader has not made this video available. This video is not available in your country", YouTubeErrorKind.Unavailable)]
    [InlineData("ERROR: [youtube] x: Unable to download webpage: [Errno 11001] getaddrinfo failed; update yt-dlp with yt-dlp -U", YouTubeErrorKind.Network)]
    [InlineData("ERROR: [youtube] x: Unable to extract initial player response; please report this issue", YouTubeErrorKind.Outdated)]
    [InlineData("ERROR: something new", YouTubeErrorKind.Failed)]
    [InlineData("", YouTubeErrorKind.Failed)]
    public async Task Stderr_maps_to_an_actionable_error(string stderr, YouTubeErrorKind expected)
    {
        var error = await FailureAsync((_, _, _, _) => Task.FromResult(new ToolOutput(1, "", stderr)));
        Assert.Equal(expected, error.Kind);
        Assert.Equal(YouTubeErrors.Message(expected), error.Message);
        Assert.DoesNotContain("--", error.Title + error.Message);
    }

    [Theory]
    [InlineData(@"ERROR: could not read C:\Users\Anna Maria de Luca\cookies.txt SECRET")]
    [InlineData(@"ERROR: could not read 'C:/Users/SECRET/cookies.txt'")]
    [InlineData("ERROR: could not read /home/SECRET/cookies.txt")]
    [InlineData(@"ERROR: could not read \\nas\SECRET\cookies.txt")]
    [InlineData(@"ERROR: could not read %USERPROFILE%\SECRET.txt")]
    [InlineData("ERROR: bad request {'Cookie': 'SID=SECRET; HSID=SECRET'}")]
    [InlineData("ERROR: bad request Authorization: Bearer SECRET")]
    [InlineData("ERROR: bad option --password SECRET")]
    [InlineData("ERROR: HTTP Error 403 https://rr3.googlevideo.com/videoplayback?expire=1&sig=SECRET")]
    [InlineData("ERROR: https://user:SECRET@www.youtube.com/watch?v=x")]
    [InlineData("ERROR: https://user:SECRET@www.youtube.com/live failed")]
    [InlineData("ERROR: po_token=SECRET rejected")]
    [InlineData("ERROR: visitor AOq0QJ8wRQIgSECRETabcdefghij123456 rejected")]
    [InlineData("ERROR: failed\nTraceback SECRET")]
    public void Private_data_reaches_neither_the_user_nor_the_log(string stderr)
    {
        var error = YouTubeErrors.FromStderr(stderr);
        Assert.DoesNotContain("SECRET", error.LogDetail);
        Assert.DoesNotContain("Luca", error.LogDetail);
        Assert.DoesNotContain("SECRET", error.ToString());
    }

    [Fact]
    public void The_log_keeps_the_readable_part_of_the_reason()
    {
        Assert.Equal("[youtube] dQw4w9WgXcQ: Video unavailable",
            YouTubeErrors.FromStderr("ERROR: [youtube] dQw4w9WgXcQ: Video unavailable").LogDetail);
        Assert.Equal("Unable to open [address] after 3 attempts",
            YouTubeErrors.Redact("ERROR: Unable to open https://media.test/v?sig=SECRET after 3 attempts"));
        Assert.Equal(201, YouTubeErrors.Redact(string.Concat(Enumerable.Repeat("word ", 100))).Length);
    }

    [Fact]
    public void Engine_log_lines_lose_signed_stream_addresses_only()
    {
        Assert.Equal("Failed to open [stream address]",
            YouTubeErrors.RedactStreamAddresses("Failed to open https://rr3---sn.googlevideo.com/videoplayback?sig=SECRET"));
        Assert.Equal("Failed to open [stream address]",
            YouTubeErrors.RedactStreamAddresses("Failed to open edl://!no_clip;%9%https://x;!new_stream;%9%https://y."));
        Assert.Equal("Failed to open https://example.com/movie.mkv",
            YouTubeErrors.RedactStreamAddresses("Failed to open https://example.com/movie.mkv"));
    }

    // ---- the real process runner, with the system shell as the tool ----

    private static Task<ToolOutput> ShellAsync(
        string windows, string unix, TimeSpan timeout, int maxOutput = 1 << 20, CancellationToken cancellation = default)
        => OperatingSystem.IsWindows()
            ? BoundedProcess.RunAsync(
                Path.Combine(Environment.SystemDirectory, "WindowsPowerShell", "v1.0", "powershell.exe"),
                new[] { "-NoProfile", "-NonInteractive", "-Command", windows }, timeout, maxOutput, cancellation)
            : BoundedProcess.RunAsync("/bin/sh", new[] { "-c", unix }, timeout, maxOutput, cancellation);

    [Fact]
    public async Task Both_streams_and_the_exit_code_are_captured()
    {
        ToolOutput output = await ShellAsync(
            "[Console]::Out.Write('out'); [Console]::Error.Write('err'); exit 3", "printf out; printf err >&2; exit 3", Soon);
        Assert.Equal(new ToolOutput(3, "out", "err"), output);
    }

    [Fact]
    public async Task A_tool_that_hangs_is_stopped_at_the_deadline()
    {
        var clock = Stopwatch.StartNew();
        await Assert.ThrowsAsync<TimeoutException>(() => ShellAsync("Start-Sleep 60", "sleep 60", TimeSpan.FromSeconds(1)));
        Assert.True(clock.Elapsed < Soon, $"took {clock.Elapsed}");
    }

    [Fact]
    public async Task Cancelling_stops_the_tool()
    {
        using var cancel = new CancellationTokenSource(TimeSpan.FromSeconds(1));
        var clock = Stopwatch.StartNew();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(
            () => ShellAsync("Start-Sleep 60", "sleep 60", TimeSpan.FromMinutes(2), cancellation: cancel.Token));
        Assert.True(clock.Elapsed < Soon, $"took {clock.Elapsed}");
    }

    [Fact]
    public async Task Output_beyond_the_limit_is_refused()
        => await Assert.ThrowsAsync<InvalidDataException>(() => ShellAsync(
            "[Console]::Out.Write('x' * 5000)", "head -c 5000 /dev/zero", Soon, maxOutput: 1000));

    [Fact]
    public async Task A_file_that_cannot_start_is_reported_as_blocked()
    {
        string notAProgram = Path.Combine(Path.GetTempPath(), $"okplayer-{Guid.NewGuid():N}.exe");
        await File.WriteAllTextAsync(notAProgram, "not a program");
        try
        {
            var resolver = new YouTubeResolver(() => notAProgram, BoundedProcess.RunAsync, Soon);
            var error = await Assert.ThrowsAsync<YouTubeResolveException>(() => resolver.ResolveAsync(Link()));
            Assert.Equal(YouTubeErrorKind.ToolBlocked, error.Kind);
        }
        finally { File.Delete(notAProgram); }
    }
}
