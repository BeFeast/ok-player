using OkPlayer.App.Services;
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

/// <summary>What a finished tool printed.</summary>
public sealed record ToolOutput(int ExitCode, string StandardOutput, string StandardError);

/// <summary>A yt-dlp and the Deno it is given, if there is one.</summary>
/// <param name="Own">The player's own copy: the one it keeps up to date, or the one installed with it. Only such a
/// copy is ever given the YouTube sign-in; one found on PATH or put into the tools folder is not.</param>
/// <param name="OwnDeno">The Deno that is the player's own in the same sense, or null. A lookup with the sign-in
/// runs no other.</param>
internal sealed record YouTubeToolset(string YtDlp, string? Deno, bool Own = false, string? OwnDeno = null);

/// <summary>Which videos may be opened with the YouTube sign-in. A video that came in by an address that may not
/// (<see cref="YouTubeLink.AccountVideo"/>) stays without it for as long as the player runs, also when a playlist
/// file, the queue or a repeated open name it by its ordinary address later. Safe from any thread.</summary>
public sealed class YouTubeAccountVideos
{
    private readonly HashSet<string> _withheld = new(StringComparer.Ordinal);

    /// <summary>Take note of a link as it came in. Returns the same link.</summary>
    public YouTubeLink Seen(YouTubeLink link)
    {
        if (!link.AccountVideo)
            lock (_withheld)
                _withheld.Add(link.VideoId);
        return link;
    }

    public bool Allows(YouTubeLink link)
    {
        Seen(link);
        lock (_withheld)
            return link.AccountVideo && !_withheld.Contains(link.VideoId);
    }
}

/// <summary>Turns a YouTube link into a playable <see cref="YouTubeVideo"/> with yt-dlp.</summary>
public sealed class YouTubeResolver
{
    public delegate Task<ToolOutput> ToolRunner(
        string executable, IReadOnlyList<string> arguments, TimeSpan timeout, CancellationToken cancellation);

    // The single-file Windows build unpacks itself on every start, so allow more than the lookup alone needs.
    private static readonly TimeSpan DefaultTimeout = TimeSpan.FromSeconds(45);

    /// <summary>For all runs of one lookup without the sign-in: the viewer has the video or an answer within a
    /// minute.</summary>
    internal static readonly TimeSpan DefaultLimit = TimeSpan.FromSeconds(55);

    /// <summary>What the run with the sign-in has at least, whatever the ones before it took. It is the last one, and for some
    /// videos the only one that can play them.</summary>
    internal static readonly TimeSpan SignedInLeast = TimeSpan.FromSeconds(25);

    // Less is not worth another run after one that did not reach YouTube.
    private static readonly TimeSpan AnotherTry = TimeSpan.FromSeconds(20);

    // How many seconds yt-dlp waits for a connection that says nothing (#1686). It asks again on a new one, up to eight times.
    // With 5 the first run gets over any of them but the last before its time is up; with the 15 of before it was two. The runs
    // after it are more patient with a network that is only slow. One follows a first run that did not reach YouTube only when
    // that failed early: where every answer takes longer than 5 s, all eight tries are over after some 42 s, and no time is
    // left for another.
    private const string FirstSilence = "5", LaterSilence = "8";

    // The player clients okp-core tries when YouTube asks the default ones for a bot check. yt-dlp asks all of
    // them in one run and keeps the formats of those that answer.
    private const string FallbackClients = "tv,visionos,android_vr,web_embedded,ios_producer,tv_embedded,android_sdkless";

    private readonly Func<IReadOnlyList<YouTubeToolset>> _findTools; // the best first
    private readonly Action? _refused;
    private readonly IYouTubeSignIn? _signIn;
    private readonly ToolRunner _run;
    private readonly TimeSpan _timeout, _limit;

    /// <param name="updated">The copies the player keeps up to date. They come before the bundled ones.</param>
    /// <param name="signIn">The sign-in made in the player's own window, for the videos YouTube plays only with
    /// one. Null when the player has no such window.</param>
    public YouTubeResolver(YouTubeTools updated, IYouTubeSignIn? signIn = null) : this(
        () => Installed(updated), BoundedProcess.RunAsync, DefaultTimeout,
        () => updated.Check(refused: true), signIn) { }

    internal YouTubeResolver(Func<string?> findTool, Func<string?> findRuntime, ToolRunner run, TimeSpan timeout)
        : this(() => Toolsets(null, findTool(), findRuntime()), run, timeout) { }

