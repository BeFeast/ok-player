using System.ComponentModel;
using System.Diagnostics;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Tests;

public class YouTubeResolverTests
{
    private static readonly TimeSpan Soon = TimeSpan.FromSeconds(30);

    private static YouTubeLink Link()
    {
        YouTubeLink.Classify("https://youtu.be/dQw4w9WgXcQ?si=secret", out var link);
        return link!;
    }

    private static YouTubeResolver Resolver(YouTubeResolver.ToolRunner run, string? tool = "yt-dlp.exe", string? runtime = "deno.exe")
        => new(() => tool, () => runtime, run, Soon);

    private static async Task<YouTubeResolveException> FailureAsync(
        YouTubeResolver.ToolRunner run, string? tool = "yt-dlp.exe", string? runtime = "deno.exe")
        => await Assert.ThrowsAsync<YouTubeResolveException>(() => Resolver(run, tool, runtime).ResolveAsync(Link()));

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

    /// <summary>#1686: yt-dlp asks again on a new connection, so with short waits it gets over many that say nothing.</summary>
    [Fact]
    public async Task A_silent_connection_costs_the_first_run_five_seconds_and_a_later_one_eight()
    {
        var silences = new List<string>();
        await FailureAsync((_, arguments, _, _) =>
        {
            silences.Add(arguments[arguments.ToList().IndexOf("--socket-timeout") + 1]);
            return Task.FromResult(new ToolOutput(1, "", "ERROR: [youtube] x: Sign in to confirm you're not a bot"));
        });
        Assert.Equal(["5", "8"], silences);
    }

    // What yt-dlp 2026.12.12 says when nobody has answered it eight times.
    private const string Silent = "ERROR: [youtube] x: Unable to download API page: "
        + "HTTPSConnectionPool(host='www.youtube.com', port=443): Read timed out. (read timeout=5.0) (caused by TransportError)";

