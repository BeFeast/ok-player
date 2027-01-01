using System.Text;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>The queue an earlier start left. Open its current entry paused at <see cref="Position"/>.</summary>
/// <param name="Position">Seconds into the current entry.</param>
/// <param name="AutoAdvance">Whether the next entry plays by itself.</param>
/// <param name="Waits">Its current entry is a Jellyfin title that opens nothing until its account is there; see
/// <see cref="Jellyfin.JellyfinQueueReturn"/>.</param>
/// <param name="WaitsForPlay">With <paramref name="Waits"/>: it is a YouTube video instead, and opens when the viewer presses
/// Play. A start asks YouTube for nothing.</param>
public sealed record ResumedQueue(
    Playlist Playlist, double Position, bool AutoAdvance, MediaLane Lane = MediaLane.Video, bool Waits = false,
    bool WaitsForPlay = false, bool ContinuesLocal = false);

/// <summary>An entry of the queue has another location.</summary>
public sealed record QueueRowChange(string Row, string Stream)
{
    public override string ToString() => nameof(QueueRowChange);
}

/// <summary>What the locations a Jellyfin account gave change in the queue.</summary>
/// <param name="Start">Load the current entry now, paused at this second. Null when nothing is to load.</param>
public sealed record QueueRowsAnswer(IReadOnlyList<QueueRowChange> Rows, double? Start);

/// <summary>What the player holds when it closes.</summary>
/// <param name="Playlist">Null while the folder of the file is still being listed.</param>
/// <param name="Source">What the engine opens or plays, or null. A queue without it is kept only while its current entry
/// is a Jellyfin title that waits or did not load.</param>
/// <param name="Position">Seconds into it, or null while that is not known.</param>
/// <param name="PutAway">It waited before a private session and was put away for it, so it is kept in the session too.</param>
public sealed record FrontQueue(
    Playlist? Playlist, string? Source, double? Position, bool AutoAdvance, MediaLane Lane = MediaLane.Video,
    bool PutAway = false)
{
    /// <summary>A queue that has stopped before its current entry: the next start goes on with that.</summary>
    /// <param name="remembered">Its place in History. Without one it starts at its beginning.</param>
    public static FrontQueue Stopped(Playlist queue, double? remembered, bool autoAdvance, MediaLane lane) =>
        new(queue, queue.Current, remembered ?? 0, autoAdvance, lane);
}

/// <summary>
/// Up Next across a restart of the player. What is kept, what is dropped and the document are the shared core's
/// (<c>okp_core::queue_handoff</c>); this passes it the shell's queue and knows whether that queue may come back.
/// Without a usable core nothing is kept and nothing comes back. Call it from one thread. Only
/// <see cref="Finish"/> waits for the writer.
/// </summary>
/// <param name="configDirectory">The absolute directory of the settings and the history.</param>
/// <param name="log">Told once why the core cannot be used.</param>
public sealed class QueueResume(string configDirectory, Action<string> log) : IDisposable
{
    private readonly Func<string, string>? _core;
    private QueueResumeHandle? _handle;
    private bool _unusable;
    private bool _private;
    private bool _withheld; // the queue in front stays away from the next start
    private bool _guest;    // see Guest
    private readonly HashSet<string> _left = new(StringComparer.OrdinalIgnoreCase); // see FileLeft
    private bool _holds;    // the core holds the document of what was put away, if there is one
    private bool _notedLocalPlay;
    private bool _publicReachedEnd;
    private bool _across;   // see OpensAcross

    /// <summary>For tests without the library.</summary>
    /// <param name="core">Answers a request in place of the core.</param>
    internal QueueResume(string configDirectory, Action<string> log, Func<string, string> core) : this(configDirectory, log) =>
        _core = core;

    /// <summary>The next start must not bring back the queue in front. It takes this along when it is
    /// parked.</summary>
    public bool Withheld => _withheld;

    /// <summary>The queue in front is one of a private session, which may be over: it was chosen in it, or was in front in
    /// it. Unlike <see cref="Withheld"/> it says nothing of what was removed from History. It is taken along in the same
    /// way.</summary>
    public bool Guest => _guest;

