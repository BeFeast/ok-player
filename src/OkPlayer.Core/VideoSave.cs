using System;
using System.Collections.Generic;
using System.IO;
using System.Threading;
using System.Threading.Tasks;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

/// <summary>The programs a save runs, as full paths. Null for one that is missing.</summary>
public sealed record SaveTools(string? YtDlp, string? Deno, string? Ffmpeg)
{
    /// <summary>yt-dlp and Deno from where playback takes them. May wait for the disk.</summary>
    /// <param name="updated">The copies the player keeps up to date. They come before the bundled ones.</param>
    /// <param name="ffmpeg">The player's ffmpeg.</param>
    public static SaveTools Find(YouTubeToolPaths? updated, string? ffmpeg) =>
        Best(YouTubeResolver.Toolsets(updated, FindProgram("yt-dlp.exe"), FindProgram("deno.exe")), ffmpeg);

    internal static SaveTools Best(IReadOnlyList<YouTubeToolset> tools, string? ffmpeg) =>
        tools is [var best, ..] ? new(best.YtDlp, best.Deno, ffmpeg) : new(null, null, ffmpeg);

    private static string? FindProgram(string name) => YouTubeResolver.FindTool(
        name, AppContext.BaseDirectory, Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        Environment.GetEnvironmentVariable("PATH"), File.Exists);
}

/// <summary>The online video to save.</summary>
/// <param name="Url">The address of its page, never the signed address of a stream.</param>
/// <param name="Title">Names the file.</param>
/// <param name="Page">What playback has read about it, for the chapters in the file. Null when it was not opened.</param>
public sealed record VideoToSave(string Url, string? Title, bool Live, YouTubeVideo? Page = null);

public enum VideoSavePhase { Running, Saved, Failed }

/// <summary>What to show about a save.</summary>
/// <param name="Title">The name of the file, or that there is none.</param>
/// <param name="Text">What is happening or what went wrong, for the viewer.</param>
/// <param name="Fraction">Null while the length of the work is not known.</param>
/// <param name="SavedPath">The finished file, once there is one.</param>
public sealed record VideoSaveState(
    VideoSavePhase Phase, string Title, string Text, double? Fraction = null, bool CanCancel = false, string? SavedPath = null);

/// <summary>
/// Save Video from the click to the finished file. The rules and the work are the shared core's; this asks for the
/// destination, passes on the player's tools and reports the progress. Use it from one thread, the one with the
/// synchronization context: everything that waits runs on others.
/// </summary>
public sealed class VideoSave : IDisposable
{
    private const string Busy = "A video save is already open";
    private const string Unusable = "Saving videos is not available in this installation.";
    private const string Stopped = "Save canceled";
    private const string NoFfmpeg = "ffmpeg is required to save this video.";

    private static readonly TimeSpan PollInterval = TimeSpan.FromMilliseconds(100);
    private static readonly TimeSpan CloseLimit = TimeSpan.FromSeconds(6);

    private readonly Func<SaveTools> _tools;
    private readonly Func<bool> _isPrivate;
    private readonly Action<string> _log;
    private readonly string _directory;
    private Task<SaveVideoCore?> _core; // another one after Stop
    private ulong? _job; // set while a download runs
    private bool _open;
    private volatile bool _closed;

    /// <param name="directory">The absolute directory of the settings and the history.</param>
    /// <param name="tools">Runs on another thread.</param>
    /// <param name="log">Told why the core cannot be used. May be called on any thread.</param>
    public VideoSave(string directory, Func<SaveTools> tools, Func<bool> isPrivate, Action<string> log)
    {
        (_directory, _tools, _isPrivate, _log) = (directory, tools, isPrivate, log);
        // At once: an interrupted save of an earlier start has left files to remove.
        _core = Task.Run(() => Open(_directory));
    }

    /// <summary>Asks for a file: the suggested name and the extension it must have. Null when the viewer chose none.
    /// </summary>
    /// <param name="problem">Why the last choice would not do, for the viewer. Null the first time.</param>
    public delegate string? DestinationPicker(string suggestedName, string extension, string? problem);