    /// <summary>One more try, a patient one, and only when it has the time to come to something.</summary>
    [Theory]
    [InlineData(55, new[] { "5", "8" })]
    [InlineData(19, new[] { "5" })]
    public async Task When_YouTube_never_answers_the_viewer_is_told_that_and_not_asked_to_sign_in(int limit, string[] expected)
    {
        var silences = new List<string>();
        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() => Limited((arguments, _) =>
        {
            silences.Add(arguments[arguments.ToList().IndexOf("--socket-timeout") + 1]);
            return new ToolOutput(1, "", Silent);
        }, limit).ResolveAsync(Link()));
        Assert.Equal(YouTubeErrorKind.Network, error.Kind);
        Assert.Equal(expected, silences);
    }

    /// <summary>What the second try finds out counts, unless that is nothing.</summary>
    [Theory]
    [InlineData("plays", null, 2)]
    [InlineData("no time", YouTubeErrorKind.Network, 2)]
    [InlineData("ERROR: [youtube] x: Private video", YouTubeErrorKind.PrivateVideo, 2)]
    [InlineData("ERROR: [youtube] x: Sign in to confirm you're not a bot", YouTubeErrorKind.BotCheck, 3)] // then the other clients
    public async Task A_network_that_is_only_slow_gets_a_second_try(string second, YouTubeErrorKind? expected, int expectedRuns)
    {
        int runs = 0;
        var resolver = Limited((_, _) => ++runs == 1 ? new ToolOutput(1, "", Silent) : second switch
        {
            "plays" => new ToolOutput(0, """{"title":"T","url":"https://media.test/v"}""", ""),
            "no time" => throw new TimeoutException(),
            _ => new ToolOutput(1, "", second),
        }, 55);
        if (expected is null)
            Assert.Equal("T", (await resolver.ResolveAsync(Link())).Title);
        else
            Assert.Equal(expected, (await Assert.ThrowsAsync<YouTubeResolveException>(() => resolver.ResolveAsync(Link()))).Kind);
        Assert.Equal(expectedRuns, runs);
    }

    private static YouTubeResolver Limited(Func<IReadOnlyList<string>, TimeSpan, ToolOutput> run, int seconds) => new(
        () => [new YouTubeToolset("yt-dlp.exe", null, Own: true)],
        (_, arguments, timeout, _) => Task.Run(() => run(arguments, timeout)), TimeSpan.FromHours(1),
        limit: TimeSpan.FromSeconds(seconds));

    /// <summary>All runs of a lookup without the sign-in share one limit, so the viewer has an answer within a minute.</summary>
    [Fact]
    public async Task A_later_run_has_only_the_time_that_is_left()
    {
        Assert.True(YouTubeResolver.DefaultLimit < TimeSpan.FromMinutes(1));
        var limits = new List<TimeSpan>();
        var limit = TimeSpan.FromSeconds(20);
        var resolver = new YouTubeResolver(() => [new YouTubeToolset("yt-dlp.exe", null, Own: true)], async (_, _, timeout, _) =>
        {
            limits.Add(timeout);
            await Task.Delay(300);
            return new ToolOutput(1, "", "ERROR: [youtube] x: Sign in to confirm you're not a bot");
        }, TimeSpan.FromHours(1), limit: limit);
        await Assert.ThrowsAsync<YouTubeResolveException>(() => resolver.ResolveAsync(Link()));
        Assert.Equal(2, limits.Count);
        Assert.InRange(limits[0], TimeSpan.Zero, limit);
        Assert.InRange(limits[1], TimeSpan.Zero, limits[0] - TimeSpan.FromMilliseconds(250));

        int runs = 0;
        resolver = new YouTubeResolver(() => [new YouTubeToolset("yt-dlp.exe", null, Own: true)], async (_, _, _, _) =>
        {
            runs++;
            await Task.Delay(100);
            return new ToolOutput(1, "", "ERROR: [youtube] x: Sign in to confirm you're not a bot");
        }, Soon, limit: TimeSpan.FromMilliseconds(50));
        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() => resolver.ResolveAsync(Link()));
        Assert.Equal((YouTubeErrorKind.BotCheck, 1), (error.Kind, runs)); // no run starts after it, and what YouTube said counts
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
        Assert.DoesNotContain("Anna", blocked.ToString());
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

    [Theory]
    [InlineData("yt-dlp.exe")]
    [InlineData("deno.exe")]
    public void The_managed_tools_folder_wins_then_the_bundled_tool_then_path(string toolName)
    {
        string root = Path.GetFullPath("tool-root");
        string app = Path.Combine(root, "app"), data = Path.Combine(root, "data"), bin = Path.Combine(root, "bin");
        string bundled = Path.Combine(app, toolName);
        string managed = Path.Combine(data, "OkPlayer", "tools", toolName);
        string onPath = Path.Combine(bin, toolName);
        string path = "relative" + Path.PathSeparator + Path.PathSeparator + "." + Path.PathSeparator + bin;
        string? Find(params string[] present) => YouTubeResolver.FindTool(toolName, app, data, path, present.Contains);

        Assert.Equal(managed, Find(onPath, bundled, managed));
        Assert.Equal(bundled, Find(onPath, bundled));
        Assert.Equal(onPath, Find(onPath));
        Assert.Null(Find());
        // The current folder may hold a downloaded binary: relative PATH entries are never used.
        Assert.Null(YouTubeResolver.FindTool(toolName, app, "", path, candidate => !Path.IsPathFullyQualified(candidate)));
        Assert.Null(YouTubeResolver.FindTool(toolName, app, data, null, _ => false));
    }

    // ---- the copies the player keeps up to date ----

    private static readonly YouTubeToolset Updated = new("updated-yt-dlp.exe", "updated-deno.exe", Own: true);
    private static readonly YouTubeToolset Bundled = new("yt-dlp.exe", "deno.exe");

    [Fact]
    public void The_updated_copies_come_before_the_installed_ones()
    {
        static IReadOnlyList<(string, string?)> Pairs(IReadOnlyList<YouTubeToolset> sets) => sets.Select(set => (set.YtDlp, set.Deno)).ToList();
        IReadOnlyList<(string, string?)> Sets(string? ownTool, string? ownDeno, string? tool, string? deno) =>
            Pairs(YouTubeResolver.Toolsets(new YouTubeToolPaths(ownTool, ownDeno, Updating: false), tool, deno));
        (string, string?) updated = (Updated.YtDlp, Updated.Deno), bundled = (Bundled.YtDlp, Bundled.Deno);

        Assert.Equal([updated, bundled], Sets(Updated.YtDlp, Updated.Deno, Bundled.YtDlp, Bundled.Deno));
        Assert.Equal([updated], Sets(Updated.YtDlp, Updated.Deno, null, null));
        // Only one of the two was updated yet.
        Assert.Equal([(Updated.YtDlp, Bundled.Deno), bundled], Sets(Updated.YtDlp, null, Bundled.YtDlp, Bundled.Deno));
        Assert.Equal([(Bundled.YtDlp, Updated.Deno)], Sets(null, Updated.Deno, Bundled.YtDlp, null));
        Assert.Equal([bundled], Pairs(YouTubeResolver.Toolsets(null, Bundled.YtDlp, Bundled.Deno)));
        Assert.Empty(YouTubeResolver.Toolsets(null, null, Bundled.Deno));
        Assert.Equal([true, false], YouTubeResolver.Toolsets(
            new YouTubeToolPaths(Updated.YtDlp, null, Updating: false), Bundled.YtDlp, null).Select(set => set.Own));
    }

    [Fact]
    public void A_video_is_saved_with_the_tools_that_playback_tries_first()
    {
        Assert.Equal(new SaveTools(Updated.YtDlp, Updated.Deno, "ffmpeg"), SaveTools.Best([Updated, Bundled], "ffmpeg"));
        Assert.Equal(new SaveTools(null, null, "ffmpeg"), SaveTools.Best([], "ffmpeg"));
    }

    /// <summary>Resolve with both copies. The updated one does what is given, the bundled one works.</summary>
    private static async Task<(List<string> Runs, YouTubeVideo Video)> WithUpdatedAsync(Func<ToolOutput> updated)
    {
        var runs = new List<string>();
        var resolver = new YouTubeResolver(() => [Updated, Bundled], (tool, arguments, _, _) =>
        {
            runs.Add(tool + " " + arguments[arguments.ToList().IndexOf("--js-runtimes") + 1]);
            return Task.FromResult(tool == Updated.YtDlp
                ? updated() : new ToolOutput(0, """{"url":"https://media.test/bundled"}""", ""));
        }, Soon);
        return (runs, await resolver.ResolveAsync(Link()));
    }

    [Fact]
    public async Task An_updated_copy_that_does_not_run_leaves_the_video_to_the_bundled_one()
    {
        Func<ToolOutput>[] broken =
        [
            () => throw new Win32Exception(193, "not a valid application"),
            () => new ToolOutput(-1073741515, "", ""), // a DLL is missing
            () => new ToolOutput(1, "", "[PYI-4242:ERROR] Failed to load Python DLL"),
            () => new ToolOutput(2, "", "Usage: yt-dlp.exe [OPTIONS] URL\n\nyt-dlp.exe: error: no such option: --x"),
        ];
        foreach (var updated in broken)
        {
            var (runs, video) = await WithUpdatedAsync(updated);
            Assert.Equal(["updated-yt-dlp.exe deno:updated-deno.exe", "yt-dlp.exe deno:deno.exe"], runs);
            Assert.Equal("https://media.test/bundled", video.MediaUrl);
        }
    }

    [Fact]
    public async Task An_updated_copy_that_works_has_the_last_word()
    {
        var (runs, video) = await WithUpdatedAsync(
            () => new ToolOutput(0, """{"url":"https://media.test/updated"}""", ""));
        Assert.Equal("https://media.test/updated", video.MediaUrl);
        Assert.Single(runs);

        int asked = 0;
        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() => WithUpdatedAsync(() =>
        {
            asked++;
            return new ToolOutput(1, "", "ERROR: [youtube] x: Private video");
        }));
        Assert.Equal((YouTubeErrorKind.PrivateVideo, 1), (error.Kind, asked));
    }

    [Theory]
    [InlineData("ERROR: [youtube] x: Sign in to confirm you're not a bot", 1)]
    [InlineData("ERROR: [youtube] x: Private video", 0)]
    public async Task A_refusal_of_YouTube_asks_for_a_newer_copy(string stderr, int expected)
    {
        int refused = 0;
        var resolver = new YouTubeResolver(
            () => [Bundled], (_, _, _, _) => Task.FromResult(new ToolOutput(1, "", stderr)), Soon, () => refused++);
        await Assert.ThrowsAsync<YouTubeResolveException>(() => resolver.ResolveAsync(Link()));
        Assert.Equal(expected, refused);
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
    [InlineData("Usage: yt-dlp.exe [OPTIONS] URL\n\nyt-dlp.exe: error: no such option: --js-runtimes", YouTubeErrorKind.Outdated)]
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
    [InlineData("ERROR: [youtube] dQw4w9WgXcQ: Video unavailable", "Unavailable")]
    [InlineData("ERROR: [youtube] dQw4w9WgXcQ: Private video", "PrivateVideo")]
    [InlineData(@"ERROR: could not read C:\Users\Anna Maria\cookies.txt dQw4w9WgXcQ", "Failed")]
    [InlineData("ERROR: https://user:SECRET@www.youtube.com/watch?v=dQw4w9WgXcQ&sig=SECRET", "Failed")]
    public void The_log_names_only_the_kind_of_failure(string stderr, string kind)
    {
        var error = YouTubeErrors.FromStderr(stderr, hasRuntime: true);
        Assert.Equal("youtube open failed: " + kind, YouTubeErrors.LogLine(error));
        foreach (string secret in new[] { "dQw4w9WgXcQ", "Anna", "SECRET" })
            Assert.DoesNotContain(secret, error.ToString());
    }

    [Fact]
    public void An_unexpected_error_is_logged_by_type()
        => Assert.Equal("youtube open failed: IOException",
            YouTubeErrors.LogLine(new IOException("https://www.youtube.com/watch?v=dQw4w9WgXcQ")));

    // ---- the JavaScript runtime ----

    [Theory]
    [InlineData("ERROR: [youtube] x: Requested format is not available. Use --list-formats for a list of available formats", YouTubeErrorKind.Outdated)]
    [InlineData("ERROR: [youtube] x: No video formats found!", YouTubeErrorKind.Unavailable)]
    public async Task Missing_formats_are_blamed_on_a_missing_deno(string stderr, YouTubeErrorKind withDeno)
    {
        YouTubeResolver.ToolRunner run = (_, _, _, _) => Task.FromResult(new ToolOutput(1, "", stderr));

        var error = await FailureAsync(run, runtime: null);
        Assert.Equal(YouTubeErrorKind.RuntimeMissing, error.Kind);
        Assert.Contains("Deno", error.Title);
        Assert.Contains("deno.exe", error.Message);

        Assert.Equal(withDeno, (await FailureAsync(run)).Kind);
    }

    [Theory]
    [InlineData("ERROR: [youtube] x: Video unavailable", YouTubeErrorKind.Unavailable)]
    [InlineData("ERROR: [youtube] x: Private video", YouTubeErrorKind.PrivateVideo)]
    [InlineData("ERROR: [youtube] x: getaddrinfo failed", YouTubeErrorKind.Network)]
    public async Task Other_failures_keep_their_cause_without_deno(string stderr, YouTubeErrorKind expected)
        => Assert.Equal(expected, (await FailureAsync(
            (_, _, _, _) => Task.FromResult(new ToolOutput(1, "", stderr)), runtime: null)).Kind);

    [Theory]
    [InlineData(null)]
    [InlineData(@"C:\Program Files\Deno\deno.exe")]
    public async Task Every_run_names_the_deno_that_was_found(string? runtime)
    {
        var runs = new List<IReadOnlyList<string>>();
        await FailureAsync((_, arguments, _, _) =>
        {
            runs.Add(arguments);
            return Task.FromResult(new ToolOutput(1, "", "ERROR: [youtube] x: Sign in to confirm you're not a bot"));
        }, runtime: runtime);
        Assert.Equal(2, runs.Count);
        foreach (var run in runs)
        {
            int at = run.ToList().IndexOf("--js-runtimes");
            Assert.Equal(runtime is null ? null : "deno:" + runtime, at < 0 ? null : run[at + 1]);
        }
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

    // Never the system temp folder itself: the runner removes old run folders from its root.
    private static readonly string OwnTempRoot = Path.Combine(Path.GetTempPath(), "okplayer-test-runs");

    private static Task<ToolOutput> ShellAsync(
        string windows, string unix, TimeSpan timeout, int maxOutput = 1 << 20, CancellationToken cancellation = default,
        string? tempRoot = null)
        => OperatingSystem.IsWindows()
            ? BoundedProcess.RunAsync(
                Path.Combine(Environment.SystemDirectory, "WindowsPowerShell", "v1.0", "powershell.exe"),
                new[] { "-NoProfile", "-NonInteractive", "-Command", windows }, timeout, maxOutput, tempRoot ?? OwnTempRoot, cancellation)
            : BoundedProcess.RunAsync("/bin/sh", new[] { "-c", unix }, timeout, maxOutput, tempRoot ?? OwnTempRoot, cancellation);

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
            var resolver = new YouTubeResolver(() => notAProgram, () => null, BoundedProcess.RunAsync, Soon);
            var error = await Assert.ThrowsAsync<YouTubeResolveException>(() => resolver.ResolveAsync(Link()));
            Assert.Equal(YouTubeErrorKind.ToolBlocked, error.Kind);
        }
        finally { File.Delete(notAProgram); }
    }

    // ---- the temp folder of a run ----

    private static async Task InTempRootAsync(Func<string, Task> test)
    {
        string root = Path.Combine(Path.GetTempPath(), $"okplayer-test-{Guid.NewGuid():N}");
        Directory.CreateDirectory(root);
        try { await test(root); }
        finally { Directory.Delete(root, recursive: true); }
    }

    // Like the single-file yt-dlp: unpack into the temp folder, keep a file open, and get no chance to clean up.
    private const string UnpackOnWindows =
        "$d = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) '_MEI1'); "
        + "$f = [IO.File]::Create((Join-Path $d.FullName 'python.dll')); ";
    private const string UnpackOnUnix = "mkdir \"$TMPDIR/_MEI1\"; exec 3>\"$TMPDIR/_MEI1/python.dll\"; ";

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public Task A_killed_tool_leaves_nothing_in_the_temp_folder(bool cancelled) => InTempRootAsync(async root =>
    {
        using var cancel = new CancellationTokenSource();
        Task<ToolOutput> run = ShellAsync(UnpackOnWindows + "Start-Sleep 60", UnpackOnUnix + "sleep 60",
            cancelled ? TimeSpan.FromMinutes(2) : TimeSpan.FromSeconds(8), cancellation: cancel.Token, tempRoot: root);
        while (!run.IsCompleted && Directory.GetFiles(root, "python.dll", SearchOption.AllDirectories).Length == 0)
            await Task.Delay(50);
        Assert.False(run.IsCompleted, "the tool was not unpacked in time");

        if (cancelled)
            cancel.Cancel();
        Exception error = (await Record.ExceptionAsync(() => run))!;
        Assert.Equal(cancelled, error is OperationCanceledException);
        Assert.Equal(!cancelled, error is TimeoutException);
        Assert.Empty(Directory.GetFileSystemEntries(root));
    });

    [Fact]
    public Task A_finished_tool_leaves_nothing_either() => InTempRootAsync(async root =>
    {
        ToolOutput output = await ShellAsync(UnpackOnWindows + "[Console]::Out.Write($d.FullName)",
            UnpackOnUnix + "printf %s \"$TMPDIR/_MEI1\"", Soon, tempRoot: root);
        Assert.StartsWith(root, output.StandardOutput);
        Assert.Empty(Directory.GetFileSystemEntries(root));
    });

    [Fact]
    public Task Only_run_folders_of_an_earlier_crash_are_removed() => InTempRootAsync(async root =>
    {
        string crashed = Directory.CreateDirectory(Path.Combine(root, Guid.NewGuid().ToString("N"))).FullName;
        string running = Directory.CreateDirectory(Path.Combine(root, Guid.NewGuid().ToString("N"))).FullName;
        string foreign = Directory.CreateDirectory(Path.Combine(root, "somebody-elses-folder")).FullName;
        await File.WriteAllTextAsync(Path.Combine(crashed, "python.dll"), "x");
        Directory.SetLastWriteTimeUtc(crashed, DateTime.UtcNow.AddHours(-2));
        Directory.SetLastWriteTimeUtc(foreign, DateTime.UtcNow.AddHours(-2));

        await ShellAsync("exit 0", "exit 0", Soon, tempRoot: root);
        Assert.Equal(new[] { foreign, running }.Order(), Directory.GetFileSystemEntries(root).Order());
    });
}