    /// <summary>What opens now was chosen in a private session, also when that is over: it had to be read first
    /// (<see cref="OpensAcross"/>), or it is an entry of such a queue.</summary>
    /// <param name="inQueue">It is opened from Up Next, or because the entry before has ended.</param>
    public bool OpensFromPrivate(bool inQueue) => _across || (inQueue && _guest);

    /// <summary>The same for <paramref name="path"/>, as the player opens it. The next entry of a queue is private when the
    /// queue is. The one in front of a private queue, opened once more, is what it was: it may only have waited during the
    /// session, or the viewer has chosen it since. In an ordinary queue the mark says only that it has not loaded yet.</summary>
    /// <param name="queue">The queue in front. A Jellyfin title has its new location there by now.</param>
    /// <param name="front">What is open or waits until now.</param>
    /// <param name="returning">What was parked is brought back.</param>
    /// <param name="wasPrivate"><see cref="OkPlayer.App.Services.HistoryService.IsFromPrivate"/> of it, or
    /// <see cref="ParkedLane.Private"/> when it is brought back.</param>
    public bool OpensFromPrivate(string path, bool inQueue, Playlist? queue, string? front, bool returning, bool wasPrivate)
    {
        if (returning)
            return _across || wasPrivate;
        bool stream = Jellyfin.JellyfinPlayback.IsStream(path);
        bool entry = inQueue || (stream && queue?.Contains(path) == true);
        // Not the cursor of the queue for anything else: it may have moved on already.
        bool same = MediaPathComparer.Instance.Equals(path, front) || (stream && queue?.Current == path);
        return _across || (entry && _guest && (!same || wasPrivate));
    }

    /// <summary>The queue in front has stopped before this entry, which opens when the viewer presses Play, perhaps after the
    /// private session the queue is of. It is as private then as if the queue had come to it by itself. One of an ordinary queue
    /// stays ordinary, also when it waits through a private session.</summary>
    public void StopsAt(OkPlayer.App.Services.HistoryService history, string path)
    {
        if (OpensFromPrivate(inQueue: true))
            history.WaitsFromPrivate(path);
    }

    /// <summary>Whether YouTube must not be asked with the viewer's sign-in for the video that opens now: during a private
    /// session, and after it for what is of its queue. A video that was open in one is ordinary in another queue, also while
    /// it is looked up, when History does not count it as reached yet.</summary>
    /// <param name="history">Has been told of this open.</param>
    /// <param name="returning">What was parked and is brought back, or null. Its queue is not in front yet.</param>
    /// <returns>To be asked at every step of the lookup, on any thread.</returns>
    public Func<bool> PrivateLookup(OkPlayer.App.Services.HistoryService history, string path, ParkedLane? returning = null)
    {
        bool ofPrivate = _across || (returning?.Guest ?? _guest);
        int switches = PrivateSwitches;
        return () => history.Private || ((ofPrivate || switches != PrivateSwitches) && history.IsFromPrivate(path));
    }

    /// <summary>The viewer opens something that the queue in front may hold too. That queue is of a private session which is
    /// over, so what they open begins one of its own, and its next entries are kept in History.</summary>
    /// <param name="inQueue">As for <see cref="OpensFromPrivate"/>.</param>
    public bool BeginsAnew(bool inQueue) => _guest && !_private && !_across && !inQueue;

    /// <summary>What opens now is a step within the queue in front, which stays there.</summary>
    /// <param name="inQueue">As for <see cref="OpensFromPrivate"/>.</param>
    public bool GoesOn(Playlist? queue, string path, bool inQueue) =>
        queue?.Contains(path) == true && (Jellyfin.JellyfinPlayback.IsStream(path) || !BeginsAnew(inQueue));

    /// <summary>What opens now is a list, which has to be read first. It may be the entry of another one.</summary>
    /// <param name="inQueue">As for <see cref="OpensFromPrivate"/>.</param>
    /// <returns>For <see cref="OpensAcross"/> and <see cref="OpenedSince"/> once it has been read:
    /// <see cref="PrivateSwitches"/>, or what that never is when the list comes from a private session that is over.</returns>
    public int ReadsList(bool inQueue)
    {
        bool fromPrivate = OpensFromPrivate(inQueue);
        _across = false; // something else may open while it is read
        return fromPrivate && !_private ? -1 : PrivateSwitches;
    }

