using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

public enum KaraokeState { Unavailable, Idle, Checking, Uploading, Processing, Downloading, Ready, Failed, Cancelled }

/// <summary>Which audio plays once karaoke is ready.</summary>
public enum KaraokeMode { Original, Instrumental }

/// <summary>What the last test of the service has come to.</summary>
public enum KaraokeConnection { NotSetUp, Untested, Testing, Connected, Unreachable, Unauthorized, Unexpected }

/// <summary>Karaoke of the song that plays. Every text and every permission is the core's.</summary>
/// <param name="Progress">0 to 1, or null while it is not known.</param>
/// <param name="Configured">There is an address of a service.</param>
/// <param name="VocalLevel">How loud the voice is over the instrumental, in percent.</param>
/// <param name="CanBlend">The level can be heard now.</param>
/// <param name="BlendNote">Why there is no voice to add.</param>
/// <param name="AudioGraph">Not null while the audio goes through a filter graph of karaoke, where mpv cannot simply
/// switch to another track.</param>
public sealed record KaraokeView(
    KaraokeState State, KaraokeMode Mode, string? Message, string? Detail, double? Progress, bool CanStart, bool CanCancel,
    bool Configured, int VocalLevel, bool CanBlend, string? BlendNote, string? AudioGraph)
{
    internal static readonly KaraokeView None = new(
        KaraokeState.Unavailable, KaraokeMode.Original, null, null, null, false, false, false, 0, false, null, null);

    /// <summary>The voice is out of the song that plays.</summary>
    public bool IsOn => State == KaraokeState.Ready && Mode == KaraokeMode.Instrumental;

    /// <summary>There is more to show than the button that starts it.</summary>
    public bool HasStory => State is not (KaraokeState.Unavailable or KaraokeState.Idle);
}

/// <summary>The separation service as Settings shows it. The token itself never comes back from the core.</summary>
public sealed record KaraokeService(
    string? ServiceUrl, bool HasToken, string? TokenHint, KaraokeConnection Connection, string Message, string? Detail,
    bool CanTest)
{
    internal static readonly KaraokeService None = new(null, false, null, KaraokeConnection.NotSetUp, string.Empty, null, false);
}

/// <summary>
/// Karaoke (#1596): a song without its voice, or with a quiet one. The core (<c>okp_session::karaoke</c>) sends the file
/// to the viewer's own service, keeps the result and decides what the engine has to play; this class carries that to an
/// engine and to the window. The song is never opened again: the engine gets further audio tracks of the same file. Use
/// it from one thread with a synchronization context: everything that waits runs on others.
/// </summary>
public sealed class KaraokeSession : IDisposable
{
    /// <summary>The titles of the tracks the core adds to a song. They are not tracks of the file.</summary>
    private static readonly string[] StemTitles = ["Karaoke instrumental", "Karaoke vocals"];

    private const string Unusable = "Karaoke is not available in this installation.";
    private const long MaxLyrics = 1024 * 1024;

    private static readonly TimeSpan PollInterval = TimeSpan.FromMilliseconds(150);
    private static readonly TimeSpan CloseLimit = TimeSpan.FromSeconds(5);

    private readonly Action<string> _log;
    private readonly Task<KaraokeCore?> _core;
    private readonly SemaphoreSlim _turn = new(1); // requests go to the core in the order they were made
    private readonly object _engineLock = new();   // from what the core decides until the engine has been told
    private Func<string?>? _readTracks;
    private Action<IReadOnlyList<string>>? _command;
    private (string File, string? Text)? _lyrics;
    private volatile int _song;       // counts the songs, so that nothing meant for one reaches the next
    private volatile bool _closed;
    private bool _pending, _polling, _settingLevel;
    private volatile bool _touchedAudio;
    private int _level;

    /// <param name="directory">The absolute directory of the settings.</param>
    /// <param name="cacheDirectory">The absolute directory finished songs are kept under.</param>
    /// <param name="ffmpeg">Finds the player's ffmpeg. Runs on another thread.</param>
    /// <param name="log">Told why the core cannot be used. May be called on any thread.</param>
    public KaraokeSession(string directory, string cacheDirectory, Func<string?> ffmpeg, Action<string> log)
    {
        _log = log;
        _core = Task.Run(() => Open(directory, cacheDirectory, ffmpeg));
    }

    public KaraokeView View { get; private set; } = KaraokeView.None;

    public KaraokeService Service { get; private set; } = KaraokeService.None;

    /// <summary>The song that was observed last, and the text of the lyrics that came with its karaoke.</summary>
    public (string Path, string Text)? Lyrics { get; private set; }

    private string? _path;

    /// <summary><see cref="View"/>, <see cref="Service"/> or <see cref="Lyrics"/> changed.</summary>
    public event Action? Changed;

    /// <summary>Other songs than before have finished karaoke.</summary>
    public event Action? FinishedChanged;