    /// <summary>The progress or the outcome changed. Null when there is nothing to show.</summary>
    public event Action<VideoSaveState?>? Changed;

    /// <summary>Something to tell the viewer in passing.</summary>
    public event Action<string>? Notice;

    /// <summary>Whether this is the address of an online video, as opposed to a file or a title of a library.</summary>
    public static bool IsWebAddress(string? path) =>
        path is not null && (path.StartsWith("https://", StringComparison.OrdinalIgnoreCase)
            || path.StartsWith("http://", StringComparison.OrdinalIgnoreCase));

    /// <summary>Save <paramref name="video"/>. Returns when it is saved, refused, canceled or failed.</summary>
    public async Task RunAsync(VideoToSave video, DestinationPicker pick)
    {
        if (_closed)
            return;
        if (_open)
        {
            Notice?.Invoke(Busy);
            return;
        }
        _open = true;
        Task<SaveVideoCore?> core = _core;
        try
        {
            await SaveAsync(core, video, pick);
        }
        catch (Exception e) when (e is OkpCoreException or ArgumentException or ObjectDisposedException)
        {
            if (_closed)
                return;
            if (core != _core)
            {
                Changed?.Invoke(null);
                Notice?.Invoke(Stopped);
                return;
            }
            _log($"save video: {e.GetType().Name}"); // the message may name the file
            Fail("Something went wrong.");
        }
        finally
        {
            _open = false;
            _job = null;
        }
    }

    /// <summary>Stop the download. The outcome comes through <see cref="Changed"/> and <see cref="Notice"/>.</summary>
    public async Task CancelAsync()
    {
        if (_job is not { } job || await _core is not { } core)
            return;
        try
        {
            var reply = await Task.Run(() => core.Ask(new CancelSave(job)));
            foreach (var change in reply.Events)
                if (!_closed && _job == job && change.Progress is { } progress)
                    Show(progress);
        }
        catch (Exception e) when (e is OkpCoreException or ObjectDisposedException)
        {
            // The player closes, and that stops the download too.
        }
    }

    /// <summary>The player closes: stop the download and wait, for a few seconds at most, until its unfinished files are
    /// gone.</summary>
    public void Dispose()
    {
        if (_closed)
            return;
        _closed = true;
        Await(CloseAsync(_core));
    }

    /// <summary>The process is about to be replaced, for an update: stop a save as <see cref="Dispose"/> does. Another
    /// one can be started afterwards, if the player stays after all.</summary>
    public void Stop()
    {
        if (_closed || !_open)
            return;
        Task closing = CloseAsync(_core);
        _core = closing.ContinueWith(
            _ => Open(_directory), CancellationToken.None, TaskContinuationOptions.None, TaskScheduler.Default);
        Await(closing);
    }

    // On another thread, because a sleeping network folder may hold the clean-up for long. On one of its own, because the
    // shared ones can all be taken: the player would end before its turn came, and leave the unfinished file.
    private static Task CloseAsync(Task<SaveVideoCore?> opened) => Task.Factory.StartNew(() =>
    {
        if (opened.GetAwaiter().GetResult() is not { } core)
            return;
        core.Ask(new CloseSave());
        core.Dispose();
    }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);

    private void Await(Task closing)
    {
        try { closing.Wait(CloseLimit); }
        catch (AggregateException e) { _log($"save video: {e.InnerException!.GetType().Name} while closing"); }
    }