    /// <summary>What was about to open did not. The next open has nothing to do with <see cref="OpensAcross"/>.</summary>
    public void DidNotOpen() => _across = false;

    /// <summary>A saved queue may still come back, so <see cref="Take"/> is worth asking again.</summary>
    public bool Reading { get; private set; }

    /// <summary>Changes when the private session is switched; see <see cref="OpenedSince"/>.</summary>
    public int PrivateSwitches { get; private set; }

    /// <summary>A private session is on.</summary>
    internal bool InPrivate => _private;

    /// <summary>See <see cref="OpensAcross"/>.</summary>
    internal bool Across => _across;

    /// <summary>What waited when the private session began, as it was. It stays until it is shown again or something else
    /// is opened after the session. See <c>okp_core::queue_handoff</c>.</summary>
    internal ParkedLane? PutAway { get; private set; }

    /// <summary>The viewer has changed it since the session, in the copy that plays on.</summary>
    internal void Changed(ParkedLane putAway) => PutAway = putAway;

    /// <summary>The viewer has taken what it waits at out of that copy: it does not come back.</summary>
    internal void LetPutAwayGo()
    {
        (_holds, PutAway) = (false, null);
        Ask(new LetQueueGo());
    }

    /// <summary>The process started.</summary>
    /// <param name="named">Its command line named something to open, usable or not.</param>
    public void Launch(bool named, bool privateSession, bool resume)
    {
        _private = privateSession;
        Ask(new LaunchQueueResume(configDirectory, named, privateSession, resume));
    }

    /// <summary>The player can take media now.</summary>
    public void PlayerReady() => Ask(new QueueResumeReady());

    /// <summary>The saved queue, once, when it has been read and the player is ready.</summary>
    public ResumedQueue? Take()
    {
        return Reading ? Restore(Ask(new TakeResumedQueue())) : null;
    }

    private ResumedQueue? Restore(QueueResumeReply? reply)
    {
        if (reply?.Queue is not { } queue)
            return null;
        (_withheld, _guest) = (false, false);
        ContinuesLocal = reply.ContinuesLocal;
        if (ContinuesLocal)
            ReachedEnd = _publicReachedEnd;
        _notedLocalPlay = false;
        return new ResumedQueue(
            Playlist.Restore(queue.Items, queue.Index, queue.Order, queue.Repeat), reply.Position, queue.AutoAdvance,
            queue.Lane, reply.Waits, reply.WaitsForPlay, reply.ContinuesLocal);
    }

    /// <summary>What is in front is closed, or something else opens: the saved queue does not come back now, and a title that
    /// waits does not start. A queue that nobody has seen stays on disk until <see cref="QueueOpened"/>.</summary>
    public void Cancel()
    {
        ContinuesLocal = false;
        Ask(new QueueLeaves());
    }

    /// <summary>The current file played to a natural end. Reset when another file opens.</summary>
    public bool ReachedEnd { get; set; }

    /// <summary>The engine reached a genuine EOF for the current source.</summary>
    public void NaturalEnd(string? source, MediaLane lane)
    {
        ReachedEnd = true;
        if (_private && lane == MediaLane.Video && source is not null
            && (!source.Contains("://", StringComparison.Ordinal) || Jellyfin.JellyfinPlayback.IsStream(source)))
            Cancel();
    }

    /// <summary>The local video is continuing from before the private session.</summary>
    public bool ContinuesLocal { get; private set; }

    /// <summary>The uninterrupted local video advanced during public playback.</summary>
    public void LocalPlayed(string row, double position)
    {
        if (!ContinuesLocal || _notedLocalPlay || _private || !double.IsFinite(position))
            return;
        _notedLocalPlay = true;
        Ask(new LocalQueuePlayed(row, position));
    }

    /// <summary>Something was chosen that may open nothing. A queue still being read does not come back now. One that
    /// waits for its Jellyfin account stays on disk until something opens.</summary>
    public void LeaveUnread() => Ask(new LeaveUnreadQueue());

