using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core;

/// <summary>What a finished tool printed.</summary>
public sealed record ToolOutput(int ExitCode, string StandardOutput, string StandardError);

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

    private readonly Func<string?> _findTool;
    private readonly ToolRunner _run;
    private readonly TimeSpan _timeout;

    public YouTubeResolver() : this(FindTool, BoundedProcess.RunAsync, DefaultTimeout) { }

    internal YouTubeResolver(Func<string?> findTool, ToolRunner run, TimeSpan timeout)
    {
        _findTool = findTool;
        _run = run;
        _timeout = timeout;
    }

    /// <exception cref="YouTubeResolveException">The video cannot be opened; the message is for the user.</exception>
    /// <exception cref="OperationCanceledException"><paramref name="cancellation"/> was cancelled.</exception>
    public async Task<YouTubeVideo> ResolveAsync(YouTubeLink link, CancellationToken cancellation = default)
    {
        cancellation.ThrowIfCancellationRequested();
        string tool = _findTool() ?? throw new YouTubeResolveException(YouTubeErrorKind.ToolMissing);
        try
        {
            return await ResolveOnceAsync(tool, Arguments(link), link, cancellation).ConfigureAwait(false);
        }
        catch (YouTubeResolveException ex) when (ex.Kind == YouTubeErrorKind.BotCheck)
        {
            return await ResolveOnceAsync(
                tool, Arguments(link, "--extractor-args", "youtube:player_client=" + FallbackClients), link, cancellation)
                .ConfigureAwait(false);
        }
    }

    private async Task<YouTubeVideo> ResolveOnceAsync(
        string tool, IReadOnlyList<string> arguments, YouTubeLink link, CancellationToken cancellation)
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
            throw new YouTubeResolveException(YouTubeErrorKind.BadMetadata, "too much metadata");
        }
        catch (Exception ex) when (ex is Win32Exception or IOException or UnauthorizedAccessException or InvalidOperationException)
        {
            throw new YouTubeResolveException(YouTubeErrorKind.ToolBlocked, ex.GetType().Name);
        }
        return output.ExitCode == 0
            ? YouTubeMetadata.Parse(output.StandardOutput, link)
            : throw YouTubeErrors.FromStderr(output.StandardError);
    }

    /// <summary>The yt-dlp arguments for one link. The user's own yt-dlp configuration is ignored: it can
    /// change the output or run commands.</summary>
    private static IReadOnlyList<string> Arguments(YouTubeLink link, params string[] extra) => new List<string>
    {
        "--ignore-config", "--no-playlist", "--no-warnings", "--skip-download", "--dump-single-json",
        "--socket-timeout", "15",
        "--format", "bestvideo[height<=1080]+bestaudio/best[height<=1080]/bestvideo+bestaudio/best",
    }.Concat(extra).Append("--").Append(link.WatchUrl).ToArray();

    private static string? FindTool() => FindTool(
        AppContext.BaseDirectory,
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        Environment.GetEnvironmentVariable("PATH"),
        File.Exists);

    /// <summary>yt-dlp next to the app, then the player's own tools folder, then PATH. Relative PATH entries
    /// are skipped, so a yt-dlp.exe lying in the current folder is never run.</summary>
    internal static string? FindTool(string appFolder, string localAppData, string? path, Func<string, bool> exists)
    {
        const string name = "yt-dlp.exe";
        var folders = new List<string> { appFolder };
        if (localAppData.Length > 0)
            folders.Add(Path.Combine(localAppData, "OkPlayer", "tools"));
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

    public static Task<ToolOutput> RunAsync(
        string executable, IReadOnlyList<string> arguments, TimeSpan timeout, CancellationToken cancellation)
        => RunAsync(executable, arguments, timeout, MaxOutputBytes, cancellation);

    /// <exception cref="TimeoutException">The deadline passed; the process tree was killed.</exception>
    /// <exception cref="InvalidDataException">The tool printed more than <paramref name="maxOutputBytes"/>.</exception>
    internal static async Task<ToolOutput> RunAsync(
        string executable, IReadOnlyList<string> arguments, TimeSpan timeout, int maxOutputBytes, CancellationToken cancellation)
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

    private static void Kill(Process process)
    {
        try { if (!process.HasExited) process.Kill(entireProcessTree: true); }
        catch { /* already gone */ }
    }
}
