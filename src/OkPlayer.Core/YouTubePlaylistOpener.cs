using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

/// <summary>How reading a playlist ended: a queue to open, or why there is none.</summary>
/// <param name="Queue">Opened at its first entry. Null when the playlist could not be read.</param>
/// <param name="Notice">Something the viewer should know about the queue, or null.</param>
/// <param name="Problem">A title and a text for the viewer when there is no queue.</param>
/// <param name="LogLine">The kind of failure for the log. It says nothing about the playlist.</param>
public sealed record YouTubePlaylistAnswer(
    Playlist? Queue, string? Notice = null, (string Title, string Message)? Problem = null, string? LogLine = null);

/// <summary>
/// Opens a YouTube playlist as the player's queue. What plays goes on until the playlist was read. Only the page of
/// the playlist is asked for: each video is looked up when the queue gets to it. Titles are kept in memory only. Call
/// it from the UI thread.
/// </summary>
public sealed class YouTubePlaylistOpener
{
    public delegate YouTubePlaylist PlaylistReader(string page, CancellationToken cancellation);

    /// <summary>How many videos from the start may turn out to be gone. What YouTube lists can be out of date, but a
    /// whole list of dead videos must not be tried one by one. As <c>expand_playlist</c> of the shared core.</summary>
    internal const int FirstAttempts = 3;

    // The time a single video gets, too: the single-file yt-dlp unpacks itself on every start.
    private static readonly TimeSpan Limit = TimeSpan.FromSeconds(45);

    private readonly PlaylistReader _read;
    private readonly Dictionary<string, string> _titles = new(StringComparer.Ordinal); // the ids differ by case
    private CancellationTokenSource? _reading;
    private (Playlist Queue, string Video, int Attempts)? _start;

    public YouTubePlaylistOpener(YouTubeTools updated) : this((page, cancellation) =>
    {
        updated.Check(); // for a player that stays open for days; this lookup does not wait for it
        try
        {
            var tools = YouTubeResolver.Installed(updated).Select(tool => tool.YtDlp).ToList();
            return YouTubePlaylistPage.Read(page, tools, Limit, cancellation);
        }
        catch (YouTubePlaylistException e) when (e.Class == "bot-check")
        {
            updated.Check(refused: true);
            throw;
        }
    }) { }

    internal YouTubePlaylistOpener(PlaylistReader read) => _read = read;

    /// <summary>How often <see cref="ReadAsync"/> asks whether something else was chosen.</summary>
    internal TimeSpan Watch { get; init; } = TimeSpan.FromMilliseconds(100);

    /// <summary>A playlist is being read.</summary>
    public bool Reading => _reading is not null;

    /// <summary>The page of the playlist <paramref name="text"/> names, or null. Without the shared core no playlist
    /// can be opened.</summary>
    public static string? PageOf(string text)
    {
        try { return YouTubePlaylistPage.Of(text); }
        catch (Exception e) when (e is OkpCoreException or ArgumentException) { return null; }
    }

    /// <summary>Read a playlist. A newer call, <see cref="Cancel"/> and <paramref name="superseded"/> end it, and then
    /// its answer is dropped, however late it comes.</summary>
    /// <param name="superseded">Whether something else was chosen since.</param>
    /// <param name="repeat">The repeat mode of the player, for the queue.</param>
    /// <returns>Null when it was ended.</returns>
    public async Task<YouTubePlaylistAnswer?> ReadAsync(
        string page, Func<bool> superseded, Func<RepeatMode>? repeat = null)
    {
        Cancel();
        var reading = _reading = new CancellationTokenSource();
        var read = Task.Run(() => _read(page, reading.Token));
        try
        {
            while (await Task.WhenAny(read, Task.Delay(Watch, reading.Token)) != read)
                if (reading.IsCancellationRequested || superseded())
                    return Dropped();
            YouTubePlaylistAnswer answer;
            try
            {
                var playlist = await read;
                if (reading.IsCancellationRequested || superseded())
                    return null;
                answer = Queue(playlist, repeat?.Invoke() ?? RepeatMode.Off);
            }
            catch (Exception e)
            {
                answer = new YouTubePlaylistAnswer(null, Problem: Explain(e),
                    LogLine: "youtube playlist failed: " + ((e as YouTubePlaylistException)?.Class ?? e.GetType().Name));
            }
            return reading.IsCancellationRequested || superseded() ? null : answer;
        }
        finally
        {
            if (ReferenceEquals(_reading, reading))
                _reading = null;
        }

        YouTubePlaylistAnswer? Dropped()
        {
            reading.Cancel();
            _ = read.ContinueWith(late => late.Exception, TaskContinuationOptions.OnlyOnFaulted); // nobody waits for it
            return null;
        }
    }