    /// <param name="timeout">For one run of yt-dlp.</param>
    /// <param name="refused">Called when YouTube refuses a lookup, which may mean that yt-dlp is out of date.</param>
    /// <param name="limit">For all runs of a lookup without the sign-in.</param>
    internal YouTubeResolver(
        Func<IReadOnlyList<YouTubeToolset>> findTools, ToolRunner run, TimeSpan timeout, Action? refused = null,
        IYouTubeSignIn? signIn = null, TimeSpan? limit = null)
    {
        _limit = limit ?? DefaultLimit;
        _findTools = findTools;
        _run = run;
        _timeout = timeout;
        _refused = refused;
        _signIn = signIn;
    }

    /// <summary>The programs on this computer, the best first. Looking for them touches the disk.</summary>
    internal static IReadOnlyList<YouTubeToolset> Installed(YouTubeTools updated) =>
        Toolsets(updated.Paths(), Find("yt-dlp.exe"), Find("deno.exe"), AppContext.BaseDirectory);

    /// <summary>What to run, the best first: the updated copies, then what is installed. A Deno of one kind is used
    /// with a yt-dlp of the other when its own is missing.</summary>
    /// <param name="appFolder">Where the player is installed. A yt-dlp found there came with it.</param>
    internal static IReadOnlyList<YouTubeToolset> Toolsets(
        YouTubeToolPaths? updated, string? tool, string? runtime, string? appFolder = null)
    {
        var sets = new List<YouTubeToolset>();
        if (updated?.YtDlp is { } own)
            sets.Add(new YouTubeToolset(own, updated.Deno ?? runtime, Own: true, OwnDeno: OwnDeno()));
        if (tool is not null)
            sets.Add(new YouTubeToolset(tool, runtime ?? updated?.Deno, Own: IsIn(appFolder, tool), OwnDeno: OwnDeno()));
        return sets;

        string? OwnDeno() => updated?.Deno ?? (runtime is not null && IsIn(appFolder, runtime) ? runtime : null);
    }

    private static bool IsIn(string? folder, string file)
    {
        if (string.IsNullOrEmpty(folder) || !Path.IsPathFullyQualified(folder) || !Path.IsPathFullyQualified(file))
            return false;
        string home = Path.TrimEndingDirectorySeparator(Path.GetFullPath(folder));
        return string.Equals(Path.GetDirectoryName(Path.GetFullPath(file)), home, StringComparison.OrdinalIgnoreCase);
    }

    /// <exception cref="YouTubeResolveException">The video cannot be opened; the message is for the user.</exception>
    /// <exception cref="OperationCanceledException"><paramref name="cancellation"/> was cancelled.</exception>
    /// <remarks>Never uses the sign-in.</remarks>
    public Task<YouTubeVideo> ResolveAsync(YouTubeLink link, CancellationToken cancellation = default) =>
        OpenAsync(link, null, cancellation);

    /// <summary>As above, and when YouTube plays the video only for a signed-in account, with the sign-in made in
    /// the player's own window. As everywhere else (<c>okp_core::youtube_access</c>), every open first goes
    /// without it, and a private session never reads it.</summary>
    /// <exception cref="YouTubeResolveException">The video cannot be opened; <see
    /// cref="YouTubeResolveException.Offer"/> says whether signing in may help.</exception>
    /// <param name="privateSession">Asked again at every step: a private session that begins during the lookup
    /// counts from that moment. The player asks <see cref="QueueResume.PrivateLookup"/>.</param>
    public Task<YouTubeVideo> ResolveAsync(
        YouTubeLink link, Func<bool> privateSession, CancellationToken cancellation = default) =>
        OpenAsync(
            link, _signIn is null ? null : new Access(_signIn, privateSession, AccountVideos.Allows(link)), cancellation);

    public Task<YouTubeVideo> ResolveAsync(YouTubeLink link, bool privateSession, CancellationToken cancellation = default) =>
        ResolveAsync(link, () => privateSession, cancellation);

    /// <summary>The videos that stay without the sign-in. Whatever turns an address into a link tells it.</summary>
    public YouTubeAccountVideos AccountVideos { get; } = new();

    /// <param name="Eligible">The address may be opened with the sign-in at all.</param>
    private sealed record Access(IYouTubeSignIn SignIn, Func<bool> Private, bool Eligible);

