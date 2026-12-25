using OkPlayer.App.Services;
using OkPlayer.Core.Music;

namespace OkPlayer.Core;

/// <summary>A page that shows pictures of History entries.</summary>
public enum PosterPage { Home, History }

/// <summary>Makes the pictures of History entries for Home and History, in the background and one entry at a time.
/// <para>Only entries that a page asks for get one, the page that asked last first. While media is loaded, only that film
/// gets one from a decoder (<see cref="HomeLead.CanMakePicture"/>). A private session makes none.</para>
/// <para>A disk that does not answer holds up nothing but its own entries: they wait until it does.</para></summary>
public sealed class PosterQueue : IDisposable
{
    private static readonly TimeSpan Patience = TimeSpan.FromSeconds(5);
    private const string Online = "://"; // where every online video is

    private readonly HistoryService _history;
    private readonly string _folder;
    private readonly IPosterMaker _maker;
    private readonly IPosterRules _rules;
    private readonly YouTubePosters _online;
    private readonly Action<string, Exception>? _log;

    /// <summary>Test seam: whether a file is there and can be read without downloading it.</summary>
    internal Func<string, bool> IsHere { get; init; } = MusicScanner.IsOnThisComputer;

    /// <summary>Test seam: ends when a disk was silent for too long.</summary>
    internal Func<CancellationToken, Task> Silence { get; init; } = cancel => Task.Delay(Patience, cancel);

    /// <summary>Test seam: nothing is under way, and nothing that may be done is left.</summary>
    internal bool IsIdle
    {
        get { lock (_gate) return !_running && _jobs.Count == 0 && _watch is not { Busy: true }; }
    }

    private readonly object _gate = new();
    private readonly List<(PosterPage Page, IReadOnlyList<string> Paths)> _wanted = []; // the latest first
    private readonly HashSet<string> _tried = new(MediaPathComparer.Instance);   // since the page was last opened
    private readonly HashSet<string> _checked = new(MediaPathComparer.Instance); // the picture was looked at and is good
    private readonly List<Job> _jobs = []; // the one at work, and those left behind on a silent disk
    private bool _running, _playing, _closed, _staged;
    private string? _loaded;
    private Watch? _watch;

    private sealed class Job(string path, string place, bool loaded)
    {
        private TaskCompletionSource _beat = new(TaskCreationOptions.RunContinuationsAsynchronously);

        public readonly string Path = path;
        public readonly string Place = place;
        public readonly bool Loaded = loaded; // from the engine of the player
        public readonly CancellationTokenSource Stop = new();
        public readonly List<string> Made = []; // files to clear away
        public Task Work = Task.CompletedTask;

        public Task Beat => Volatile.Read(ref _beat).Task;

        /// <summary>The disk has answered.</summary>
        public void Alive() => Interlocked.Exchange(ref _beat, new(TaskCreationOptions.RunContinuationsAsynchronously)).TrySetResult();
    }

    /// <summary>One playback of an online video.</summary>
    private sealed class Watch(string path)
    {
        public readonly string Path = path;
        public readonly CancellationTokenSource Stop = new();
        public IPlaybackPosterSampler? Sampler; // once it is known that YouTube has no picture that will do
        public bool Busy, Done;
        public Task Work = Task.CompletedTask;
    }

    /// <summary>The picture of an entry changed: its path, and the picture or null when there is none to show. Raised on a
    /// background thread.</summary>
    public event Action<string, string?>? Changed;

    /// <param name="folder">Where the pictures are kept (<see cref="PosterFiles"/>).</param>
    public PosterQueue(HistoryService history, string folder, IPosterMaker maker, IPosterRules rules, YouTubePosters online,
        Action<string, Exception>? log = null)
    {
        (_history, _folder, _maker, _rules, _online, _log) = (history, folder, maker, rules, online, log);
        _history.Changed += OnHistoryChanged;
    }

    /// <summary>Have pictures made for these entries, in this order. They take the place of what the page asked for before;
    /// what is under way is finished.</summary>
    /// <param name="again">Also try those once more that got none before: the page was opened anew.</param>
    public void Want(PosterPage page, IReadOnlyList<string> paths, bool again = false)
    {
        lock (_gate)
        {
            _wanted.RemoveAll(wanted => wanted.Page == page);
            if (paths.Count > 0)
                _wanted.Insert(0, (page, paths));
            if (again)
                _tried.Clear();
        }
        Go();
    }