    /// <summary>The viewer does not want the playlist any more, or opened something else.</summary>
    public void Cancel()
    {
        var reading = _reading;
        _reading = null;
        reading?.Cancel();
    }

    /// <summary>The title of a video from a playlist that was opened, or null.</summary>
    public string? TitleOf(string? url) => url is null ? null : _titles.GetValueOrDefault(url);

    /// <summary>The player is opening the first video of a queue from <see cref="ReadAsync"/>.</summary>
    public void Started(Playlist queue) =>
        _start = queue.Current is { } first ? (queue, first, FirstAttempts - 1) : null;

    /// <summary>A video was found, so its queue has started.</summary>
    public void Found() => _start = null;

    /// <summary>A video cannot be opened. At the start of a playlist one that is gone leaves the queue, and the next
    /// one is opened instead. Later on the viewer is told, as on Linux.</summary>
    /// <param name="queue">The queue in front.</param>
    /// <returns>What to open now, or null.</returns>
    public string? NextStart(Playlist? queue, string failed, YouTubeErrorKind error)
    {
        var start = _start;
        _start = null;
        if (start is not { Attempts: > 0 } opening || !ReferenceEquals(opening.Queue, queue)
            || opening.Video != failed || queue!.Current != failed
            || error is not (YouTubeErrorKind.Unavailable or YouTubeErrorKind.PrivateVideo)
            || queue.CurrentIndex + 1 >= queue.Count)
            return null;
        int gone = queue.CurrentIndex;
        string next = queue.Items[gone + 1];
        queue.SetCurrent(next);
        queue.Remove(gone);
        _start = (queue, next, opening.Attempts - 1);
        return next;
    }

    private YouTubePlaylistAnswer Queue(YouTubePlaylist playlist, RepeatMode repeat)
    {
        foreach (var entry in playlist.Entries)
            if (entry.Title is { } title)
                _titles[entry.Url] = title;
        // The queue knows its entries by their address, so with a video in it twice it would go round in a circle.
        var videos = playlist.Entries.Select(entry => entry.Url).Distinct(StringComparer.Ordinal).ToList();
        var queue = new Playlist(videos, videos[0], sort: false)
        {
            Repeat = repeat,
            Origin = QueueOrigin.Of(playlist.Title),
        };
        return new YouTubePlaylistAnswer(queue,
            playlist.Truncated ? $"Only the first {playlist.Limit} playlist entries were read." : null);
    }

    /// <summary>What the viewer is told. What is the same for one video has the same words; the rest is the
    /// core's.</summary>
    private static (string Title, string Message) Explain(Exception error)
    {
        if (error is not YouTubePlaylistException e)
            return ("Could not read YouTube playlist", "The playlist could not be read. Try again.");
        YouTubeErrorKind? kind = e.Class switch
        {
            "tool-missing" => YouTubeErrorKind.ToolMissing,
            "bot-check" => YouTubeErrorKind.BotCheck,
            "extractor-error" when e.Reason is { } reason
                && YouTubeErrors.FromStderr(reason, hasRuntime: true).Kind == YouTubeErrorKind.Network
                => YouTubeErrorKind.Network,
            _ => null,
        };
        return kind is { } known ? (YouTubeErrors.Title(known), YouTubeErrors.Message(known)) : (e.Title, e.Message);
    }
}