    /// <summary>This Jellyfin film was opened from the library. The next start can bring it back also when its address was
    /// withdrawn while it played on.</summary>
    public void OpenedFilm(string stream) => Ask(new FilmOpened(stream));

    /// <summary>The queue in front only waits for its Jellyfin account and is parked, before <see cref="Cancel"/>: it stays
    /// on disk until <see cref="Restoring"/> shows it again.</summary>
    public void SetAside() => Ask(new SetQueueAside());

    /// <summary>The YouTube video that came back opens now, from true until the player has it. It may still fail, so
    /// <see cref="Cancel"/> meanwhile drops neither the queue nor its place.</summary>
    public void PageOpening(bool opens) => Ask(new PageOpens(opens));

    /// <summary>It plays. What is on disk was for it.</summary>
    public void PagePlaying() => Ask(new PagePlays());

    /// <summary>The queue that waits for its Jellyfin account must not come back.</summary>
    public void DiscardKept() => Ask(new DiscardKeptQueue());

    /// <summary>What to ask the Jellyfin account for. Empty when no entry of the queue waits for this one.</summary>
    /// <param name="profile">See <see cref="Jellyfin.JellyfinService.PlaylistProfile"/>.</param>
    /// <param name="earlier">The profiles the same sign-in had before: a new content policy changes them.</param>
    /// <param name="only">Ask for this entry alone.</param>
    public IReadOnlyList<PlaylistSource> JellyfinRows(
        Playlist queue, string? profile, IReadOnlyCollection<string> earlier, string? only = null)
    {
        try
        {
            return Ask(new AskQueueRows(Document(queue), profile, [.. earlier], only))?.Sources ?? [];
        }
        catch (ArgumentException)
        {
            return []; // a file name that is not valid Unicode was added
        }
    }

    /// <summary>The account gave these locations for the last <see cref="JellyfinRows"/>.</summary>
    /// <param name="queue">The queue in front as it is now.</param>
    /// <returns>Null when that changes nothing.</returns>
    public QueueRowsAnswer? Answered(IReadOnlyList<string> streams, Playlist queue)
    {
        try
        {
            return Ask(new AnswerQueueRows(Document(queue), streams)) is { Rows: { } rows } reply
                ? new QueueRowsAnswer(rows, reply.Start) : null;
        }
        catch (ArgumentException)
        {
            return null;
        }
    }

    /// <summary>This Jellyfin entry loads, or is in front and waits. Until it has loaded, the next start gets this
    /// place.</summary>
    public void Restoring(string row, double position) => Ask(new RestoreQueueRow(row, position));

    /// <summary>A new queue replaced the one in front, and one that nobody has seen. After a private session it replaces what
    /// was put away too. What such a session has chosen replaces neither.</summary>
    public void QueueOpened(bool privateSession)
    {
        (_withheld, _guest) = (privateSession, privateSession);
        if (privateSession || _private || _across)
            return;
        Ask(new QueueReplaces());
        if (!_holds)
            return;
        (_holds, PutAway) = (false, null);
        Ask(new LetQueueGo());
    }

    /// <summary>What opens now was chosen when <see cref="PrivateSwitches"/> was <paramref name="switches"/>. When the
    /// private session was switched since, it belongs to that session and replaces nothing.
    /// <see cref="OpenedSince"/> follows.</summary>
    /// <returns>Whether it was.</returns>
    internal bool OpensAcross(int switches) => _across = switches != PrivateSwitches;

    /// <summary>The queue that waits is put away, and nothing drops its document until <see cref="GiveBack"/>.</summary>
    /// <param name="waiting">Null when nothing waits, or when it was not shown yet.</param>
    internal void Hold(ParkedLane? waiting)
    {
        PutAway ??= waiting;
        _holds = true;
        Ask(new HoldQueue());
    }

    /// <summary>What was put away is shown again as it was.</summary>
    /// <param name="parked">Under a song, else in front.</param>
    internal void GiveBack(ParkedLane queue, bool parked)
    {
        (_holds, _across, PutAway) = (false, false, null);
        if (!parked)
            (_withheld, _guest) = (queue.Withheld, queue.Guest);
        Ask(new GiveQueueBack(queue.Source, queue.Position ?? 0, parked));
    }