    /// <summary>What the player does. Whatever a decoder does for another item stops when something is opened.</summary>
    /// <param name="active">Something is loaded, or being opened.</param>
    /// <param name="loaded">What is loaded, or null.</param>
    public void Playing(bool active, string? loaded)
    {
        lock (_gate)
        {
            (_playing, _loaded) = (active, loaded);
            if (_watch is { } watch && (loaded is null || !HomeLead.IsSameMedia(watch.Path, loaded)))
                End(watch);
            foreach (Job job in _jobs)
                if (!IsAllowed(job.Path) || (!IsOnline(job.Path) && job.Loaded != IsLoaded(job.Path)))
                    job.Stop.CancelAsync();
        }
        Go();
    }

    /// <summary>A private session began or ended.</summary>
    public void PrivateChanged()
    {
        if (_history.Private)
            lock (_gate)
            {
                if (_watch is { } watch)
                    End(watch);
                foreach (Job job in _jobs)
                    job.Stop.CancelAsync();
            }
        Go();
    }

    /// <summary>The place in the online video that plays and shows its own picture. When YouTube has no picture of it that
    /// will do, a few frames of this playback are looked at, but not of one that is private, also when the session is over.</summary>
    public void Observe(string path, double position, double duration)
    {
        if (!IsOnline(path) || _history.IsPrivate(path) || _history.Get(path) is null)
            return; // a picture belongs to an entry
        lock (_gate)
        {
            if (_closed || _loaded is null || !HomeLead.IsSameMedia(path, _loaded))
                return;
            if (_watch is null)
            {
                _watch = new Watch(path);
                _tried.Remove(path); // once for every playback
            }
            else if (_watch is { Done: false, Busy: false, Sampler: { } sampler } watch && sampler.Begin(position, duration))
            {
                watch.Busy = true;
                watch.Work = Task.Run(() => CaptureAsync(watch, sampler));
            }
        }
        Go();
    }

    /// <summary>Stop. Waits a moment for the decoder, but not for a disk that is silent.</summary>
    public void Dispose()
    {
        _history.Changed -= OnHistoryChanged;
        Task[] open;
        lock (_gate)
        {
            _closed = true;
            foreach (Job job in _jobs)
                job.Stop.CancelAsync();
            open = [.. _jobs.Select(job => job.Work), _watch?.Work ?? Task.CompletedTask];
            if (_watch is { } watch)
                End(watch);
        }
        Task.WhenAny(Task.WhenAll(open), Task.Delay(TimeSpan.FromSeconds(3))).GetAwaiter().GetResult();
    }

    private void OnHistoryChanged()
    {
        lock (_gate)
            foreach (Job job in _jobs)
                if (_history.Get(job.Path) is null)
                    job.Stop.CancelAsync(); // let go of the file
        Go(); // the file may have been read only now
    }

    private static bool IsOnline(string path) => path.Contains(Online, StringComparison.Ordinal);

    private bool IsLoaded(string path) => _loaded is not null && HomeLead.IsSameMedia(path, _loaded);

    /// <summary>A picture that is only downloaded does not get in the way of what plays.</summary>
    private bool IsAllowed(string path) =>
        !_history.Private && (IsOnline(path) || !_playing || (_loaded is not null && HomeLead.CanMakePicture(path, _loaded)));

    /// <summary>The disk or server an entry is on, by its text alone.</summary>
    private static string PlaceOf(string path) =>
        IsOnline(path) ? Online
        : NetworkPath.Server(path) is { } server ? @"\\" + server.ToUpperInvariant()
        : NetworkPath.Plain(path) is [_, ':', ..] plain ? plain[..2].ToUpperInvariant()
        : string.Empty;

    /// <summary>The entry to go on with, or null. Call it with the gate held.</summary>
    private string? Next()
    {
        if (_closed || _history.Private)
            return null;
        IEnumerable<string> paths = _wanted.SelectMany(wanted => wanted.Paths);
        if (_watch is { Done: false, Sampler: null } watch)
            paths = paths.Prepend(watch.Path); // its frames wait for the answer
        foreach (string path in paths)
            if (!_tried.Contains(path) && IsAllowed(path) && !_jobs.Exists(job => job.Place == PlaceOf(path))
                && _history.Get(path) is not null)
                return path;
        return null;
    }

    private void Go()
    {
        lock (_gate)
        {
            if (_running || Next() is null)
                return;
            _running = true;
        }
        _ = Task.Run(RunAsync);
    }

    private async Task RunAsync()
    {
        while (true)
        {
            Job job;
            lock (_gate)
            {
                if (Next() is not { } path)
                {
                    _running = false;
                    return;
                }
                job = new Job(path, PlaceOf(path), IsLoaded(path));
                _tried.Add(path);
                _jobs.Add(job);
                job.Work = Task.Run(() => WorkAsync(job));
            }
            bool silent = false;
            while (!silent && !job.Work.IsCompleted)
            {
                using var heard = new CancellationTokenSource();
                Task beat = job.Beat, silence = Silence(heard.Token);
                silent = await Task.WhenAny(job.Work, beat, silence).ConfigureAwait(false) == silence;
                heard.Cancel();
            }
            // Left behind, it still ends in its own time, and its disk gets no other work until then.
        }
    }