    private async Task<YouTubeVideo> OpenAsync(YouTubeLink link, Access? access, CancellationToken cancellation)
    {
        cancellation.ThrowIfCancellationRequested();
        IReadOnlyList<YouTubeToolset> tools = _findTools();
        var clock = Stopwatch.StartNew();
        for (int next = 0; next < tools.Count; next++)
        {
            try
            {
                return await ResolveWithAsync(tools[next], link, access, clock, cancellation).ConfigureAwait(false);
            }
            catch (ToolDidNotRunException) when (next + 1 < tools.Count) { /* the next copy may */ }
            catch (ToolDidNotRunException ex)
            {
                throw ex.Error;
            }
        }
        throw new YouTubeResolveException(YouTubeErrorKind.ToolMissing);
    }

    /// <summary>The program itself failed and said nothing about the video.</summary>
    private sealed class ToolDidNotRunException(YouTubeResolveException error) : Exception
    {
        public YouTubeResolveException Error { get; } = error;
    }

    private static bool AsksForSignIn(YouTubeErrorKind kind) =>
        kind is YouTubeErrorKind.BotCheck or YouTubeErrorKind.SignInRequired;

    // The chain of okp-core: yt-dlp as it is, then the player clients that need no sign-in, then the sign-in.
    // A video that asks for an account outright skips the other clients.
    private async Task<YouTubeVideo> ResolveWithAsync(
        YouTubeToolset tools, YouTubeLink link, Access? access, Stopwatch clock, CancellationToken cancellation)
    {
        var (tool, runtime, _, _) = tools;
        YouTubeResolveException refusal;
        try
        {
            return await ResolvePlainAsync(tool, runtime, link, clock, cancellation).ConfigureAwait(false);
        }
        catch (YouTubeResolveException ex) when (AsksForSignIn(ex.Kind))
        {
            refusal = ex;
        }
        if (refusal.Kind == YouTubeErrorKind.BotCheck)
        {
            _refused?.Invoke();
            try
            {
                return await ResolveOnceAsync(
                    tool, Arguments(link, runtime, LaterSilence, "--extractor-args", "youtube:player_client=" + FallbackClients),
                    runtime is not null, link, _limit - clock.Elapsed, cancellation)
                    .ConfigureAwait(false);
            }
            catch (YouTubeResolveException ex) when (AsksForSignIn(ex.Kind))
            {
                refusal = ex;
            }
            // YouTube has answered already, and the viewer is told that, with what signing in can do about it.
            catch (YouTubeResolveException ex) when (ex.Kind == YouTubeErrorKind.TimedOut) { }
        }
        return await ResolveSignedInAsync(tools, link, refusal.Kind, access, clock, cancellation).ConfigureAwait(false);
    }

    /// <summary>yt-dlp as it is. When it did not reach YouTube and there is time, once more and with more patience.</summary>
    private async Task<YouTubeVideo> ResolvePlainAsync(
        string tool, string? runtime, YouTubeLink link, Stopwatch clock, CancellationToken cancellation)
    {
        Task<YouTubeVideo> Run(string silence) => ResolveOnceAsync(
            tool, Arguments(link, runtime, silence), runtime is not null, link, _limit - clock.Elapsed, cancellation);
        try
        {
            return await Run(FirstSilence).ConfigureAwait(false);
        }
        catch (YouTubeResolveException ex) when (ex.Kind == YouTubeErrorKind.Network && _limit - clock.Elapsed >= AnotherTry)
        {
            try
            {
                return await Run(LaterSilence).ConfigureAwait(false);
            }
            catch (YouTubeResolveException later) when (later.Kind == YouTubeErrorKind.TimedOut)
            {
                throw new YouTubeResolveException(YouTubeErrorKind.Network); // that much is known
            }
        }
    }