    /// <summary>A parked queue is in front again.</summary>
    /// <param name="withheld">What <see cref="Withheld"/> is for it.</param>
    /// <param name="guest">What <see cref="Guest"/> is for it.</param>
    public void QueueReturned(bool withheld, bool guest = false) => (_withheld, _guest) = (withheld, guest);

    /// <summary>The queue in front was chosen when <see cref="PrivateSwitches"/> was <paramref name="switches"/> and
    /// had to be read first. When the private session was switched meanwhile, the queue stays private.</summary>
    public void OpenedSince(int switches)
    {
        _across = false;
        _withheld |= switches != PrivateSwitches;
        _guest |= switches != PrivateSwitches;
    }

    /// <summary>Only a displaced public queue needs the guest source retired before leaving private mode.</summary>
    public bool ReturnsLocal { get; private set; }

    /// <summary>A public Jellyfin queue is still playing across the switch.</summary>
    public bool HoldingJellyfin { get; private set; }

    /// <summary>Retire the account checkpoint and remove its live rows from the queues out of view.</summary>
    /// <returns>Whether the parked queue changed.</returns>
    public bool JellyfinSignedOut(
        MediaLanes lanes, Func<string, string> titleOf, Func<string, bool> isPrivate, Func<string, bool>? keeps = null)
    {
        HoldingJellyfin = false;
        Ask(new SignOutQueue());
        if (PutAway is { } away && SignedOutRows(away, keeps) is { Count: > 0 } putAwayRows)
        {
            if (away.Withdraw(putAwayRows, titleOf, isPrivate) is { } remaining)
                PutAway = remaining;
            else
                LetPutAwayGo();
        }
        if (lanes.Parked is not { } parked || SignedOutRows(parked, keeps) is not { Count: > 0 } parkedRows)
            return false;
        lanes.Withdraw(parkedRows, titleOf, isPrivate);
        return true;
    }

    private static HashSet<string> SignedOutRows(ParkedLane lane, Func<string, bool>? keeps) =>
        (lane.Queue?.Items ?? []).Append(lane.Source)
            .Where(row => Jellyfin.JellyfinPlayback.IsStream(row) && keeps?.Invoke(row) != true)
            .ToHashSet(StringComparer.Ordinal);

    /// <summary>Capture the public queue in memory while the video keeps playing.
    /// With resume enabled, the core can write a checkpoint in the background.</summary>
    /// <returns>True when the core captured the queue, even if the disk write is still pending.</returns>
    public bool HoldLocal(FrontQueue front, bool resume)
    {
        if (_private || _guest || _withheld || _across || PutAway is not null
            || front.Source is not { } path
            || (!Jellyfin.JellyfinPlayback.IsStream(path)
                && (front.Lane != MediaLane.Video || path.Contains("://", StringComparison.Ordinal)))
            || Document(front) is not { } queue)
            return false;
        double? position = front.Position is { } at && double.IsFinite(at) ? at : null;
        if (Ask(new HoldQueue(queue, position, resume))?.HeldLocal != true)
            return false;
        HoldingJellyfin = Jellyfin.JellyfinPlayback.IsStream(path);
        _publicReachedEnd = ReachedEnd;
        return true;
    }

    /// <summary>The private session was switched. What is in front was played in it, or is seen in it now.</summary>
    /// <param name="waiting">When it begins, a copy of the queue that only waits, in front or under a song. Nothing of it was
    /// played: it is put away whole.</param>
    public ResumedQueue? PrivateChanged(bool privateSession, ParkedLane? waiting = null)
    {
        PrivateSwitches++;
        if (privateSession)
            Hold(waiting);
        else
            HoldingJellyfin = false;
        (_private, _withheld, _guest) = (privateSession, true, true);
        var reply = Ask(new SetQueuePrivate(privateSession));
        if (privateSession || reply?.Queue is null)
            return null;
        (_holds, _across) = (false, false);
        return Restore(reply);
    }

    /// <summary>The viewer cleared History.</summary>
    public void HistoryCleared()
    {
        _withheld = true;
        DiscardKept();
        ContinuesLocal = false;
        HoldingJellyfin = false;
        Ask(new DiscardHeldQueue());
        ForgetPutAway(fromStart: true);
    }

