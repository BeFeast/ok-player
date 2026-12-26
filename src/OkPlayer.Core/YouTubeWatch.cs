using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Core;

/// <summary>
/// Tells the core's YouTube page what the player watches, so that its lists show a video as started or viewed.
/// An open YouTube window is told, because it holds the lists; otherwise a page of its own is used. Nothing goes to
/// YouTube. Call it from the UI thread, and never for a private session.
/// </summary>
public sealed class YouTubeWatch(Func<IYouTubePage> open)
{
    /// <summary>Shorter steps are not worth a write.</summary>
    private const double Step = 5;

    private readonly SerialWorker _queue = new("YouTube marks"); // not the thread pool: the last one comes as the player closes
    private IYouTubePage? _page; // used and set only inside the queue
    private (string Url, double Position, bool Finished)? _last;

    /// <param name="window">The lists of the open YouTube window, or null.</param>
    public void Report(YouTubeBrowser? window, string url, double position, double duration, bool finished)
    {
        if (!double.IsFinite(position) || !double.IsFinite(duration) || duration <= 0 || position <= 0)
            return;
        if (_last is { } last && last.Url == url && last.Finished == finished && Math.Abs(last.Position - position) < Step)
            return;
        _last = (url, position, finished);
        if (window is not null)
        {
            Release(); // it would not see what the window writes
            _ = window.WatchedAsync(url, position, duration, finished);
            return;
        }
        Then(() => (_page ??= open()).Progress(url, position, duration, finished));
    }

    /// <summary>The watch history was cleared, also in a private session: forget how far each video got.</summary>
    /// <param name="window">As for <see cref="Report"/>.</param>
    /// <returns>False when what was watched may still be saved.</returns>
    public async Task<bool> ClearedAsync(YouTubeBrowser? window)
    {
        _last = null;
        Release(); // and with it what an open page remembers
        var cleared = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        Then(() =>
        {
            bool done = false;
            try
            {
                if (window is null)
                    done = YouTubePage.ClearWatched(_page ??= open()).Error is null;
            }
            finally
            {
                cleared.SetResult(done);
            }
        });
        bool gone = await cleared.Task; // a report that was still on its way to the disk is written before
        return window is null ? gone : await window.ClearWatchedAsync();
    }

    /// <summary>The account was signed out or replaced: let go of its lists, which the page read when it opened.</summary>
    public void AccountReplaced() => Release();

    /// <summary>The player closes: wait for what is still being written, but not for long.</summary>
    public void Finish(TimeSpan limit)
    {
        Release();
        var written = new ManualResetEventSlim(); // not disposed: it may be set after the limit
        _queue.Post(written.Set);
        written.Wait(limit);
    }

    private void Release() => Then(() =>
    {
        _page?.Dispose();
        _page = null;
    });

    private void Then(Action step) => _queue.Post(() =>
    {
        try
        {
            step();
        }
        catch (Exception)
        {
            // The place itself is in History. Only the mark in the lists is missing.
        }
    });
}