    /// <summary>Whether a track of the engine is one of karaoke's, not one of the song.</summary>
    public static bool IsStem(bool external, string? title) => external && StemTitles.Contains(title);

    /// <summary>The engine that plays.</summary>
    /// <param name="readTracks">Reads mpv's <c>track-list</c> as JSON. Runs on another thread.</param>
    /// <param name="command">Hands mpv a command without waiting for it. Runs on another thread.</param>
    public void Attach(Func<string?> readTracks, Action<IReadOnlyList<string>> command)
    {
        lock (_engineLock)
            (_readTracks, _command) = (readTracks, command);
    }

    /// <summary>Another file is about to be opened, or this one closed. Call it before the engine is told: from then on
    /// the engine gets no command that was meant for the old song. A job for it ends, on the service too.</summary>
    public void Leave()
    {
        _path = null;
        KaraokeReply? reply = null;
        lock (_engineLock)
        {
            _song++;
            if (_core is { IsCompletedSuccessfully: true, Result: { } core } && !_closed)
                reply = Try(() => core.Ask(new LeaveSong()));
        }
        if (reply is not null)
            Show(reply, null);
    }

    /// <summary>Whether karaoke has chosen audio tracks since this was last asked. mpv takes such a choice over to the
    /// next file, where it means another track.</summary>
    public bool TakeTouchedAudio()
    {
        bool touched = _touchedAudio;
        _touchedAudio = false;
        return touched;
    }

    /// <summary>What is loaded. Repeat it as often as its title or anything else changes.</summary>
    /// <param name="path">Null when it is not a song.</param>
    public Task ObserveAsync(string? path, string? title, bool isPrivate)
    {
        _path = path;
        return AskAsync(new ObserveSong(path, title, isPrivate), ofThisSong: true);
    }

    public Task SetPrivateAsync(bool isPrivate) => AskAsync(new KaraokePrivate(isPrivate));

    /// <summary>The viewer wants the song without the voice. The only way for a file to the service.</summary>
    public Task StartAsync() => AskAsync(new StartKaraoke(), ofThisSong: true);

    public Task CancelAsync() => AskAsync(new CancelKaraoke(), ofThisSong: true);

    public Task SetModeAsync(KaraokeMode mode) => AskAsync(new SetKaraokeMode(mode), ofThisSong: true);

    /// <summary>For a slider: while one level is being set, only the last of the others counts.</summary>
    public async Task SetVocalLevelAsync(int level)
    {
        _level = level;
        if (_settingLevel)
            return;
        _settingLevel = true;
        try
        {
            int set;
            do
            {
                set = _level;
                await AskAsync(new SetVocalLevel(set));
            } while (set != _level && !_closed);
        }
        finally { _settingLevel = false; }
    }

    /// <summary>A warning or an error of the engine: it may say that it cannot mix the voice in.</summary>
    public Task EngineLogAsync(string prefix, string text) => View.State == KaraokeState.Ready
        ? AskAsync(new KaraokeEngineLog($"{prefix}: {text}"), ofThisSong: true)
        : Task.CompletedTask;

    /// <summary>Use this service from now on and remember it.</summary>
    /// <param name="url">Blank turns karaoke off.</param>
    /// <param name="token">Blank keeps the saved one.</param>
    /// <returns>Why it was refused, for the viewer. Null when it is saved.</returns>
    public async Task<string?> SaveServiceAsync(string url, string? token, bool removeToken = false) =>
        await AskAsync(new SaveKaraokeService(url, token, removeToken)) is { } reply
            ? reply.Refused ? reply.Notice : null
            : Unusable;

    /// <summary>Ask the saved service who it is. Sends no file. The outcome is in <see cref="Service"/>.</summary>
    public Task TestServiceAsync() => AskAsync(new TestKaraokeService());

    /// <summary>Which of these files have finished karaoke.</summary>
    public async Task<IReadOnlySet<string>> FinishedAsync(IReadOnlyList<string> paths)
    {
        var reply = await AskAsideAsync(new CachedSongs(paths));
        return paths.Where((_, i) => i < reply?.Cached.Count && reply.Cached[i]).ToHashSet(StringComparer.Ordinal);
    }

    /// <summary>Remove finished songs, except the one that plays.</summary>
    /// <returns>What became of it, for the viewer.</returns>
    public async Task<string> ClearCacheAsync()
    {
        var reply = await AskAsideAsync(new ClearKaraokeCache());
        FinishedChanged?.Invoke();
        return reply?.Notice ?? Unusable;
    }

    /// <summary>The player closes: end the job and wait, for a few seconds at most, until the service knows and the
    /// unfinished files are gone.</summary>
    public void Dispose()
    {
        if (_closed)
            return;
        _closed = true;
        Finish(dispose: true);
    }