    private async Task WorkAsync(Job job)
    {
        try
        {
            await (IsOnline(job.Path) ? OnlineAsync(job) : MediaFormats.IsAudio(job.Path) ? CoverAsync(job) : FilmAsync(job))
                .ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (job.Stop.IsCancellationRequested) { /* its turn comes again */ }
        catch (Exception ex) { _log?.Invoke("history: make a poster", ex); }
        foreach (string file in job.Made)
            Delete(file);
        lock (_gate)
        {
            if (job.Stop.IsCancellationRequested)
                _tried.Remove(job.Path);
            _jobs.Remove(job);
            Go();
        }
    }

    /// <summary>Wait for the disk, and note that it answered.</summary>
    private static async Task<T> Heard<T>(Job job, Task<T> work)
    {
        T answer = await work.ConfigureAwait(false);
        job.Alive();
        job.Stop.Token.ThrowIfCancellationRequested();
        return answer;
    }

    // ---- the three kinds ----

    private async Task FilmAsync(Job job)
    {
        string file = PictureOf(job.Path, ".png");
        if (_history.Get(job.Path) is not { } record || record.PosterPath == PosterFiles.None
            || await HasGoodAsync(job, record, file).ConfigureAwait(false))
            return;
        if (!job.Loaded && !await Heard(job, Task.Run(() => IsHere(job.Path))).ConfigureAwait(false))
            return;

        double? duration = record.Duration > 0 && double.IsFinite(record.Duration) ? record.Duration : null;
        string? best = null;
        double brightest = -1;
        if (duration is null)
        {
            string first = Stage(job, ".png");
            if (await Heard(job, _maker.FrameAsync(job.Path, null, first, job.Loaded, job.Stop.Token)).ConfigureAwait(false) is not { } shot)
                return;
            if (shot.Duration > 0 && double.IsFinite(shot.Duration))
                duration = shot.Duration;
            else if (_rules.Judge(shot.Luma) != PosterLight.Black)
            {
                Keep(job, first, file); // it may not seek, so this one is as good as any
                return;
            }
        }
        double? previous = null;
        bool all = true;
        foreach (double at in _rules.Offsets(duration))
        {
            if (at == previous)
                continue;
            previous = at;
            string frame = Stage(job, ".png");
            if (await Heard(job, _maker.FrameAsync(job.Path, at, frame, job.Loaded, job.Stop.Token)).ConfigureAwait(false) is not { } shot)
            {
                all = false;
                break;
            }
            if (shot.Luma > brightest)
                (best, brightest) = (frame, shot.Luma);
            if (_rules.Judge(brightest) == PosterLight.Lit)
                break;
        }
        if (best is not null && _rules.Judge(brightest) != PosterLight.Black)
            Keep(job, best, file);
        else if (all)
            HasNone(job, file); // the whole film was looked at: a placeholder is better than a black block
    }

    private async Task CoverAsync(Job job)
    {
        string file = PictureOf(job.Path, ".png");
        if (_history.Get(job.Path) is not { } record || await HasGoodAsync(job, record, file).ConfigureAwait(false))
            return;
        // An image may have been put beside the song since it was found to have none; the song itself is not read twice.
        bool inside = record.PosterPath != PosterFiles.None
            && await Heard(job, Task.Run(() => IsHere(job.Path))).ConfigureAwait(false);
        string cover = Stage(job, ".png");
        switch (await Heard(job, _maker.CoverAsync(job.Path, cover, inside, job.Stop.Token)).ConfigureAwait(false))
        {
            case PosterCover.Found:
                Keep(job, cover, file);
                break;
            case PosterCover.None when inside:
                HasNone(job, file);
                break;
        }
    }

    private async Task OnlineAsync(Job job)
    {
        string file = PictureOf(job.Path, ".jpg");
        if (_history.Get(job.Path) is not { } record)
            return;
        bool good = await HasGoodAsync(job, record, file).ConfigureAwait(false);
        if (!good)
        {
            string made = Stage(job, ".jpg");
            good = await Heard(job, _online.SaveAsync(job.Path, made, IsBrightAsync, job.Stop.Token)).ConfigureAwait(false)
                && Keep(job, made, file);
            if (!good && (File.Exists(file) || record.PosterPath is not (null or PosterFiles.None)))
                HasNone(job, file); // an older version kept a black one
        }
        lock (_gate)
            if (_watch is { Done: false, Sampler: null } watch && HomeLead.IsSameMedia(watch.Path, job.Path))
            {
                if (good)
                    watch.Done = true;
                else
                    watch.Sampler = _rules.Sampler();
            }
    }

    private async Task CaptureAsync(Watch watch, IPlaybackPosterSampler sampler)
    {
        string? made = null;
        try
        {
            made = Stage(".jpg");
            if (await _maker.CaptureAsync(made, watch.Stop.Token).ConfigureAwait(false)
                && await _maker.LumaAsync(made).ConfigureAwait(false) is { } luma)
            {
                lock (_gate)
                    if (watch.Done || !sampler.IsBetter(luma))
                        return;
                if (!Keep(watch.Path, made, PictureOf(watch.Path, ".jpg"), watched: true))
                    return;
                lock (_gate)
                    if (!watch.Done)
                        sampler.Keep(luma);
            }
        }
        catch (OperationCanceledException) when (watch.Stop.IsCancellationRequested) { /* it plays no longer */ }
        catch (Exception ex) { _log?.Invoke("history: take a poster while it plays", ex); }
        finally
        {
            if (made is not null)
                Delete(made);
            lock (_gate)
            {
                watch.Busy = false;
                if (watch.Done)
                    sampler.Dispose();
            }
        }
    }

    /// <summary>Call it with the gate held.</summary>
    private void End(Watch watch)
    {
        watch.Done = true;
        watch.Stop.CancelAsync();
        if (!watch.Busy)
            watch.Sampler?.Dispose();
        if (_watch == watch)
            _watch = null;
    }

    // ---- pictures ----

    private string PictureOf(string path, string extension) => Path.Combine(_folder, PosterFiles.NameFor(path) + extension);

    private async Task<bool> IsBrightAsync(string picture) =>
        await _maker.LumaAsync(picture).ConfigureAwait(false) is { } luma && _rules.Judge(luma) != PosterLight.Black;

    /// <summary>Whether the entry has a picture that will do. Older versions kept black ones, so each is looked at once. One
    /// that the entry does not name yet is named now.</summary>
    private async Task<bool> HasGoodAsync(Job job, FileRecord record, string file)
    {
        string? named = record.PosterPath is { } poster && Path.IsPathFullyQualified(poster) ? poster : null;
        string? there = named is not null && File.Exists(named) ? named : File.Exists(file) ? file : null;
        if (there is null)
            return false;
        bool seen;
        lock (_gate)
            seen = _checked.Contains(job.Path);
        if (!seen)
        {
            double? luma = await _maker.LumaAsync(there).ConfigureAwait(false);
            job.Stop.Token.ThrowIfCancellationRequested();
            // A cover may be as black as the band wants it.
            if (luma is null || (!MediaFormats.IsAudio(job.Path) && _rules.Judge(luma.Value) == PosterLight.Black))
                return false;
        }
        Checked(job.Path);
        if (there != record.PosterPath)
        {
            _history.SetPoster(job.Path, there);
            Changed?.Invoke(job.Path, there);
        }
        return true;
    }

    private void Checked(string path)
    {
        lock (_gate)
            _checked.Add(path);
    }

    private bool Keep(Job job, string made, string file)
    {
        job.Stop.Token.ThrowIfCancellationRequested();
        return Keep(job.Path, made, file);
    }

    private bool Keep(string path, string made, string file, bool watched = false)
    {
        if (!_history.AddPoster(path, made, file, watched))
            return false;
        Checked(path);
        Changed?.Invoke(path, file);
        return true;
    }

    private void HasNone(Job job, string file)
    {
        job.Stop.Token.ThrowIfCancellationRequested();
        _history.SetPoster(job.Path, PosterFiles.None);
        Delete(file);
        Changed?.Invoke(job.Path, null);
    }

    private string Stage(Job job, string extension)
    {
        string file = Stage(extension);
        job.Made.Add(file);
        return file;
    }

    /// <summary>A place for a picture until it is kept: on the same drive, and not among those that are.</summary>
    private string Stage(string extension)
    {
        string folder = Path.Combine(_folder, "new");
        lock (_gate)
        {
            if (!_staged && Directory.Exists(folder))
                foreach (string left in Directory.EnumerateFiles(folder))
                    Delete(left); // the player was ended in the middle of one
            _staged = true;
            Directory.CreateDirectory(folder);
        }
        return Path.Combine(folder, $"{Guid.NewGuid():N}{extension}");
    }

    private static void Delete(string file)
    {
        try { File.Delete(file); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { /* the next start clears it away */ }
    }
}
