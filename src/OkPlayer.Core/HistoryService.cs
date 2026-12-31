using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading.Tasks;
using OkPlayer.Core;

namespace OkPlayer.App.Services;

/// <summary>A user-authored chapter mark (time + title), stored in the sidecar and merged with the
/// file's own chapters for display, seeking and seek-bar markers.</summary>
public sealed class ChapterMark
{
    public double Time { get; set; }
    public string Title { get; set; } = string.Empty;
}

/// <summary>Persisted per-file playback state: resume position, bookmarks, last-opened time.</summary>
public sealed class FileRecord
{
    public double Position { get; set; }
    public double Duration { get; set; }
    /// <summary>True once the file was watched to the end. Distinct from <see cref="Position"/> == 0,
    /// which a finished file also stores (so it re-opens from the start): without this flag a consumer
    /// — the playlist's watched-marker, or a companion library reading history.json — can't tell a
    /// completed file from one that was never started. <c>percent watched ≈ Finished ? 1 : Position/Duration</c>.</summary>
    public bool Finished { get; set; }
    public string LastOpenedUtc { get; set; } = string.Empty;
    public string? Title { get; set; }
    public string? PosterPath { get; set; } // cached poster frame for continue-watching
    /// <summary>Remembered per-file track choice (mirrors the §13.1 launch preselect convention): <c>null</c>
    /// = not recorded, so restore leaves mpv's default; <c>-1</c> = explicitly OFF/none; <c>&gt;= 1</c> = the
    /// mpv track id to reselect. Nullable + <see cref="JsonIgnoreCondition.WhenWritingNull"/> keeps old records
    /// clean and back-compatible (they load with null and don't force a track).</summary>
    public int? SubtitleId { get; set; }
    public int? AudioId { get; set; }
    public List<double> Bookmarks { get; set; } = new();
    public List<ChapterMark> UserChapters { get; set; } = new(); // user-added chapters (the file's own are read-only)
}

/// <summary>How an edit of the history that depends on the disk ended.</summary>
public enum HistoryEditResult
{
    Done,
    /// <summary>There was nothing to change.</summary>
    Unchanged,
    /// <summary>The chosen file does not exist.</summary>
    NotThere,
    /// <summary>The chosen file is not a video or audio file.</summary>
    NotMedia,
    /// <summary>The disk did not answer in time; nothing changed.</summary>
    NoAnswer,
    /// <summary>history.json could not be written; nothing changed.</summary>
    NotSaved,
}