    private async Task SaveAsync(Task<SaveVideoCore?> opened, VideoToSave video, DestinationPicker pick)
    {
        // PATH may name a dead network share.
        SaveTools tools = await Task.Run(_tools);
        if (await opened is not { } core || _closed)
        {
            if (!_closed)
                Fail(Unusable);
            return;
        }
        bool isPrivate = _isPrivate();
        if (SavePage.From(video.Page) is { } page)
            await Task.Run(() => SaveVideoCore.Remember(page));
        var prepared = await Task.Run(() => core.Ask(
            new PrepareSave(video.Url, video.Title, video.Live, isPrivate, tools.YtDlp is not null)));
        if (prepared.Result?.Prepared is not { } destination)
        {
            Fail(prepared.Result?.Unavailable?.Message ?? Busy);
            return;
        }
        if (tools.Ffmpeg is null)
        {
            await Task.Run(() => core.Ask(new DismissSave(destination.JobId)));
            Fail(NoFfmpeg);
            return;
        }
        while (await StartAsync(core, destination, tools, pick))
        {
            _job = destination.JobId;
            if (await FollowAsync(core) is not { } another)
                return;
            _job = null;
            destination = another;
        }
    }

    /// <summary>Ask for a file until one will do. False when there is none and the save is over.</summary>
    private async Task<bool> StartAsync(
        SaveVideoCore core, SaveDestination destination, SaveTools tools, DestinationPicker pick)
    {
        while (!_closed)
        {
            Changed?.Invoke(null); // nothing runs while the viewer chooses
            string? path = pick(destination.SuggestedFilename, destination.RequiredExtension, destination.Message);
            if (_closed)
                return false;
            ulong job = destination.JobId;
            if (path is null)
            {
                await Task.Run(() => core.Ask(new DismissSave(job)));
                return false;
            }
            var reply = await Task.Run(() => core.Ask(new ConfirmSave(job, path, tools.YtDlp, tools.Deno, tools.Ffmpeg)));
            if (_closed)
                return false;
            if (reply.Result?.Unavailable is { } refusal)
            {
                Fail(refusal.Message);
                return false;
            }
            if (reply.Result?.ChooseAgain is not { } another)
            {
                foreach (var change in reply.Events)
                    if (change.Progress is { } progress)
                        Show(progress);
                return true;
            }
            destination = another;
        }
        return false;
    }

    /// <summary>Report the running save until it ends. Not null when it needs another file name.</summary>
    private async Task<SaveDestination?> FollowAsync(SaveVideoCore core)
    {
        while (true)
        {
            await Task.Delay(PollInterval);
            bool isPrivate = _isPrivate();
            var reply = _closed ? null : await Task.Run(() => core.Ask(new PollSave(isPrivate)));
            if (reply is null || _closed)
                return null;
            foreach (var change in reply.Events)
            {
                if (change.Progress is { } progress)
                {
                    Show(progress);
                }
                else if (change.ChooseAgain is { } another)
                {
                    return another;
                }
                else if (change.Saved is { } saved)
                {
                    Changed?.Invoke(new VideoSaveState(
                        VideoSavePhase.Saved, Path.GetFileName(saved.Path), saved.Notice, SavedPath: saved.Path));
                    return null;
                }
                else if (change.Failed is { } failed)
                {
                    Fail(failed.Message);
                    return null;
                }
                else if (change.Canceled is { } canceled)
                {
                    Changed?.Invoke(null);
                    Notice?.Invoke(canceled.Message);
                    return null;
                }
            }
        }
    }

    private void Show(SaveProgress progress) => Changed?.Invoke(new VideoSaveState(
        VideoSavePhase.Running, Path.GetFileName(progress.TargetPath), progress.StageLabel, progress.ProgressFraction,
        progress.CanCancel));

    private void Fail(string reason) => Changed?.Invoke(new VideoSaveState(
        VideoSavePhase.Failed, "Couldn't save the video", reason));

    private SaveVideoCore? Open(string directory)
    {
        try
        {
            return new SaveVideoCore(directory);
        }
        catch (Exception e) when (e is OkpCoreException or DllNotFoundException or EntryPointNotFoundException
            or ArgumentException)
        {
            // Missing, damaged, or older than these functions; or there is no settings directory.
            _log($"save video: not available ({e.GetType().Name})");
            return null;
        }
    }
}
