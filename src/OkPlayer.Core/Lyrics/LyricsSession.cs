using System;
using System.Net.Http;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core.Lyrics;

/// <summary>The lyrics of the song that plays, by the rules of <c>okp-session</c> (<c>lyrics.rs</c>). Opening the panel,
/// the next song and late tags only look on this PC. LRCLIB is asked when the viewer presses the button, for that song
/// and that one time: nothing remembers the consent. A private session never asks. An answer for another song, or one
/// that comes after a private session began, is neither shown nor kept. Use it from one thread.</summary>
public sealed class LyricsSession : IDisposable
{
    private readonly LyricsFiles _files;
    private readonly LrcLibClient _lrcLib;
    private CancellationTokenSource _work = new();
    private LyricsTrack? _track;
    private LyricsResult? _result; // null while looking
    private (string Path, LyricsResult Sheet)? _karaoke;
    private bool _searching;
    private bool _private;
    private bool _disposed;

    /// <param name="cacheFolder">Where answers of LRCLIB are kept.</param>
    /// <param name="version">Of the app, for LRCLIB.</param>
    /// <param name="handler">Test seam: replaces the network.</param>
    public LyricsSession(string cacheFolder, string version, HttpMessageHandler? handler = null)
    {
        _files = new LyricsFiles(cacheFolder);
        _lrcLib = new LrcLibClient(version, handler);
        View = Project();
    }

    public LyricsView View { get; private set; }

    public event Action? Changed;

    /// <summary>The panel is open and this song plays, or its tags have changed. Never goes online.</summary>
    public Task ObserveAsync(LyricsTrack track, bool isPrivate)
    {
        if (_disposed)
            return Task.CompletedTask;
        SetPrivate(isPrivate);
        LyricsTrack? before = _track;
        _track = track;
        if (before is not null && before.IsSameSong(track))
        {
            // The answer kept from before is under the tags, which may come after the song.
            bool lookAgain = before.CacheKey != track.CacheKey && !_searching
                && _result is null or { State: LyricsState.Missing };
            if (!lookAgain)
            {
                Show();
                return Task.CompletedTask;
            }
        }
        return LookHereAsync(track);
    }

    /// <summary>Another song is being opened, or none: what is shown belongs to the previous one.</summary>
    public void Reset()
    {
        Supersede();
        _track = null;
        _result = null;
        Show();
    }

    /// <summary>The lyrics that came with the karaoke of a song, or null when there are none. They are shown for that
    /// song only, and never in place of the viewer's own .lrc file.</summary>
    public void SetKaraoke(string? path, string? text)
    {
        if (_disposed || _karaoke is { } same && same.Path == path && same.Sheet.Text == text)
            return; // the voice got louder, or something else that is not in the lyrics changed
        _karaoke = path is not null && LyricsResult.FromText(text, LyricsOrigin.Karaoke) is { } sheet ? (path, sheet) : null;
        Show();
    }

    public void SetPrivate(bool isPrivate)
    {
        if (_private == isPrivate)
            return;
        _private = isPrivate;
        if (isPrivate && _searching)
        {
            Supersede();
            _result = LyricsResult.Missing;
        }
        Show();
    }

    /// <summary>The viewer pressed "Look up online" or "Try again". The only way to the network.</summary>
    public async Task LookUpAsync()
    {
        if (_disposed || _track is not { } track || View.Action is not (LyricsAction.LookUp or LyricsAction.TryAgain))
            return;
        CancellationToken cancel = Supersede();
        _searching = true;
        Show();
        LyricsResult result;
        try
        {
            result = await Task.Run(() => _files.Find(track), cancel);
            if (result.State == LyricsState.Missing)
                result = await _lrcLib.FindAsync(track, cancel);
        }
        catch (Exception ex) when (ex is OperationCanceledException or ObjectDisposedException)
        {
            return;
        }
        if (cancel.IsCancellationRequested)
            return;
        _searching = false;
        _result = result;
        Show();
        if (result.Origin == LyricsOrigin.LrcLib)
            await Task.Run(() => _files.Keep(track, result), CancellationToken.None);
    }

    public void CancelLookUp()
    {
        if (!_searching)
            return;
        Supersede();
        _result = LyricsResult.Cancelled;
        Show();
    }

    private async Task LookHereAsync(LyricsTrack track)
    {
        CancellationToken cancel = Supersede();
        _result = null;
        Show();
        LyricsResult result;
        try
        {
            result = await Task.Run(() => _files.Find(track), cancel);
        }
        catch (OperationCanceledException)
        {
            return;
        }
        if (cancel.IsCancellationRequested)
            return;
        _result = result;
        Show();
    }

    /// <summary>Whatever still runs has lost its right to be shown.</summary>
    private CancellationToken Supersede()
    {
        _searching = false;
        _work.Cancel();
        _work.Dispose();
        _work = new CancellationTokenSource();
        return _work.Token;
    }

    private void Show()
    {
        LyricsView view = Project();
        if (view == View)
            return;
        View = view;
        Changed?.Invoke();
    }

    private LyricsView Project()
    {
        bool ownFile = _result is { Origin: LyricsOrigin.File, State: LyricsState.Synced or LyricsState.Plain };
        if (!ownFile && _karaoke is { } karaoke && karaoke.Path == _track?.Path)
            return new LyricsView(karaoke.Sheet.State, LyricsOrigin.Karaoke, karaoke.Sheet.Sheet, null, null, LyricsAction.None);
        if (_searching)
            return Busy(LyricsState.Searching, "Searching LRCLIB for lyrics…", "Matching track metadata against LRCLIB.",
                LyricsAction.Cancel);
        if (_result is not { } result)
            return Busy(LyricsState.Loading, "Loading local lyrics…", null, LyricsAction.None);

        bool canLookUp = !_private && _track?.CanLookUp == true;
        LyricsAction button = !canLookUp ? LyricsAction.None : result.State switch
        {
            LyricsState.Missing => LyricsAction.LookUp,
            LyricsState.NotFound or LyricsState.Failed => LyricsAction.TryAgain,
            _ => LyricsAction.None,
        };
        (string? message, string? detail) = (result.Message, result.Detail);
        if (result.State == LyricsState.Missing)
        {
            if (_private)
                (message, detail) = ("Online lyrics lookup is disabled in a private session",
                    "Turn off Private Session to search LRCLIB, or use a local .lrc sidecar.");
            else if (!canLookUp)
                detail = "Place a matching .lrc file next to the audio file.";
            else
                detail ??= "Look up online with LRCLIB or place a matching .lrc file next to the audio file.";
        }
        return new LyricsView(result.State, result.Origin, result.Sheet, message, detail, button);
    }

    private static LyricsView Busy(LyricsState state, string message, string? detail, LyricsAction button)
        => new(state, LyricsOrigin.None, LrcDocument.Empty, message, detail, button);

    public void Dispose()
    {
        if (_disposed)
            return;
        Supersede();
        _disposed = true;
        _lrcLib.Dispose();
    }
}
