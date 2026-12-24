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
internal sealed record YouTubeToolset(string YtDlp, string? Deno);

/// <summary>Turns a YouTube link into a playable <see cref="YouTubeVideo"/> with yt-dlp.</summary>
public sealed class YouTubeResolver
{
    public delegate Task<ToolOutput> ToolRunner(
        string executable, IReadOnlyList<string> arguments, TimeSpan timeout, CancellationToken cancellation);

    // The single-file Windows build unpacks itself on every start, so allow more than the lookup alone needs.
    private static readonly TimeSpan DefaultTimeout = TimeSpan.FromSeconds(45);

    // The player clients okp-core tries when YouTube asks the default ones for a bot check. yt-dlp asks all of
    // them in one run and keeps the formats of those that answer.
    private const string FallbackClients = "tv,visionos,android_vr,web_embedded,ios_producer,tv_embedded,android_sdkless";

    private readonly Func<IReadOnlyList<YouTubeToolset>> _findTools; // the best first
    private readonly Action? _refused;
    private readonly ToolRunner _run;
    private readonly TimeSpan _timeout;

    /// <param name="updated">The copies the player keeps up to date. They come before the bundled ones.</param>
    public YouTubeResolver(YouTubeTools updated) : this(
        () => Installed(updated), BoundedProcess.RunAsync, DefaultTimeout,
        () => updated.Check(refused: true)) { }

    internal YouTubeResolver(Func<string?> findTool, Func<string?> findRuntime, ToolRunner run, TimeSpan timeout)
        : this(() => Toolsets(null, findTool(), findRuntime()), run, timeout) { }

    /// <param name="refused">Called when YouTube refuses a lookup, which may mean that yt-dlp is out of date.</param>
    internal YouTubeResolver(
        Func<IReadOnlyList<YouTubeToolset>> findTools, ToolRunner run, TimeSpan timeout, Action? refused = null)
    {
        _findTools = findTools;
        _run = run;
        _timeout = timeout;
        _refused = refused;
    }

    /// <summary>The programs on this computer, the best first. Looking for them touches the disk.</summary>
    internal static IReadOnlyList<YouTubeToolset> Installed(YouTubeTools updated) =>
        Toolsets(updated.Paths(), Find("yt-dlp.exe"), Find("deno.exe"));

    /// <summary>What to run, the best first: the updated copies, then what is installed. A Deno of one kind is used
    /// with a yt-dlp of the other when its own is missing.</summary>
    internal static IReadOnlyList<YouTubeToolset> Toolsets(YouTubeToolPaths? updated, string? tool, string? runtime)
    {
        var sets = new List<YouTubeToolset>();
        if (updated?.YtDlp is { } own)
            sets.Add(new YouTubeToolset(own, updated.Deno ?? runtime));
        if (tool is not null)
            sets.Add(new YouTubeToolset(tool, runtime ?? updated?.Deno));
        return sets;
    }

    /// <exception cref="YouTubeResolveException">The video cannot be opened; the message is for the user.</exception>
    /// <exception cref="OperationCanceledException"><paramref name="cancellation"/> was cancelled.</exception>
    public async Task<YouTubeVideo> ResolveAsync(YouTubeLink link, CancellationToken cancellation = default)
    {
        cancellation.ThrowIfCancellationRequested();
        IReadOnlyList<YouTubeToolset> tools = _findTools();
        for (int next = 0; next < tools.Count; next++)
        {
            try
            {
                return await ResolveWithAsync(tools[next], link, cancellation).ConfigureAwait(false);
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

    private async Task<YouTubeVideo> ResolveWithAsync(
        YouTubeToolset tools, YouTubeLink link, CancellationToken cancellation)
    {
        var (tool, runtime) = tools;
        try
        {
            return await ResolveOnceAsync(tool, Arguments(link, runtime), runtime is not null, link, cancellation).ConfigureAwait(false);
        }
        catch (YouTubeResolveException ex) when (ex.Kind == YouTubeErrorKind.BotCheck)
        {
            _refused?.Invoke();
            return await ResolveOnceAsync(
                tool, Arguments(link, runtime, "--extractor-args", "youtube:player_client=" + FallbackClients),
                runtime is not null, link, cancellation)
                .ConfigureAwait(false);
        }
    }

    private async Task<YouTubeVideo> ResolveOnceAsync(
        string tool, IReadOnlyList<string> arguments, bool hasRuntime, YouTubeLink link, CancellationToken cancellation)
    {
        ToolOutput output;
        try
        {
            output = await _run(tool, arguments, _timeout, cancellation).ConfigureAwait(false);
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
    private static IReadOnlyList<string> Arguments(YouTubeLink link, string? runtime, params string[] extra) => new List<string>
    {
        "--ignore-config", "--no-playlist", "--no-warnings", "--skip-download", "--dump-single-json",
        "--socket-timeout", "15",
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
        foreach (string argument in arguments)
            start.ArgumentList.Add(argument); // never a command line built by hand

        using var process = new Process { StartInfo = start };
        process.Start();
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