    /// <summary>The file is in the Recycle Bin. A queue that is still being read, or that waits on disk, loses only its rows.
    /// The entry leaves History after this, and <see cref="HistoryRemoved"/> forgets no queue for it.
    /// <see cref="FilesLeft"/> follows.</summary>
    public void FileLeft(string path)
    {
        _left.Add(path);
        Ask(new FileLeftQueue(path));
    }

    /// <summary>History has removed the entry by now, or could not. What the viewer removes from it after this counts as
    /// ever.</summary>
    public void FilesLeft() => _left.Clear();

    private void ForgetPutAway(bool fromStart)
    {
        if (!_holds)
            return;
        Ask(new DiscardHeldWaitingQueue());
        if (PutAway is not { } away)
            return;
        PutAway = away.Copy(fromStart ? 0 : away.Position);
        PutAway.Withheld = true;
    }

    /// <summary>The viewer removed files from History. A queue that holds one of them, or may hold it, is not
    /// kept.</summary>
    /// <param name="queue">The queue in front, or null when it is not known yet.</param>
    public void HistoryRemoved(IReadOnlyCollection<string> paths, Playlist? queue)
    {
        var removed = paths.Where(path => !_left.Contains(path)).ToArray();
        if (removed.Length == 0)
            return; // FileLeft has done what a file in the Recycle Bin costs
        foreach (string path in removed.Where(path => !path.Contains("://", StringComparison.Ordinal)))
            Ask(new ForgetLocalQueueFile(path));
        bool held = MayHold(queue, removed);
        _withheld |= held;
        Ask(held ? new DiscardKeptQueue() : new DiscardUnreadQueue());
        if (MayHold(PutAway?.Queue, removed)) // one that was not shown yet may hold anything
            ForgetPutAway(fromStart: PutAway is { } away && removed.Contains(away.Source, StringComparer.OrdinalIgnoreCase));
    }

    internal static bool MayHold(Playlist? queue, IReadOnlyCollection<string> paths) =>
        queue is null || queue.Items.Any(item => paths.Contains(item, StringComparer.OrdinalIgnoreCase));

    /// <summary>The player closes: have the queue written for the next start, or see that nothing comes back. Nothing
    /// is written once <paramref name="limit"/> has passed.</summary>
    public void Quit(FrontQueue front, bool privateSession, bool resume, TimeSpan limit)
    {
        double? position = front.Position is { } seconds && double.IsFinite(seconds) ? seconds : null;
        QuitWithQueue Request(QueueDocument? queue) => new(
            queue, queue is not null && front.Source is not null, position, privateSession && !front.PutAway,
            resume, (uint)limit.TotalMilliseconds);
        try
        {
            Ask(Request(_withheld ? null : Document(front)));
        }
        catch (ArgumentException)
        {
            Ask(Request(null)); // a file name that is not valid Unicode cannot be written down
        }
    }

    /// <summary>Wait until the queue is written, at most until the limit given to <see cref="Quit"/>.</summary>
    public void Finish() => Ask(new FinishQueueResume());

    /// <summary>The next and previous playable row in play order, without moving the cursor.</summary>
    public (int? Next, int? Previous) PlayableSteps(Playlist? list)
    {
        if (list is not { Count: > 1, CurrentIndex: >= 0 })
            return default;
        // Only Jellyfin tickets need their original locations for this query. The queue keeps the actual paths,
        // including Windows file names that cannot cross the UTF-8 ABI, and opens the index the core returns.
        var queue = Document(list) with
        {
            Items = list.Items.Select(path => Jellyfin.JellyfinPlayback.IsStream(path) ? path : string.Empty).ToArray(),
        };
        var reply = Ask(new PlayableQueueSteps(queue));
        return (reply?.Next, reply?.Previous);
    }

    public void Dispose()
    {
        _handle?.Dispose();
        _handle = null;
        _unusable = true;
        Reading = false;
    }

    private static QueueDocument Document(Playlist list, bool autoAdvance = false, MediaLane lane = MediaLane.Video) =>
        new(list.Items, list.CurrentIndex, list.Repeat, autoAdvance, list.ShuffledOrder, lane);