    /// <summary>The last step: the same lookup with the viewer's YouTube sign-in, when there is one and it may be
    /// used. Otherwise the refusal, with what it offers.</summary>
    private async Task<YouTubeVideo> ResolveSignedInAsync(
        YouTubeToolset tools, YouTubeLink link, YouTubeErrorKind refusal, Access? access, Stopwatch clock,
        CancellationToken cancellation)
    {
        YouTubeSignInOffer Offer(bool used) => YouTubeCookies.Offer(
            canSignIn: access is not null && access.SignIn.Available, privateSession: access?.Private() ?? false,
            ownTool: tools.Own && (access?.Eligible ?? false), usedSignIn: used);

        // A private session does not even look whether there is a sign-in.
        if (access is null || access.Private() || !tools.Own || !access.Eligible)
            throw new YouTubeResolveException(refusal, Offer(used: false));
        using YouTubeSignInRun? run = access.SignIn.Begin();
        if (run is null)
            throw new YouTubeResolveException(refusal, Offer(used: false));
        // Withdrawn between the hand-out and here: no cookies file is written for it.
        if (access.Private() || !run.Allowed)
            throw new YouTubeResolveException(
                refusal, access.Private() ? YouTubeSignInOffer.PrivateSession : YouTubeSignInOffer.Unavailable);

        YouTubeCookieFile file;
        try
        {
            file = YouTubeCookieFile.Write(access.SignIn.CookieFolder, run.Cookies);
        }
        catch (IOException)
        {
            throw new YouTubeResolveException(YouTubeErrorKind.Failed);
        }
        using (file) // gone however the run ends: an answer, a refusal, a crash of yt-dlp, a deadline, a cancellation
        {
            bool ended = false; // yt-dlp ended by itself, so the file is whole
            // A sign-out, a private session that begins, or the player closing stops this run and no other.
            using var stop = CancellationTokenSource.CreateLinkedTokenSource(cancellation, run.Stopped);
            try
            {
                if (access.Private() || !run.Allowed)
                    throw new OperationCanceledException(run.Stopped);
                // Like every signed-in lookup of the core, this one leaves nothing in yt-dlp's cache. The Deno is the
                // player's own or none. Left to itself yt-dlp looks for one in PATH, so its list of runtimes is
                // cleared first: a program from PATH never runs beside the cookies.
                string[] runtime = tools.OwnDeno is null
                    ? new[] { "--no-js-runtimes" }
                    : new[] { "--no-js-runtimes", "--js-runtimes", "deno:" + tools.OwnDeno };
                TimeSpan left = _limit - clock.Elapsed;
                YouTubeVideo video = await ResolveOnceAsync(
                    tools.YtDlp, Arguments(link, null, LaterSilence, runtime.Concat(new[] { "--no-cache-dir", "--cookies", file.Path }).ToArray()),
                    tools.OwnDeno is not null, link, left > SignedInLeast ? left : SignedInLeast, stop.Token).ConfigureAwait(false);
                ended = true;
                if (access.Private() || !run.Allowed)
                    throw new OperationCanceledException(run.Stopped); // withdrawn meanwhile: nothing of it is used
                return video;
            }
            catch (OperationCanceledException) when (!cancellation.IsCancellationRequested)
            {
                // The sign-in was withdrawn, not the open: say why the video does not play.
                throw new YouTubeResolveException(
                    refusal, access.Private() ? YouTubeSignInOffer.PrivateSession : YouTubeSignInOffer.Unavailable);
            }
            catch (YouTubeResolveException ex) when (ex.Kind is not (YouTubeErrorKind.TimedOut or YouTubeErrorKind.BadMetadata))
            {
                ended = true;
                throw AsksForSignIn(ex.Kind) ? new YouTubeResolveException(ex.Kind, Offer(used: true)) : ex;
            }
            catch (ToolDidNotRunException ex)
            {
                throw ex.Error; // the default lookup ran with this copy, so there is no other to try
            }
            finally
            {
                if (ended && !access.Private())
                    KeepRotated(run, file);
            }
        }
    }