/// <summary>
/// Per-file watch history persisted as human-readable JSON under %APPDATA%/OkPlayer (no database,
/// per the storage decision). Keyed by full path; drives resume-on-open, bookmarks and the
/// continue-watching recents. Local files and YouTube videos only — other streams and URLs are not tracked.
/// A YouTube video is known by its id: every address of it means the same entry, under its plain watch page.
/// </summary>
public sealed class HistoryService
{
    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        WriteIndented = true,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
    };

    private readonly ViewerFile? _file; // null when AppData is unavailable — persistence is disabled, not fatal
    private readonly string? _posters;  // the folder of the pictures the player makes, or null when there is none
    private readonly object _disk = new(); // held around every use of _file, and always taken before _lock
    private readonly object _lock = new();
    private Dictionary<string, FileRecord> _records = new(MediaPathComparer.Instance);
    private readonly MissingFiles _files; // which remembered files are gone, found out in the background

    // Other paths of files, through links, under which something may be saved. Not persisted.
    private readonly Dictionary<string, string> _alsoKnownAs = new(StringComparer.OrdinalIgnoreCase);

    private string? _playing; // the key of what is open in the player, or null
    private bool _foundPlaying; // it got a further place from RelocateAsync, and the player has not taken it yet
    // Entries with a place the player did not go to, while the viewer has not come that far.
    private readonly HashSet<string> _kept = new(MediaPathComparer.Instance);
    // Removed by the viewer while it played: nothing is written down for these until the viewer opens them again.
    private readonly HashSet<string> _removedWhilePlaying = new(MediaPathComparer.Instance);
    // Opened in a private session, or open when one began: the same, also when the session is over, until the viewer
    // opens it or an ordinary queue comes to it.
    private readonly HashSet<string> _openedInPrivate = new(MediaPathComparer.Instance);
    private bool _reached; // an ordinary queue came to what is open by itself, and it has not loaded yet
    private int _keepDays;    // the retention asked for last; a file that is read late still has to be pruned
    private bool _busyNotice, _damagedNotice; // the viewer has yet to be told

    /// <summary>
    /// Private (incognito) session: when true, no new playback data is recorded — <see cref="Record"/>,
    /// <see cref="SetPoster"/>, <see cref="AddBookmark"/> and the user-chapter writes all become no-ops,
    /// so watching leaves no trace (no resume position, no recents entry). Existing history stays
    /// readable (resume from before still works), and deletions (<see cref="Clear"/>, removes) still
    /// apply. Session-scoped: defaults off every launch, opt-in per session. What was open in it stays out when it is
    /// over, also what was open before it began, until the viewer opens it again or an ordinary queue comes to it
    /// (<see cref="IsFromPrivate"/>). The rule is the shared session's (<c>okp_session::history</c>).
    /// </summary>
    public bool Private
    {
        get => _private;
        set
        {
            lock (_lock) // after this, a picture under way does not come through
            {
                if (value && !_private && _playing is not null)
                {
                    _openedInPrivate.Add(_playing);
                    _reached = false;
                }
                _private = value;
            }
        }
    }

    private string? _returnToPublicHistory;
    private bool _waitForPublicPlayback;
    private double? _privateExitPosition;
    private int? _privateSubtitle;
    private int? _privateAudio;

    /// <summary>Remember the public local video before the private switch marks its current open.</summary>
    public bool PreparePrivateLocal(string path)
    {
        lock (_lock)
        {
            string key = Key(path);
            if (_private || path.Contains("://", StringComparison.Ordinal)
                || !MediaPathComparer.Instance.Equals(_playing, key) || !Records(path))
                return false;
            _returnToPublicHistory = key;
            return true;
        }
    }

    /// <summary>Restore writability for the same open, leaving its public place and tracks in History.</summary>
    public void ResumePublicLocal(int? subtitle, int? audio, double? position = null)
    {
        lock (_lock)
        {
            if (!_private && _returnToPublicHistory is { } key
                && MediaPathComparer.Instance.Equals(_playing, key)
                && !_removedWhilePlaying.Contains(key))
            {
                _openedInPrivate.Remove(key);
                _waitForPublicPlayback = true;
                _privateExitPosition = position;
                (_privateSubtitle, _privateAudio) = (subtitle, audio);
            }
            _returnToPublicHistory = null;
        }
    }

    /// <summary>The local playhead moved while playback was public.</summary>
    public void PublicPlaybackAdvanced(string path, double position)
    {
        lock (_lock)
            if (_waitForPublicPlayback && !_private && double.IsFinite(position) && position != _privateExitPosition
                && MediaPathComparer.Instance.Equals(_playing, Key(path)))
                _waitForPublicPlayback = false;
    }

    private volatile bool _private;

    /// <summary>Raised after records are removed or moved out-of-band (<see cref="Clear"/>,
    /// <see cref="PruneOlderThan"/>, <see cref="RelocateAsync"/>, …) so other windows — the player's continue-watching recents — can
    /// refresh instead of showing stale entries.</summary>
    public event Action? Changed;

    /// <summary>The viewer deleted all history (<see cref="Clear"/>), also when this list was empty. For history
    /// that is kept elsewhere.</summary>
    public event Action? Cleared;

    /// <summary>The viewer removed the entries of these files, given by every path they are known under. For what
    /// else remembers them.</summary>
    public event Action<IReadOnlyCollection<string>>? Removed;

    /// <summary>Raised on a background thread when a look at the disk changed an
    /// <see cref="Availability"/> answer.</summary>
    public event Action? AvailabilityChanged
    {
        add => _files.Changed += value;
        remove => _files.Changed -= value;
    }

    public HistoryService()
    {
        _files = new MissingFiles(FileCheck.Check);
        try
        {
            string dir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "OkPlayer");
            Directory.CreateDirectory(dir);
            _file = new ViewerFile(Path.Combine(dir, "history.json"));
            _posters = Path.Combine(dir, "posters");
        }
        catch { _file = null; } // can't reach AppData: run without persistence rather than failing to start
        if (!CatchUp(ViewerFile.Retries))
            _ = CatchUpLaterAsync(TimeSpan.FromSeconds(1));
    }

    /// <summary>Test seam: persist to a caller-supplied path (or null for in-memory only) instead of %APPDATA%,
    /// and optionally replace the look at the disk. A file in use is not tried again in the background.</summary>
    internal HistoryService(string? path, MissingFiles? files = null, string? posters = null)
    {
        _files = files ?? new MissingFiles(FileCheck.Check);
        _file = path is null ? null : new ViewerFile(path);
        _posters = posters;
        CatchUp(ViewerFile.Retries);
    }

    /// <summary>The file is there but could not be read yet, so what is asked for may be missing.</summary>
    public bool Unread => _file is { Unread: true };

    /// <summary>What the viewer has to be told about the file, once each, or null.</summary>
    public string? TakeNotice()
    {
        lock (_disk)
        {
            string? notice = _damagedNotice ? "Your history file is damaged. A copy is kept, and a new history starts"
                : _busyNotice && _file is { Unread: true } ? "Your history can't be read right now. It is kept, and comes back by itself"
                : null;
            _busyNotice = _damagedNotice = false;
            return notice;
        }
    }

    /// <summary>Have what is in the file, unless it is here already. Whatever was recorded without it is put
    /// together with it.</summary>
    /// <returns>False while the file cannot be read. It must not be replaced then.</returns>
    private bool CatchUp(int retries) => CatchUp(retries, out _);

    /// <param name="unsaved">The file was read now, and there is more here than in it.</param>
    private bool CatchUp(int retries, out bool unsaved)
    {
        unsaved = false;
        bool late, more = false;
        lock (_disk)
        {
            if (_file is null || (_caughtUp && !_file.Unread))
                return true;
            late = _caughtUp;
            _caughtUp = true;
            // The entries are put together while the file is being read: whatever goes wrong there counts as a damaged
            // file, which is copied before anything is written.
            if (!_file.Read(text =>
                {
                    var stored = FromStored(
                        JsonSerializer.Deserialize<Dictionary<string, FileRecord>>(text, JsonOpts) ?? throw new JsonException());
                    lock (_lock)
                    {
                        var both = new Dictionary<string, FileRecord>(_records, MediaPathComparer.Instance);
                        foreach (var (path, record) in stored)
                            both[path] = both.TryGetValue(path, out var recorded) ? Joining(recorded, record) : record;
                        more = _records.Count > 0;
                        if (late)
                            foreach (string path in Stale(both, _keepDays))
                                more |= both.Remove(path);
                        _records = both;
                    }
                }, retries))
            {
                _busyNotice |= !late;
                return false;
            }
            _damagedNotice |= _file.Damaged;
            unsaved = more || (_file.Damaged && _records.Count > 0);
        }
        if (late)
            Changed?.Invoke();
        return true;
    }

    private bool _caughtUp; // the file was looked at; whether it could be read is what ViewerFile.Unread says

    /// <summary>Try a file in use again and again, less often as time goes by, until it can be read.</summary>
    internal async Task CatchUpLaterAsync(TimeSpan pause)
    {
        bool unsaved;
        do
        {
            await Task.Delay(pause).ConfigureAwait(false);
            if (pause < TimeSpan.FromSeconds(30))
                pause *= 2;
        }
        while (!CatchUp(0, out unsaved));
        if (unsaved)
            Save();
    }

    /// <summary>Test seam: how two records of one file are put together after a late reading.</summary>
    internal Func<FileRecord, FileRecord, FileRecord> Joining { get; set; } = AfterReading;

    /// <summary>One record out of what was written down while the file could not be read, and what was in it. A film
    /// that had been finished and was started again meanwhile is no longer finished; otherwise the furthest place
    /// counts.</summary>
    private static FileRecord AfterReading(FileRecord recorded, FileRecord stored)
    {
        FileRecord both = MergeAll(recorded, stored);
        if (stored.Finished && recorded.Duration > 0)
            (both.Position, both.Duration, both.Finished) = (recorded.Position, recorded.Duration, recorded.Finished);
        if (recorded.Title == UntitledVideo)
            both.Title = stored.Title ?? recorded.Title;
        return both;
    }

    /// <summary>Best-effort write that never throws. False when the file could not be written, which includes that it
    /// could not be read yet.</summary>
    private bool Save()
    {
        if (_file is null)
            return true; // persistence disabled this session
        if (!CatchUp(ViewerFile.Retries))
            return false;
        lock (_disk)
        {
            string json;
            lock (_lock)
                json = JsonSerializer.Serialize(ToStored(_records), JsonOpts);
            return _file.Write(json);
        }
    }

    /// <summary>The player opened <paramref name="path"/>.</summary>
    /// <param name="byViewer">The viewer chose it, so that it may be written down again after it was removed. False
    /// when the queue moved on by itself.</param>
    /// <param name="again">It goes on where it is: it was open already, or waited while something else played.</param>
    /// <param name="fromPrivate">It was chosen in a private session, also when that is over by now: see
    /// <see cref="OkPlayer.Core.Ffi.QueueResume.OpensFromPrivate"/>.</param>
    /// <param name="reached">With <paramref name="again"/>: it <see cref="IsReached"/> when it went, and still has to
    /// load.</param>
    public void Opened(string path, bool byViewer, bool again = false, bool fromPrivate = false, bool reached = false)
    {
        lock (_lock)
        {
            string key = Key(path);
            _returnToPublicHistory = null;
            _waitForPublicPlayback = false;
            (_privateSubtitle, _privateAudio) = (null, null);
            _foundPlaying &= again && MediaPathComparer.Instance.Equals(key, _playing);
            if (!again)
                _kept.Remove(key);
            bool ofPrivate = _private || fromPrivate;
            // The same entry once more is not reached, unless it is still on its way.
            _reached = !ofPrivate && (again ? reached
                : !byViewer && (_reached || !MediaPathComparer.Instance.Equals(key, _playing)));
            _playing = key;
            if (byViewer && !again && !ofPrivate) // a private session says nothing about what was removed
                _removedWhilePlaying.Remove(_playing);
            if (ofPrivate)
                _openedInPrivate.Add(_playing);
            else if (byViewer && !again)
                _openedInPrivate.Remove(_playing);
        }
    }

    /// <summary>What is open has loaded. When an ordinary queue came to it by itself, it is written down again from now on,
    /// although a private session had it open. Not what the viewer removed.</summary>
    public void Loaded()
    {
        lock (_lock)
        {
            if (_reached && _playing is not null)
                _openedInPrivate.Remove(_playing);
            _reached = false;
        }
    }

    /// <summary>The viewer chose what is open already, on Home or in History, and it goes on where it is. That counts as
    /// opening it.</summary>
    public void ChosenAgain(string path)
    {
        lock (_lock)
        {
            Opened(path, byViewer: true, again: true);
            Chosen(path);
        }
    }

    /// <summary>The viewer chose what waits to be opened, as a Jellyfin title does for its account: written down again from
    /// then on.</summary>
    public void Chosen(string path)
    {
        lock (_lock)
        {
            if (_private)
                return;
            _removedWhilePlaying.Remove(Key(path));
            _openedInPrivate.Remove(Key(path));
        }
    }

    /// <summary>An entry of a queue is another location now, and the same media: it is private if it was.</summary>
    /// <param name="fromPrivate">Whether it was, when several entries had the same location. Null to look.</param>
    public void Renamed(string from, string to, bool? fromPrivate = null)
    {
        lock (_lock)
        {
            bool was = _openedInPrivate.Remove(Key(from));
            if (fromPrivate ?? was)
                _openedInPrivate.Add(Key(to));
            else
                _openedInPrivate.Remove(Key(to));
        }
    }

    /// <summary>A queue of a private session waits at this one, which has not been open: it is of the session as well
    /// (<see cref="IsFromPrivate"/>).</summary>
    internal void WaitsFromPrivate(string path)
    {
        lock (_lock)
            _openedInPrivate.Add(Key(path));
    }

    /// <summary>It was closed when a private session began, and waits again as it did before it.</summary>
    public void OnlyWaited(string path)
    {
        lock (_lock)
            _openedInPrivate.Remove(Key(path));
    }

    /// <summary>Nothing is open in the player any more.</summary>
    public void Closed()
    {
        lock (_lock)
        {
            _playing = null;
            _returnToPublicHistory = null;
            _waitForPublicPlayback = false;
            (_privateSubtitle, _privateAudio) = (null, null);
            _foundPlaying = false;
        }
    }

    /// <summary>The viewer found a moved file, it is the one that plays, and its entry came with a further place. True
    /// once, for the player to go there; until then nothing is written over that place.</summary>
    public bool TakeFoundPlace()
    {
        lock (_lock)
        {
            bool found = _foundPlaying;
            _foundPlaying = false;
            return found;
        }
    }

    /// <summary>The player does not go to the place in the entry of what plays: nothing is written over it until the
    /// viewer has come that far, or opens it once more.</summary>
    public void KeepPlace()
    {
        lock (_lock)
            if (_playing is not null)
                _kept.Add(_playing);
    }

    /// <summary>The place <see cref="KeepPlace"/> holds on to for what plays, or null. The next start goes there, not
    /// to where the viewer is.</summary>
    public double? KeptPlace
    {
        get
        {
            lock (_lock)
                return _playing is { } key && _kept.Contains(key) ? Find(key)?.Position : null;
        }
    }

    /// <summary>The viewer removed this while it played and has not opened it since: nothing is written down for
    /// it.</summary>
    public bool IsRemoved(string path)
    {
        lock (_lock)
            return _removedWhilePlaying.Contains(Key(path));
    }

    /// <summary>An ordinary queue has come to this by itself, and it has not loaded yet. Once it has, it is no longer
    /// <see cref="IsFromPrivate"/>.</summary>
    public bool IsReached(string path)
    {
        lock (_lock)
            return _reached && MediaPathComparer.Instance.Equals(Key(path), _playing);
    }

    /// <summary>It was open in a private session, and since then neither the viewer has opened it nor an ordinary queue has
    /// come to it: nothing is written down for it.</summary>
    public bool IsFromPrivate(string path)
    {
        lock (_lock)
            return _openedInPrivate.Contains(Key(path));
    }

    /// <summary>This is private now: everything during a private session, and what was open in one also after it. It is not
    /// named outside the player. For the YouTube sign-in see <see cref="OkPlayer.Core.Ffi.QueueResume.PrivateLookup"/>.</summary>
    public bool IsPrivate(string path) => Private || IsFromPrivate(path);

    /// <summary>Whether what is watched of this may be written down: here, and in the YouTube lists. Not in a private
    /// session, not for what was open in one, and not after it was removed while it played.</summary>
    public bool Records(string path) => !IsPrivate(path) && IsTrackable(path) && !IsRemoved(path);

    public FileRecord? Get(string path)
    {
        if (string.IsNullOrEmpty(path))
            return null;
        lock (_lock)
            return Find(path);
    }

    /// <summary>What a YouTube video is called, or null when that is not known. Null for a file too.</summary>
    public string? VideoTitle(string path) =>
        VideoAt(path) is not null && Get(path)?.Title is { } title && title != UntitledVideo && !string.IsNullOrWhiteSpace(title)
            ? title : null;

    /// <summary>What a list calls a YouTube video that nothing else names, instead of a piece of its address. Null for
    /// everything else.</summary>
    public string? VideoLabel(string path) => VideoAt(path) is null ? null : VideoTitle(path) ?? UntitledVideo;

    private const string UntitledVideo = "YouTube video";

    /// <summary>What an entry is kept under: the plain watch page of a YouTube video, otherwise the path itself.</summary>
    private static string Key(string path) => VideoAt(path)?.WatchUrl ?? path;

    private static YouTubeLink? VideoAt(string path)
        => path.Contains("://", StringComparison.Ordinal)
            && YouTubeLink.Classify(path, out var link) == YouTubeLinkKind.Video ? link : null;

    /// <summary>What to call an entry that nobody has named.</summary>
    private static string NameOf(string path) => VideoAt(path) is null ? Path.GetFileNameWithoutExtension(path) : UntitledVideo;

    /// <summary>Versions before this one ignore the case of every key and drop the whole file when two are then equal.
    /// So the second of two such videos gets a number behind a <c>#</c>, which no version takes for a part of the id.</summary>
    private static Dictionary<string, FileRecord> ToStored(Dictionary<string, FileRecord> records)
    {
        var stored = new Dictionary<string, FileRecord>(StringComparer.OrdinalIgnoreCase);
        foreach (var (path, record) in records)
        {
            string key = path;
            for (int number = 2; !stored.TryAdd(key, record); number++)
                key = $"{path}#{number}";
        }
        return stored;
    }

    private static Dictionary<string, FileRecord> FromStored(Dictionary<string, FileRecord> stored)
    {
        var records = new Dictionary<string, FileRecord>(MediaPathComparer.Instance);
        foreach (var (key, record) in stored)
        {
            if (record is null)
                continue;
            record.Bookmarks ??= new();
            record.UserChapters ??= new();
            record.UserChapters.RemoveAll(chapter => chapter is null);
            records.TryAdd(Key(key), record);
        }
        return HistoryNames.OnePerFile(records, MergeAll);
    }

    /// <summary>Say that files were reached through links before (or from Explorer still are). What was saved under
    /// <c>Shown</c> then counts for <c>Path</c> too, unless <c>Path</c> was played later. The old entry stays.</summary>
    public void AlsoKnownAs(IEnumerable<(string Path, string Shown)> files)
    {
        lock (_lock)
            foreach (var (path, shown) in files)
                if (!string.Equals(path, shown, StringComparison.OrdinalIgnoreCase) && _records.ContainsKey(shown))
                    _alsoKnownAs[path] = shown;
    }

    private FileRecord? Find(string path)
    {
        path = Key(path);
        _records.TryGetValue(path, out var own);
        return Other(path, own) ?? own;
    }

    /// <summary>The entry under the path through a link, when it is newer than the file's own.</summary>
    private FileRecord? Other(string path, FileRecord? own) =>
        _alsoKnownAs.TryGetValue(path, out string? shown) && _records.TryGetValue(shown, out var other) &&
        (own is null || string.CompareOrdinal(other.LastOpenedUtc, own.LastOpenedUtc) > 0) ? other : null;

    /// <summary>The file's own entry for a change, or null when nothing is saved. An entry from the path through a
    /// link is taken over first, with the marks of both.</summary>
    private FileRecord? Own(string path)
    {
        path = Key(path);
        _records.TryGetValue(path, out var own);
        if (Other(path, own) is { } other)
        {
            var taken = JsonSerializer.Deserialize<FileRecord>(JsonSerializer.Serialize(other, JsonOpts), JsonOpts)!;
            if (own is not null)
            {
                taken.PosterPath = own.PosterPath ?? taken.PosterPath;
                taken.SubtitleId ??= own.SubtitleId;
                taken.AudioId ??= own.AudioId;
                taken.Bookmarks.AddRange(own.Bookmarks.Where(b => !taken.Bookmarks.Any(t => Math.Abs(t - b) < 0.5)));
                taken.Bookmarks.Sort();
                taken.UserChapters.AddRange(own.UserChapters.Where(c => !taken.UserChapters.Any(t => Math.Abs(t.Time - c.Time) < 0.5)));
                taken.UserChapters.Sort((a, b) => a.Time.CompareTo(b.Time));
            }
            _records[path] = own = taken;
        }
        _alsoKnownAs.Remove(path);
        return own;
    }

    /// <summary>Record the latest position/duration for a local file or a YouTube video (creates the entry if needed).
    /// <paramref name="finished"/> marks the file watched-to-end; it always overwrites the prior value,
    /// so re-watching a completed file from the start clears the flag. <paramref name="subtitleId"/> and
    /// <paramref name="audioId"/> remember the user's per-file track choice and are written ONLY when supplied
    /// (a <c>null</c> arg leaves the stored value untouched, so a caller that doesn't know the selection — or
    /// a record made before a track was picked — never clears a previously remembered one). See
    /// <see cref="FileRecord.SubtitleId"/> for the value convention.</summary>
    /// <param name="title">The name of a YouTube video, when it is known. A file is named after itself.</param>
    /// <param name="atEnd">The viewer is in the final stretch, so <paramref name="position"/> is the start again.</param>
    public void Record(string path, double position, double duration, bool finished = false,
                       int? subtitleId = null, int? audioId = null, string? title = null, bool atEnd = false)
    {
        if (!Records(path))
            return;
        lock (_lock)
        {
            FileRecord r = GetOrCreate(path);
            string key = Key(path);
            bool playing = MediaPathComparer.Instance.Equals(_playing, key);
            if (!playing || !_waitForPublicPlayback || finished)
            {
                if (finished || atEnd || position >= r.Position)
                    _kept.Remove(key);
                if (!_kept.Contains(key) && !(_foundPlaying && playing))
                    (r.Position, r.Finished) = (position, finished);
            }
            if (duration > 0)
                r.Duration = duration;
            r.Title = VideoAt(path) is null ? Path.GetFileNameWithoutExtension(path) : title ?? r.Title ?? UntitledVideo;
            r.LastOpenedUtc = DateTime.UtcNow.ToString("o");
            if (subtitleId.HasValue && (!playing || subtitleId != _privateSubtitle))
            {
                r.SubtitleId = subtitleId;
                if (playing) _privateSubtitle = null;
            }
            if (audioId.HasValue && (!playing || audioId != _privateAudio))
            {
                r.AudioId = audioId;
                if (playing) _privateAudio = null;
            }
        }
        Save();
    }

    /// <summary>Add a bookmark; returns false (no toast) for untrackable paths such as URLs, or while
    /// a <see cref="Private"/> session is active (nothing is persisted in incognito), or after the file
    /// was removed while it played (<see cref="IsRemoved"/>) or was open in one (<see cref="IsFromPrivate"/>).</summary>
    public bool AddBookmark(string path, double time)
    {
        if (!Records(path))
            return false;
        lock (_lock)
        {
            FileRecord r = GetOrCreate(path);
            // Keep a bookmark-first record complete so recents ordering/metadata stay correct.
            if (string.IsNullOrEmpty(r.Title))
                r.Title = NameOf(path);
            if (string.IsNullOrEmpty(r.LastOpenedUtc))
                r.LastOpenedUtc = DateTime.UtcNow.ToString("o");
            if (!r.Bookmarks.Any(b => Math.Abs(b - time) < 0.5))
            {
                r.Bookmarks.Add(time);
                r.Bookmarks.Sort();
            }
        }
        Save();
        return true;
    }

    /// <summary>Name the picture of an entry. Never makes an entry: a picture takes a while, and the entry may have
    /// been removed meanwhile. The picture is deleted then.</summary>
    public void SetPoster(string path, string posterPath)
    {
        if (!IsTrackable(path))
            return;
        bool known;
        lock (_lock)
        {
            known = Find(path) is not null;
            if (known && !Private)
                Own(path)!.PosterPath = posterPath;
        }
        if (!known)
            DeleteUnusedPosters();
        else if (!Private)
            Save();
    }

    /// <summary>Put a picture that was just made in its place and name it, in one step: an entry that was removed
    /// meanwhile gets none, and nor does any during a private session.</summary>
    /// <param name="made">The new picture, on the same drive as <paramref name="poster"/>.</param>
    /// <param name="watched">It is a frame of what the viewer sees: none is kept of what <see cref="IsPrivate"/>.</param>
    /// <returns>False when nothing was put there; <paramref name="made"/> is left as it is then.</returns>
    public bool AddPoster(string path, string made, string poster, bool watched = false)
    {
        lock (_lock)
        {
            if ((watched ? IsPrivate(path) : Private) || Find(path) is null)
                return false;
            try { File.Move(made, poster, overwrite: true); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return false; }
            Own(path)!.PosterPath = poster;
        }
        Save();
        return true;
    }

    private void DeleteUnusedPosters()
    {
        if (_posters is null)
            return;
        List<(string, string?)> entries;
        lock (_lock)
            entries = _records.Select(kv => (kv.Key, kv.Value.PosterPath)).ToList();
        PosterFiles.DeleteUnused(_posters, entries);
    }

    public IReadOnlyList<double> GetBookmarks(string path)
    {
        lock (_lock)
            return Find(path) is { } r ? r.Bookmarks.ToList() : new List<double>();
    }

    /// <summary>False when that could not be saved; the bookmark is still there then.</summary>
    public bool RemoveBookmark(string path, double time) => !Private && RemoveMarks(path, r => r.Bookmarks, b => Math.Abs(b - time) < 0.01);

    private bool RemoveMarks<T>(string path, Func<FileRecord, List<T>> marksOf, Predicate<T> goes)
    {
        if (!CatchUp(ViewerFile.Retries))
            return false;
        List<T>? marks = null, before = null;
        lock (_lock)
            if (Own(path) is { } r)
            {
                marks = marksOf(r);
                before = marks.ToList();
                marks.RemoveAll(goes);
            }
        if (marks is null || Save())
            return true;
        lock (_lock)
        {
            marks.Clear();
            marks.AddRange(before!);
        }
        return false;
    }

    public bool AddUserChapter(string path, double time, string title)
    {
        if (!Records(path))
            return false;
        bool added = false;
        lock (_lock)
        {
            FileRecord r = GetOrCreate(path);
            if (string.IsNullOrEmpty(r.Title))
                r.Title = NameOf(path);
            if (string.IsNullOrEmpty(r.LastOpenedUtc))
                r.LastOpenedUtc = DateTime.UtcNow.ToString("o");
            if (!r.UserChapters.Any(c => Math.Abs(c.Time - time) < 0.5))
            {
                r.UserChapters.Add(new ChapterMark { Time = time, Title = title });
                r.UserChapters.Sort((a, b) => a.Time.CompareTo(b.Time));
                added = true;
            }
        }
        if (added)
            Save();
        return added; // false when a chapter already sits within 0.5s, so the caller won't claim it added one
    }

    /// <summary>False when nothing may be written down for this now (<see cref="Records"/>), or the viewer has no
    /// chapter there. A new name is new text, so unlike a removal it does not count in a private session.</summary>
    public bool RenameUserChapter(string path, double time, string title)
    {
        if (!Records(path))
            return false;
        lock (_lock)
        {
            if (Own(path)?.UserChapters.FirstOrDefault(c => Math.Abs(c.Time - time) < 0.01) is not { } mark)
                return false;
            mark.Title = title;
        }
        Save();
        return true;
    }

    /// <summary>False when that could not be saved; the chapter is still there then.</summary>
    public bool RemoveUserChapter(string path, double time) =>
        RemoveMarks(path, r => r.UserChapters, c => Math.Abs(c.Time - time) < 0.01);

    /// <summary>The user's own chapters for a file (copies, so callers can't mutate the stored list).</summary>
    public IReadOnlyList<ChapterMark> GetUserChapters(string path)
    {
        lock (_lock)
            return Find(path) is { } r
                ? r.UserChapters.Select(c => new ChapterMark { Time = c.Time, Title = c.Title }).ToList()
                : new List<ChapterMark>();
    }

    /// <summary>Most-recently-opened existing files, newest first, for continue-watching.</summary>
    public IReadOnlyList<(string Path, FileRecord Record)> Recents(int count)
    {
        lock (_lock)
            return _records
                .Where(kv => IsListable(kv.Key))
                .OrderByDescending(kv => kv.Value.LastOpenedUtc, StringComparer.Ordinal)
                .Take(count)
                .Select(kv => (kv.Key, kv.Value))
                .ToList();
    }

    /// <summary>Every tracked file, newest-opened first — the full History list. Unlike <see cref="Recents"/>
    /// this keeps finished files, and files that are gone: History is where a moved file is found again or
    /// its entry removed. Never touches the disk; see <see cref="Availability"/> for what is known of a file.</summary>
    public IReadOnlyList<(string Path, FileRecord Record)> All()
    {
        lock (_lock)
            return _records
                .OrderByDescending(kv => kv.Value.LastOpenedUtc, StringComparer.Ordinal)
                .Select(kv => (kv.Key, kv.Value))
                .ToList();
    }

    /// <summary>What the last look found out about a file, or null while there was none. Never touches the disk.</summary>
    public FileAvailability? Availability(string path) => _files.Last(path);

    /// <summary>Have every tracked local file looked at again in the background;
    /// <see cref="AvailabilityChanged"/> follows if an answer differs.</summary>
    public void CheckFiles()
    {
        List<string> paths;
        lock (_lock)
            paths = _records.Keys.Where(IsTrackable).ToList();
        _files.Request(paths);
    }

    /// <summary>Remove those of the <paramref name="confirmed"/> entries whose files are still missing, in one
    /// write. They are looked at once more first: a file that is back, or whose drive is not connected, keeps
    /// its entry. Nothing is removed when the disk does not answer or the write fails.</summary>
    public async Task<HistoryEditResult> RemoveMissingAsync(IEnumerable<string> confirmed)
    {
        List<string> paths;
        lock (_lock)
            paths = confirmed.Where(path => IsTrackable(path) && _records.ContainsKey(path)).ToList();
        if (paths.Count == 0)
            return HistoryEditResult.Unchanged;
        if (await _files.ConfirmAsync(paths) is not { } missing)
            return HistoryEditResult.NoAnswer;
        var gone = new HashSet<string>(missing, MediaPathComparer.Instance);
        return RemoveWhere((path, _) => gone.Contains(path), byViewer: true, out int _);
    }

    /// <summary>Remove entries in one write, or none when it fails, and the pictures only they had.</summary>
    /// <param name="byViewer">The viewer asked for exactly these: they are told to who else remembers them, and what
    /// plays does not come back.</param>
    private HistoryEditResult RemoveWhere(Func<string, FileRecord, bool> goes, bool byViewer, out int count)
    {
        count = 0;
        if (!CatchUp(ViewerFile.Retries))
            return HistoryEditResult.NotSaved;
        List<KeyValuePair<string, FileRecord>> removed;
        List<string> names;
        List<string>? playing = null; // every name of what plays, when that is among them
        lock (_lock)
        {
            removed = _records.Where(kv => goes(kv.Key, kv.Value)).ToList();
            names = removed.SelectMany(kv => Names(kv.Key)).ToList();
            if (byViewer && _playing is not null)
                playing = removed.Select(kv => Names(kv.Key)).FirstOrDefault(of => of.Contains(_playing, MediaPathComparer.Instance));
            foreach (var (path, _) in removed)
                _records.Remove(path);
        }
        if (removed.Count == 0)
            return HistoryEditResult.Unchanged;
        if (!Save())
        {
            lock (_lock)
                foreach (var (path, record) in removed)
                    _records.TryAdd(path, record);
            return HistoryEditResult.NotSaved;
        }
        count = removed.Count;
        lock (_lock)
        {
            foreach (var (path, _) in removed)
                _alsoKnownAs.Remove(path);
            if (playing is not null)
                _removedWhilePlaying.UnionWith(playing);
        }
        DeleteUnusedPosters();
        if (byViewer)
            Removed?.Invoke(names);
        Changed?.Invoke();
        return HistoryEditResult.Done;
    }

    /// <summary>The media at <paramref name="from"/> is now at <paramref name="to"/>: move its record there,
    /// with position, tracks, bookmarks and chapters. When <paramref name="to"/> has a record of its own the
    /// two become one (<see cref="Merge"/>). Does nothing in a <see cref="Private"/> session, which must not
    /// write down a new place.</summary>
    public async Task<HistoryEditResult> RelocateAsync(string from, string to)
    {
        if (Private)
            return HistoryEditResult.Unchanged;
        if (!IsTrackable(to) || !await Task.Run(() => File.Exists(to)))
            return HistoryEditResult.NotThere;
        if (!MediaFormats.IsMedia(to))
            return HistoryEditResult.NotMedia;
        if (!CatchUp(ViewerFile.Retries))
            return HistoryEditResult.NotSaved;
        FileRecord? old, other;
        lock (_lock)
        {
            if (string.Equals(from, to, StringComparison.OrdinalIgnoreCase) || !_records.Remove(from, out old))
                return HistoryEditResult.Unchanged;
            _records.Remove(to, out other);
            FileRecord merged = Merge(old, other);
            // Record() names an entry after its file, so a renamed file takes its new name.
            if (string.IsNullOrEmpty(old.Title) || old.Title == Path.GetFileNameWithoutExtension(from))
                merged.Title = Path.GetFileNameWithoutExtension(to);
            _records[to] = merged;
            _foundPlaying = MediaPathComparer.Instance.Equals(_playing, to)
                && !merged.Finished && merged.Position > (other?.Position ?? 0);
        }
        if (!Save())
        {
            lock (_lock)
            {
                _foundPlaying = false;
                _records.Remove(to);
                _records[from] = old;
                if (other is not null)
                    _records[to] = other;
            }
            return HistoryEditResult.NotSaved;
        }
        _files.MarkPresent(to);
        Changed?.Invoke();
        return HistoryEditResult.Done;
    }

    /// <summary>One record out of two of the same media, by the rules of the shared core: the furthest
    /// progress, the latest opening and the bookmarks of both; anything else comes from
    /// <paramref name="record"/>, or from <paramref name="other"/> where that one has nothing.</summary>
    private static FileRecord Merge(FileRecord record, FileRecord? other)
    {
        other ??= new FileRecord();
        FileRecord furthest = other.Finished || (!record.Finished && other.Position > record.Position) ? other : record;
        var bookmarks = record.Bookmarks.ToList();
        foreach (double time in other.Bookmarks)
            if (!bookmarks.Any(b => Math.Abs(b - time) < 0.5))
                bookmarks.Add(time);
        bookmarks.Sort();
        return new FileRecord
        {
            Position = furthest.Position,
            Duration = furthest.Duration > 0 ? furthest.Duration : Math.Max(record.Duration, other.Duration),
            Finished = furthest.Finished,
            LastOpenedUtc = string.CompareOrdinal(record.LastOpenedUtc, other.LastOpenedUtc) >= 0
                ? record.LastOpenedUtc : other.LastOpenedUtc,
            Title = record.Title ?? other.Title,
            // A poster can also be a mark that none could be made; a real one is worth more.
            PosterPath = Path.IsPathFullyQualified(record.PosterPath ?? string.Empty)
                ? record.PosterPath : other.PosterPath ?? record.PosterPath,
            SubtitleId = record.SubtitleId ?? other.SubtitleId,
            AudioId = record.AudioId ?? other.AudioId,
            Bookmarks = bookmarks,
            UserChapters = (record.UserChapters.Count > 0 ? record : other).UserChapters.ToList(),
        };
    }

    /// <summary><see cref="Merge"/> for two entries that were one file all along. The chapters the viewer added to either
    /// stay as well, and when one says that the film is finished, the one opened later is right.</summary>
    private static FileRecord MergeAll(FileRecord record, FileRecord? other)
    {
        FileRecord both = Merge(record, other);
        if (other is null)
            return both;
        both.UserChapters = record.UserChapters
            .Concat(other.UserChapters.Where(c => !record.UserChapters.Any(r => Math.Abs(r.Time - c.Time) < 0.5)))
            .OrderBy(c => c.Time).ToList();
        if (record.Finished != other.Finished)
        {
            FileRecord later = string.CompareOrdinal(record.LastOpenedUtc, other.LastOpenedUtc) >= 0 ? record : other;
            (both.Position, both.Duration, both.Finished) = (later.Position, later.Duration, later.Finished);
        }
        return both;
    }

    /// <summary>Whether a tracked path should still be listed in recents. Local files are listed only
    /// while they exist (a deleted file shouldn't linger). But <see cref="File.Exists"/> is unreliable for
    /// network paths — an NFS/SMB share that is briefly slow, offline, or auth-gated returns <c>false</c> even
    /// when the file is there (Exists swallows the IO/timeout exception) — so a URL or a network path (UNC or a
    /// mapped network drive) is never hidden on a false Exists; only a genuinely local-and-missing file is
    /// dropped. Without this, an NFS file vanished from recents on any transient blip.</summary>
    private static bool IsListable(string path)
        => path.Contains("://", StringComparison.Ordinal) || NetworkPath.IsNetwork(path) || File.Exists(path);

    /// <summary>Wipe all watch history (resume positions, recents, bookmarks, user chapters) and its pictures. What
    /// plays goes on, and is not written down again until the viewer opens it again.</summary>
    /// <returns>The number of files forgotten, or null when that could not be saved; nothing changed then.</returns>
    public int? Clear()
    {
        if (RemoveWhere((_, _) => true, byViewer: false, out int removed) == HistoryEditResult.NotSaved)
            return null;
        lock (_lock)
            if (_playing is not null)
                _removedWhilePlaying.Add(_playing); // also when it had no entry yet
        if (removed == 0)
            DeleteUnusedPosters(); // some may be left from before
        Cleared?.Invoke();
        return removed;
    }

    /// <summary>Remove a single file's entry (resume position, bookmarks, user chapters, poster). Raises
    /// <see cref="Changed"/> so open surfaces — the recents shelf and the History list — refresh instead of showing it
    /// again. What plays goes on, and is not written down again until the viewer opens it again.</summary>
    public HistoryEditResult Remove(string path)
    {
        if (string.IsNullOrEmpty(path))
            return HistoryEditResult.Unchanged;
        path = Key(path);
        return RemoveWhere((key, _) => MediaPathComparer.Instance.Equals(key, path), byViewer: true, out int _);
    }

    /// <summary>What a file may be open as when its entry is <paramref name="path"/>: see <see cref="AlsoKnownAs"/>.</summary>
    public IReadOnlyList<string> NamesOf(string path)
    {
        lock (_lock)
            return Names(Key(path));
    }

    /// <summary>The path of an entry, and the real paths of files that were reached through it.</summary>
    private List<string> Names(string path) =>
        _alsoKnownAs.Where(other => string.Equals(other.Value, path, StringComparison.OrdinalIgnoreCase))
            .Select(other => other.Key).Prepend(path).ToList();

    /// <summary>Retention: drop records last opened more than <paramref name="days"/> days ago.
    /// <paramref name="days"/> &lt;= 0 keeps everything (the default). Records with no/unparseable
    /// timestamp are kept. Returns the number pruned; persists only when something was removed.</summary>
    public int PruneOlderThan(int days)
    {
        _keepDays = days;
        if (days <= 0)
            return 0;
        HashSet<string> stale;
        lock (_lock)
            stale = Stale(_records, days);
        if (stale.Count == 0)
            return 0;
        RemoveWhere((path, _) => stale.Contains(path), byViewer: false, out int removed);
        return removed;
    }

    private static HashSet<string> Stale(Dictionary<string, FileRecord> records, int days)
    {
        var stale = new HashSet<string>(MediaPathComparer.Instance);
        if (days <= 0)
            return stale;
        DateTime cutoff = DateTime.UtcNow.AddDays(-days);
        foreach (var (path, record) in records)
            if (DateTime.TryParse(record.LastOpenedUtc, null, System.Globalization.DateTimeStyles.RoundtripKind, out var t)
                && t < cutoff)
                stale.Add(path);
        return stale;
    }

    private FileRecord GetOrCreate(string path)
    {
        if (Own(path) is not { } r)
        {
            r = new FileRecord();
            _records[Key(path)] = r;
        }
        return r;
    }

    private static bool IsTrackable(string path)
        => !string.IsNullOrEmpty(path)
            && (!path.Contains("://", StringComparison.Ordinal) || VideoAt(path) is not null);
}