    /// <summary>The process is about to be replaced, for an update: end the job as <see cref="Dispose"/> does. Karaoke
    /// goes on if the player stays after all.</summary>
    public void Stop()
    {
        if (_closed)
            return;
        Finish(dispose: false);
        _ = AskAsync(new PollKaraoke());
    }

    private void Finish(bool dispose)
    {
        // On a thread of its own. The shared ones can all be taken, by a server that does not answer for one, and then the
        // player would end before its turn came, and the job would go on at the service (#1671).
        Task finished = Task.Factory.StartNew(() =>
        {
            if (_core.GetAwaiter().GetResult() is not { } core)
                return;
            Try(() => core.Ask(new CloseKaraoke((ulong)CloseLimit.TotalMilliseconds)));
            if (dispose)
                core.Dispose();
        }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
        finished.Wait(CloseLimit + TimeSpan.FromSeconds(1));
    }

    /// <summary>One step of the core, and at once what the engine has to do about it.</summary>
    /// <param name="ofThisSong">Forget it if another song has come by the time it is its turn.</param>
    /// <returns>Null when it was not carried out.</returns>
    private async Task<KaraokeReply?> AskAsync(KaraokeRequest request, bool ofThisSong = false)
    {
        int song = _song;
        await _turn.WaitAsync();
        try
        {
            var (reply, lyrics) = await Task.Run<(KaraokeReply?, string?)>(async () =>
            {
                if (await _core.ConfigureAwait(false) is not { } core || _closed)
                    return (null, null);
                // Not under the lock: the engine may take its time to answer.
                string? tracks = song == _song ? _readTracks?.Invoke() : null;
                KaraokeReply? answer;
                lock (_engineLock)
                {
                    if (song != _song && ofThisSong || _closed)
                        return (null, null);
                    answer = Try(() => core.Ask(request, song == _song ? tracks : null));
                    foreach (var command in answer?.Commands ?? [])
                    {
                        _touchedAudio = true;
                        _command?.Invoke(command);
                    }
                }
                return (answer, answer?.LyricsFile is { } file ? ReadLyrics(file) : null);
            });
            if (reply is not null && !_closed)
            {
                if (song == _song)
                    Show(reply, lyrics);
                else
                    ShowService(reply.Service);
            }
            return reply;
        }
        finally { _turn.Release(); }
    }

    /// <summary>A request that waits for the disk and has nothing to do with the song.</summary>
    private Task<KaraokeReply?> AskAsideAsync(KaraokeRequest request) => Task.Run(async () =>
        await _core.ConfigureAwait(false) is { } core && !_closed ? Try(() => core.Ask(request)) : null);

    private KaraokeReply? Try(Func<KaraokeReply> ask)
    {
        try
        {
            return ask();
        }
        catch (Exception e) when (e is OkpCoreException or ArgumentException or ObjectDisposedException)
        {
            if (!_closed)
                _log($"karaoke: {e.GetType().Name}"); // the message may name the file
            return null;
        }
    }

    private void Show(KaraokeReply reply, string? lyrics)
    {
        bool finished = reply.View.State == KaraokeState.Ready && View.State != KaraokeState.Ready;
        (string, string)? sheet = _path is { } path && lyrics is not null ? (path, lyrics) : null;
        bool changed = View != reply.View || Service != reply.Service || Lyrics != sheet;
        (View, Service, Lyrics) = (reply.View, reply.Service, sheet);
        _pending = reply.Pending;
        if (_pending && !_polling)
            PollAsync();
        if (changed)
            Changed?.Invoke();
        if (finished)
            FinishedChanged?.Invoke();
    }

    private void ShowService(KaraokeService service)
    {
        if (Service == service)
            return;
        Service = service;
        Changed?.Invoke();
    }

    private async void PollAsync()
    {
        _polling = true;
        while (_pending && !_closed)
        {
            await Task.Delay(PollInterval);
            if (_pending && !_closed && await AskAsync(new PollKaraoke()) is null && _core.Result is null)
                break;
        }
        _polling = false;
    }

    /// <summary>Read once for each file. In its turn, so never twice at a time.</summary>
    private string? ReadLyrics(string file)
    {
        if (_lyrics is { } read && read.File == file)
            return read.Text;
        string? text = null;
        try
        {
            if (new FileInfo(file).Length <= MaxLyrics)
                text = File.ReadAllText(file, Encoding.UTF8);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            _log($"karaoke: the lyrics cannot be read ({e.GetType().Name})");
        }
        _lyrics = (file, text);
        return text;
    }

    private KaraokeCore? Open(string directory, string cacheDirectory, Func<string?> ffmpeg)
    {
        try
        {
            return new KaraokeCore(directory, cacheDirectory, ffmpeg());
        }
        catch (Exception e) when (e is OkpCoreException or DllNotFoundException or EntryPointNotFoundException
            or ArgumentException)
        {
            _log($"karaoke: not available ({e.GetType().Name})");
            return null;
        }
    }
}