    private static void KeepRotated(YouTubeSignInRun run, YouTubeCookieFile file)
    {
        try
        {
            IReadOnlyList<YouTubeCookie> changed = YouTubeCookies.Rotated(run.Cookies, file.ReadBack());
            if (changed.Count > 0)
                run.Rotated(changed); // dropped there unless the same sign-in is still the saved one
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { /* the saved sign-in stays as it was */ }
    }

    private async Task<YouTubeVideo> ResolveOnceAsync(
        string tool, IReadOnlyList<string> arguments, bool hasRuntime, YouTubeLink link, TimeSpan left,
        CancellationToken cancellation)
    {
        if (left <= TimeSpan.Zero)
            throw new YouTubeResolveException(YouTubeErrorKind.TimedOut);
        ToolOutput output;
        try
        {
            output = await _run(tool, arguments, left < _timeout ? left : _timeout, cancellation).ConfigureAwait(false);
        }
        catch (TimeoutException)
        {
            throw new YouTubeResolveException(YouTubeErrorKind.TimedOut);
        }
        catch (InvalidDataException)
        {
            throw new YouTubeResolveException(YouTubeErrorKind.BadMetadata);
        }
        catch (Exception ex) when (ex is Win32Exception or IOException or UnauthorizedAccessException or InvalidOperationException)
        {
            throw new ToolDidNotRunException(new YouTubeResolveException(YouTubeErrorKind.ToolBlocked));
        }
        if (output.ExitCode == 0)
            return YouTubeMetadata.Parse(output.StandardOutput, link);
        YouTubeResolveException error = YouTubeErrors.FromStderr(output.StandardError, hasRuntime);
        // Every verdict of a yt-dlp that works is such a line. A copy with a missing file, or one that does not know
        // an option, ends without it.
        throw output.StandardError.Split('\n').Any(line => line.StartsWith("ERROR:", StringComparison.Ordinal))
            ? error : new ToolDidNotRunException(error);
    }

    /// <summary>The yt-dlp arguments for one link. The user's own yt-dlp configuration is ignored: it can
    /// change the output or run commands. yt-dlp does not know the player's
    /// own tools folder, so the Deno found there is named.</summary>
    private static IReadOnlyList<string> Arguments(
        YouTubeLink link, string? runtime, string silence, params string[] extra) => new List<string>
    {
        // No plugins either: one would run in the same process as the viewer's cookies (as okp-core does).
        "--ignore-config", "--no-plugin-dirs", "--no-playlist", "--no-warnings", "--skip-download", "--dump-single-json",
        "--socket-timeout", silence,
        "--format", "bestvideo[height<=1080]+bestaudio/best[height<=1080]/bestvideo+bestaudio/best",
    }.Concat(runtime is null ? Array.Empty<string>() : new[] { "--js-runtimes", "deno:" + runtime })
        .Concat(extra).Append("--").Append(link.WatchUrl).ToArray();

    private static string? Find(string name) => FindTool(
        name,
        AppContext.BaseDirectory,
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        Environment.GetEnvironmentVariable("PATH"),
        File.Exists);

    /// <summary>What the player does not update itself: a file the user put into %LOCALAPPDATA%\OkPlayer\tools,
    /// then the tool next to the app, then PATH. Relative PATH entries are skipped, so a program lying in the current
    /// folder is never run.</summary>
    internal static string? FindTool(
        string name, string appFolder, string localAppData, string? path, Func<string, bool> exists)
    {
        var folders = new List<string>();
        if (localAppData.Length > 0)
            folders.Add(Path.Combine(localAppData, "OkPlayer", "tools"));
        folders.Add(appFolder);
        foreach (string entry in (path ?? string.Empty).Split(Path.PathSeparator))
            folders.Add(entry.Trim().Trim('"'));
        foreach (string folder in folders)
        {
            if (!Path.IsPathFullyQualified(folder))
                continue;
            string candidate = Path.Combine(folder, name);
            if (exists(candidate))
                return candidate;
        }
        return null;
    }
}

/// <summary>Runs a console tool without a window, with a deadline and bounded output.</summary>
internal static class BoundedProcess
{
    // The metadata of a long video with every caption language runs past 11 MiB.
    private const int MaxOutputBytes = 64 * 1024 * 1024;
    private const int MaxErrorBytes = 64 * 1024;

    // Longer than any run may take, so the folder of a run in another player window is left alone.
    private static readonly TimeSpan AbandonedAfter = TimeSpan.FromHours(1);
    private static readonly string TempRoot = Path.Combine(Path.GetTempPath(), "OkPlayer-tools");

    public static Task<ToolOutput> RunAsync(
        string executable, IReadOnlyList<string> arguments, TimeSpan timeout, CancellationToken cancellation)
        => RunAsync(executable, arguments, timeout, MaxOutputBytes, TempRoot, cancellation);