    /// <summary>The queue around what plays. Null when that is not the current entry. When nothing plays, the core knows
    /// whether the current one waits.</summary>
    private static QueueDocument? Document(FrontQueue front)
    {
        if (front.Source is not { } source)
            return front.Playlist is { Current: not null } still ? Document(still, front.AutoAdvance, front.Lane) : null;
        if (!source.Contains("://", StringComparison.Ordinal))
            source = Path.GetFullPath(source); // as the entries of a playlist
        if (front.Playlist is not { } list)
            return new QueueDocument([source], 0, RepeatMode.Off, front.AutoAdvance, [], front.Lane);
        return string.Equals(list.Current, source, StringComparison.OrdinalIgnoreCase)
            ? Document(list, front.AutoAdvance, front.Lane)
            : null;
    }

    private QueueResumeReply? Ask(QueueResumeRequest request)
    {
        if (_unusable)
            return null;
        var json = CoreJson.Encode(request, QueueResumeJson.Default.QueueResumeRequest, nameof(request));
        try
        {
            string answer = _core?.Invoke(Encoding.UTF8.GetString(json, 0, json.Length - 1)) ?? Request(json);
            var reply = CoreJson.Decode(answer, QueueResumeJson.Default.QueueResumeReply);
            ReturnsLocal = reply.ReturnsLocal;
            Reading = reply.Reading;
            return reply;
        }
        catch (Exception e) when (e is OkpCoreException or DllNotFoundException or EntryPointNotFoundException)
        {
            // Missing, damaged, or older than these functions.
            _unusable = true;
            Reading = false;
            log($"queue resume: not available ({e.Message})");
            return null;
        }
    }

    private unsafe string Request(byte[] json)
    {
        OkpCore.EnsureLoaded();
        _handle ??= NativeMethods.okp_queue_resume_new();
        fixed (byte* text = json)
        {
            using var answer = NativeMethods.okp_queue_resume_request(_handle, text);
            return answer.Read();
        }
    }
}

internal sealed record QueueDocument(
    IReadOnlyList<string> Items, int Index, RepeatMode Repeat, bool AutoAdvance, IReadOnlyList<int> Order,
    MediaLane Lane = MediaLane.Video);

[JsonPolymorphic(TypeDiscriminatorPropertyName = "op")]
[JsonDerivedType(typeof(LaunchQueueResume), "launch")]
[JsonDerivedType(typeof(QueueResumeReady), "ready")]
[JsonDerivedType(typeof(TakeResumedQueue), "take")]
[JsonDerivedType(typeof(QueueLeaves), "leaves")]
[JsonDerivedType(typeof(QueueReplaces), "replaces")]
[JsonDerivedType(typeof(DiscardUnreadQueue), "discardUnread")]
[JsonDerivedType(typeof(LeaveUnreadQueue), "leaveUnread")]
[JsonDerivedType(typeof(FileLeftQueue), "fileLeft")]
[JsonDerivedType(typeof(ForgetLocalQueueFile), "forgetLocalFile")]
[JsonDerivedType(typeof(LocalQueuePlayed), "localPlayed")]
[JsonDerivedType(typeof(FilmOpened), "openedFilm")]
[JsonDerivedType(typeof(DiscardKeptQueue), "discardKept")]
[JsonDerivedType(typeof(SetQueueAside), "setAside")]
[JsonDerivedType(typeof(SetQueuePrivate), "setPrivate")]
[JsonDerivedType(typeof(HoldQueue), "hold")]
[JsonDerivedType(typeof(GiveQueueBack), "giveBack")]
[JsonDerivedType(typeof(LetQueueGo), "letGo")]
[JsonDerivedType(typeof(SignOutQueue), "signOut")]
[JsonDerivedType(typeof(DiscardHeldQueue), "discardHeld")]
[JsonDerivedType(typeof(DiscardHeldWaitingQueue), "discardHeldWaiting")]
[JsonDerivedType(typeof(PageOpens), "pageOpens")]
[JsonDerivedType(typeof(PagePlays), "pagePlays")]
[JsonDerivedType(typeof(RestoreQueueRow), "restoring")]
[JsonDerivedType(typeof(AskQueueRows), "rows")]
[JsonDerivedType(typeof(AnswerQueueRows), "answered")]
[JsonDerivedType(typeof(QuitWithQueue), "quit")]
[JsonDerivedType(typeof(FinishQueueResume), "finish")]
[JsonDerivedType(typeof(PlayableQueueSteps), "playableSteps")]
internal abstract record QueueResumeRequest;

internal sealed record LaunchQueueResume(string ConfigDir, bool Explicit, bool Private, bool Resume) : QueueResumeRequest;

internal sealed record QueueResumeReady : QueueResumeRequest;

internal sealed record TakeResumedQueue : QueueResumeRequest;

internal sealed record QueueLeaves : QueueResumeRequest;

internal sealed record QueueReplaces : QueueResumeRequest;

internal sealed record DiscardUnreadQueue : QueueResumeRequest;

internal sealed record LeaveUnreadQueue : QueueResumeRequest;

internal sealed record FileLeftQueue(string Path) : QueueResumeRequest;

internal sealed record ForgetLocalQueueFile(string Path) : QueueResumeRequest;

internal sealed record LocalQueuePlayed(string Row, double Position) : QueueResumeRequest;

internal sealed record FilmOpened(string Stream) : QueueResumeRequest;

internal sealed record DiscardKeptQueue : QueueResumeRequest;

internal sealed record SetQueueAside : QueueResumeRequest;

internal sealed record PageOpens(bool Opens) : QueueResumeRequest;

internal sealed record PagePlays : QueueResumeRequest;

internal sealed record SetQueuePrivate(bool Private) : QueueResumeRequest;

internal sealed record HoldQueue(QueueDocument? Queue = null, double? Position = null, bool Resume = false)
    : QueueResumeRequest;

internal sealed record GiveQueueBack(string Row, double Position, bool Parked) : QueueResumeRequest;

internal sealed record LetQueueGo : QueueResumeRequest;

internal sealed record SignOutQueue : QueueResumeRequest;

internal sealed record DiscardHeldQueue : QueueResumeRequest;

internal sealed record DiscardHeldWaitingQueue : QueueResumeRequest;

internal sealed record RestoreQueueRow(string Row, double Position) : QueueResumeRequest;

internal sealed record AskQueueRows(
    QueueDocument Queue, string? Profile, IReadOnlyList<string> Earlier, string? Only) : QueueResumeRequest;

internal sealed record AnswerQueueRows(QueueDocument Queue, IReadOnlyList<string> Streams) : QueueResumeRequest;

internal sealed record QuitWithQueue(
    QueueDocument? Queue, bool Playing, double? Position, bool Private, bool Resume, uint GraceMs) : QueueResumeRequest;

internal sealed record FinishQueueResume : QueueResumeRequest;

internal sealed record PlayableQueueSteps(QueueDocument Queue) : QueueResumeRequest;

/// <param name="Waits">The current entry of the queue opens nothing yet.</param>
/// <param name="Sources">What to ask the account for.</param>
/// <param name="Rows">What its answer changes.</param>
/// <param name="Start">Load the current entry at this second.</param>
/// <param name="WaitsForPlay">It is a YouTube video and waits for Play, not for an account.</param>
internal sealed record QueueResumeReply(
    QueueDocument? Queue, double Position, bool Reading, bool Waits = false,
    IReadOnlyList<PlaylistSource>? Sources = null, IReadOnlyList<QueueRowChange>? Rows = null, double? Start = null,
    bool WaitsForPlay = false, bool HeldLocal = false, bool ReturnsLocal = false, bool ContinuesLocal = false,
    int? Next = null, int? Previous = null);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    AllowOutOfOrderMetadataProperties = true, // the core sorts the fields of a source, so "kind" is not the first
    Converters =
    [
        typeof(StrictStringConverter),
        typeof(SnakeCaseEnumConverter<RepeatMode>),
        typeof(SnakeCaseEnumConverter<MediaLane>),
    ])]
[JsonSerializable(typeof(QueueResumeRequest))]
[JsonSerializable(typeof(QueueResumeReply))]
internal sealed partial class QueueResumeJson : JsonSerializerContext;