    /// <exception cref="TimeoutException">The deadline passed; the process tree was killed.</exception>
    /// <exception cref="InvalidDataException">The tool printed more than <paramref name="maxOutputBytes"/>.</exception>
    internal static async Task<ToolOutput> RunAsync(
        string executable, IReadOnlyList<string> arguments, TimeSpan timeout, int maxOutputBytes, string tempRoot,
        CancellationToken cancellation)
    {
        // The single-file yt-dlp unpacks itself into the temp folder and cleans up only when it ends by itself.
        // With a folder of its own, a killed run can be cleaned up here.
        RemoveAbandoned(tempRoot);
        string temp = Path.Combine(tempRoot, Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(temp);
        try
        {
            return await RunInAsync(temp, executable, arguments, timeout, maxOutputBytes, cancellation).ConfigureAwait(false);
        }
        finally
        {
            await RemoveAsync(temp).ConfigureAwait(false);
        }
    }

    private static async Task<ToolOutput> RunInAsync(
        string temp, string executable, IReadOnlyList<string> arguments, TimeSpan timeout, int maxOutputBytes,
        CancellationToken cancellation)
    {
        var start = new ProcessStartInfo
        {
            FileName = executable,
            WorkingDirectory = Path.GetDirectoryName(executable) ?? string.Empty,
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        foreach (string variable in new[] { "TEMP", "TMP", "TMPDIR" })
            start.Environment[variable] = temp;
        start.Environment["YTDLP_NO_PLUGINS"] = "1"; // yt-dlp loads no plugin, whatever its arguments say
        foreach (string argument in arguments)
            start.ArgumentList.Add(argument); // never a command line built by hand

        using var process = new Process { StartInfo = start };
        cancellation.ThrowIfCancellationRequested(); // a run that was called off does not start at all
        process.Start();
        PlayerTools.Join(process);
        using var limit = CancellationTokenSource.CreateLinkedTokenSource(cancellation);
        limit.CancelAfter(timeout);
        try
        {
            process.StandardInput.Close(); // a prompt must fail, not wait
            Task<(byte[] Bytes, bool Truncated)> output = ReadAsync(process.StandardOutput.BaseStream, maxOutputBytes, () => Kill(process));
            Task<(byte[] Bytes, bool Truncated)> error = ReadAsync(process.StandardError.BaseStream, MaxErrorBytes, null);
            // WaitAsync, because a pending read of a Windows pipe does not react to a token.
            await Task.WhenAll(output, error).WaitAsync(limit.Token).ConfigureAwait(false);
            await process.WaitForExitAsync(limit.Token).ConfigureAwait(false);
            if (output.Result.Truncated)
                throw new InvalidDataException("The tool printed too much.");
            return new ToolOutput(process.ExitCode, Encoding.UTF8.GetString(output.Result.Bytes), Encoding.UTF8.GetString(error.Result.Bytes));
        }
        catch (OperationCanceledException)
        {
            await Task.Run(() => Kill(process), CancellationToken.None).ConfigureAwait(false); // not on the thread that cancelled
            cancellation.ThrowIfCancellationRequested();
            throw new TimeoutException();
        }
        finally
        {
            Kill(process); // no-op after a normal exit; a failed read must not leave the tool running
        }
    }

    // Keeps the first maxBytes and drains the rest, so a full pipe cannot block the tool.
    private static async Task<(byte[] Bytes, bool Truncated)> ReadAsync(Stream stream, int maxBytes, Action? onOverflow)
    {
        using var kept = new MemoryStream();
        var buffer = new byte[64 * 1024];
        bool truncated = false;
        int read;
        while ((read = await stream.ReadAsync(buffer).ConfigureAwait(false)) > 0)
        {
            int room = maxBytes - (int)kept.Length;
            kept.Write(buffer, 0, Math.Min(read, room));
            if (read > room && !truncated)
            {
                truncated = true;
                onOverflow?.Invoke();
            }
        }
        return (kept.ToArray(), truncated);
    }

    // Windows refuses to delete the files of a killed process until the process is really gone.
    private static async Task RemoveAsync(string folder)
    {
        for (int attempt = 0; attempt < 20; attempt++)
        {
            try
            {
                Directory.Delete(folder, recursive: true);
                return;
            }
            catch (DirectoryNotFoundException) { return; }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                await Task.Delay(100).ConfigureAwait(false);
            }
        }
        // Still held, e.g. by a virus scan: RemoveAbandoned gets it in a later run.
    }

    // What a run leaves when the player itself exits or crashes in the middle of it.
    private static void RemoveAbandoned(string tempRoot)
    {
        if (!Directory.Exists(tempRoot))
            return;
        foreach (string folder in Directory.GetDirectories(tempRoot))
        {
            try
            {
                if (Guid.TryParseExact(Path.GetFileName(folder), "N", out _) // never a folder this class did not name
                    && DateTime.UtcNow - Directory.GetLastWriteTimeUtc(folder) > AbandonedAfter)
                    Directory.Delete(folder, recursive: true);
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { /* the next run tries again */ }
        }
    }

    private static void Kill(Process process)
    {
        try { if (!process.HasExited) process.Kill(entireProcessTree: true); }
        catch { /* already gone */ }
    }
}
