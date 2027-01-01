using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Jellyfin;

/// <summary>What <see cref="JellyfinQueueReturn"/> needs to know of the player, and what it has the player do. On the
/// UI thread.</summary>
public interface IQueueReturnPlayer
{
    /// <summary>The queue in front.</summary>
    Playlist? Queue { get; }

    /// <summary>The queue that waits while the other lane plays.</summary>
    Playlist? ParkedQueue { get; }

    /// <summary>The same with its place.</summary>
    ParkedLane? Parked { get; }

    /// <summary>What was opened last, or the title that waits in front.</summary>
    string? Shown { get; }

    /// <summary>Something is loaded or loading.</summary>
    bool Active { get; }

    /// <summary>Seconds into what is loaded, or where it is about to start.</summary>
    double? Place { get; }

    /// <summary>What the viewer has made of the film that is loaded.</summary>
    FilmLeft? Left { get; }

    /// <summary>Changes when the viewer chooses something else: see <see cref="OpenTracker.Choice"/>.</summary>
    int Choice { get; }

    /// <summary>Open an entry of the queue at its <see cref="JellyfinPlayback.Start"/>.</summary>
    /// <param name="paused">It came back and waits for Play. Otherwise the viewer chose it.</param>
    /// <param name="keepPage">The queue or the account chose the moment, not a click. Whoever reads History stays
    /// there.</param>
    /// <param name="left">How the viewer has left it, or null.</param>
    /// <returns>False when it did not open.</returns>
    bool Load(JellyfinPlayback playback, bool paused, bool keepPage, FilmLeft? left);

    /// <summary>Open the YouTube video in front, which came back, with its queue.</summary>
    void PlayPage(string page, double position);

    /// <summary>What was chosen by hand in a private session goes on no more: see <see cref="FilmTracks.DropSession"/>.</summary>
    /// <returns>What does.</returns>
    HandTracks DropSession(HandTracks? before);

    /// <summary>The queue in front, whose title waits, as it would be parked.</summary>
    ParkedLane Waiting(WaitingTitle title);

    /// <summary>Show this queue again as it was before a private session: its title waits.</summary>
    /// <param name="parked">In place of the one under a song. Else in front, where nothing is open.</param>
    void PutBack(ParkedLane queue, bool parked);

    /// <summary>Close what is loaded and show this entry of the queue, which waits.</summary>
    void ShowWaiting(string row);

    /// <summary>The title in front has another location. Nothing loads.</summary>
    void Renamed(string row);

    /// <summary>The queue chose an entry when the one before had ended, and nobody can open it: go on with the next one,
    /// if there is one.</summary>
    void GoOn();

    /// <summary>The names in Up Next or <see cref="JellyfinQueueReturn.Front"/> changed.</summary>
    void Refresh();

    /// <summary>A short message for the viewer.</summary>
    void Say(string message);
}

/// <summary>A Jellyfin title or a YouTube video in front that came back and has not opened.</summary>
/// <param name="Position">Where it will start, in seconds.</param>
/// <param name="Reason">What it waits for, for the viewer. Empty for a YouTube video that nobody has tried to play.</param>
/// <param name="IsPage">It is a YouTube video, which waits for Play.</param>
public sealed record WaitingTitle(string Row, double Position, string Reason, bool IsPage = false)
{
    public override string ToString() => nameof(WaitingTitle);
}

/// <summary>What a click on a card of "Continue on Jellyfin" does.</summary>
public enum JellyfinCardClick
{
    /// <summary>Ask the server for the film.</summary>
    Open,

    /// <summary>It is loaded: show it where it is.</summary>
    Show,

    /// <summary>It is in front and has not opened: <see cref="JellyfinQueueReturn.Open"/> it, with its queue.</summary>
    Retry,

    /// <summary>It is parked: bring it back with its queue.</summary>
    BringBack,
}

/// <summary>
/// The Jellyfin titles of the queue that came back from the last start (#1476). They wait, visible in Up Next, until
/// their account is there; then the one in front loads paused where it was. Nothing waits for the server. When the account
/// or the content policy goes, its titles wait again. The rules are the shared core's (<c>okp_core::queue_handoff</c>),
/// behind <see cref="QueueResume"/>. A YouTube video in front (#1313) waits in the same way, for Play instead of an account.
/// Call it from the UI thread.
/// </summary>
/// <param name="service">The account. Not asked for before a title waits for it.</param>
/// <param name="canPlay">Whether the player can open an <c>okpjellyfin://</c> location.</param>
public sealed class JellyfinQueueReturn(
    Func<JellyfinService> service, QueueResume resume, JellyfinQueue titles, Func<bool> canPlay, Func<bool> isPrivate,
    IQueueReturnPlayer player)
{
    // As the session of the shared core names such rows.
    internal const string WaitingName = "Jellyfin title: needs its sign-in and server";
    internal const string GoneName = "Jellyfin item unavailable";

    internal const string Connecting = "Connecting to Jellyfin\u2026";
    internal const string SignIn = "Sign in to Jellyfin to go on where you stopped.";
    internal const string PrivateSession = "End the private session to open this Jellyfin title.";
    internal const string OtherAccount =
        "This title was played with another Jellyfin account or other library settings. Switch back to go on where you stopped.";
    internal const string Gone = "Jellyfin does not offer this title now. Your place is kept.";
    internal const string Ready = "Jellyfin is connected. Retry to open this title.";

    /// <summary>An entry the viewer asked for. Whatever they choose later wins.</summary>
    /// <param name="Automatic">The one before had ended, and the queue moved on by itself.</param>
    private sealed record Wish(string Row, bool KeepPage, bool Automatic);

    private readonly HashSet<string> _waiting = [];
    private readonly Dictionary<string, string> _opened = []; // locations of the account, and the rows they stand for
    private readonly HashSet<string> _profiles = [];          // those this sign-in had
    private readonly HashSet<string> _played = [];            // of the opened ones, also when they were unavailable at first
    private readonly HashSet<string> _refused = [];           // that wait, and could not open when they were asked for
    private int _refusedAt;  // the choice of then: once something else has opened, they are asked for again
    private bool _goesOn;    // the question is over, and the queue looks for the next entry
    private readonly Dictionary<string, double> _places = []; // of the titles that have been in front, but not at their end
    private readonly Dictionary<string, FilmLeft> _left = []; // of those that wait after they have played, until they play again
    private bool _signInWaits; // it is saved, and the server did not answer
    private readonly HashSet<string> _cleared = []; // rows that were loaded or parked when the history was cleared
    private ParkedLane? _startsOver; // it waited when the history was cleared
    private JellyfinService? _account;
    private string? _page;            // the YouTube video that came back and has not played
    private bool _pageOpens;
    private Playlist? _waited;        // the queue that was put away, as the player has it: the other one is a copy
    private QueueChanges? _since;     // the session, while both are there
    private bool _pageOfSession;      // it was started in a private session, which may be over
    private string _pageReason = "";  // why it did not, once it was tried
    private (string Row, double Position)? _lastPlayed; // where what is open was last
    private Wish? _wish;
    private string _reason = SignIn;
    private int _choice; // of the viewer when the title in front, or the wish, was theirs
    private int _turn; // an answer to an earlier question is void

    /// <summary>The last question to the account, for tests.</summary>
    internal Task Asking { get; private set; } = Task.CompletedTask;

    /// <summary>The title in front that has not opened, or null.</summary>
    public WaitingTitle? Front =>
        player.Shown is { } row && (Waits(row) || !player.Active) && PlaceOf(row) is { } place
            ? row == _page ? new WaitingTitle(row, place, _pageReason, IsPage: true)
                : new WaitingTitle(row, place, Waits(row) ? _reason : JellyfinPlaylist.IsUnavailable(row) ? Gone : Ready)
            : null;

    /// <summary>This YouTube video came back and waits for Play, here or parked.</summary>
    public bool IsPage(string? row) => row is not null && row == _page;

    /// <summary>The viewer opens this address. When it is the video that waits in front, its queue comes back with it.</summary>
    /// <param name="fromStart">They asked for its beginning.</param>
    /// <param name="inQueue">It is opened from Up Next, or because the entry before has ended. In a queue of a private session
    /// that is over, it is the next entry of that one.</param>
    /// <returns>Whether it is that one, and is opening.</returns>
    public bool PlaysPage(string address, bool fromStart = false, bool inQueue = false)
    {
        BringOver();
        // While something of a private session that is over is still open, its queue is put away. That may be this video, which
        // YouTube has not answered for yet, or another title that only waits.
        if (!resume.InPrivate && resume.PutAway is { } away && away.Source == address
            && (!inQueue || (!resume.Guest && Front is null && !LooksUpPage)))
            PutInFront(away);
        if (Front is not { IsPage: true } page || page.Row != address)
        {
            // An entry of the queue that plays on after a private session, as in Load.
            if (!resume.InPrivate && resume.PutAway is { } put && put.Source == address)
                player.DropSession(put.ByHand);
            return false;
        }
        PlayPage(page.Row, fromStart ? 0 : page.Position);
        return true;
    }

    /// <summary>It did not open. It stays in front with its queue and place, and nothing else starts.</summary>
    public void PageFailed(string address, string reason)
    {
        if (!IsPage(address))
            return;
        _pageReason = reason;
        player.Refresh();
    }

    private void PlayPage(string row, double position)
    {
        _choice = player.Choice;
        _pageOfSession = resume.InPrivate;
        resume.PageOpening(true);
        _pageOpens = true;
        try
        {
            player.PlayPage(row, position);
        }
        finally
        {
            _pageOpens = false;
            resume.PageOpening(false);
        }
        _places[row] = position;
        resume.Restoring(row, position); // a quit before it plays keeps it
    }

    /// <summary>A queue of the player has a location that opens again and again, a song's too. Listing the libraries again
    /// would withdraw it; see <see cref="JellyfinService.PlaylistInUse"/>.</summary>
    public bool InUse => Holds(service().OpensAgain);

    /// <summary>This entry opens nothing before its account is there.</summary>
    public bool Waits(string? row) => row is not null && _waiting.Contains(row);

    /// <summary>A restored row can wait for its account after an ordinary sign-out. The service raises
    /// SignedOut before Changed, so a row with a live location has not been renamed back yet.</summary>
    public bool KeepsOnSignOut(string row) => !isPrivate() && (Waits(row) || _opened.ContainsKey(row));

    /// <summary>This entry waits, or the server does not offer it: nothing of it was played.</summary>
    public bool Unplayed(string? row) =>
        Waits(row) || IsPage(row) || (row is not null && _opened.ContainsKey(row) && JellyfinPlaylist.IsUnavailable(row));

    /// <summary>The same for a parked queue, which knows it even when its title could open by now.</summary>
    public bool Unplayed(ParkedLane? parked) => parked is not null && (parked.NotOpened || Unplayed(parked.Source));

    /// <summary>The queue goes over this entry when it moves on by itself: nobody can open it now. One that nobody has
    /// asked for yet is asked for by <see cref="Open"/>.</summary>
    public bool CannotOpen(string row)
    {
        if (!Waits(row))
            return NotOffered(row);
        return isPrivate() || !canPlay() || (_account?.User is null && !_signInWaits) || Refused(row) || OfAnother(player.Queue, row)
            || (_goesOn && _account?.AwaitsServer == true); // it has been asked just now
    }

    private bool Refused(string row) => _refusedAt == player.Choice && _refused.Contains(row);

    private void Refuse(string row)
    {
        if (_refusedAt != player.Choice)
            _refused.Clear();
        _refusedAt = player.Choice;
        _refused.Add(row);
    }

    private void GoOn()
    {
        _goesOn = true;
        try { player.GoOn(); }
        finally { _goesOn = false; }
    }

    /// <summary>The server did not offer it, and no Retry has opened it since.</summary>
    private bool NotOffered(string row) => Unplayed(row) && !_played.Contains(row);

    /// <summary>This entry waits for another account than the one that is signed in.</summary>
    private bool OfAnother(Playlist? queue, string row) =>
        Waits(row) && queue is not null && !isPrivate() && _account is { User: not null, AwaitsServer: false } account // else nobody knows whose it is
        && (_goesOn || Asking.IsCompleted) // the core remembers the last question until its answer
        && resume.JellyfinRows(queue, account.PlaylistProfile, _profiles, row).Count == 0;

    /// <summary>What a click on the card of this film does. An entry of the queue that this account cannot open is no way
    /// to the film, which the server offers.</summary>
    public JellyfinCardClick ClickOn(JellyfinVideo film, ParkedLane? parked)
    {
        if (titles.Is(player.Shown, film))
        {
            if (Front is { } front)
                return Lost(player.Queue, front.Row) ? JellyfinCardClick.Open : JellyfinCardClick.Retry;
            if (player.Active)
                return JellyfinCardClick.Show;
        }
        return parked is not null && titles.Is(parked.Source, film) && !Lost(parked.Queue, parked.Source)
            ? JellyfinCardClick.BringBack : JellyfinCardClick.Open;

        bool Lost(Playlist? queue, string row) => Waits(row) ? OfAnother(queue, row) : NotOffered(row);
    }

    /// <summary>Whether <see cref="Open"/> is the way to open this entry: it came back from the last start.</summary>
    public bool Knows(string row) => Waits(row) || IsPage(row) || _opened.ContainsKey(row);

    /// <summary>The queue is in front. Call it before Up Next shows it, and once the player has everything else.</summary>
    public void CameBack(ResumedQueue queue)
    {
        if (queue is { WaitsForPlay: true, Playlist.Current: { } page })
            (_page, _pageReason, _places[page]) = (page, "", queue.Position);
        var rows = queue.Playlist.Items.Where(JellyfinPlayback.IsStream).ToList();
        if (rows.Count == 0)
            return;
        foreach (string row in rows)
        {
            _waiting.Add(row);
            Name(row, WaitingName);
        }
        if (queue is { Waits: true, Playlist.Current: { } current })
            _places[current] = queue.Position; // the core knows it already
        _choice = player.Choice;
        Ask();
    }

    /// <summary>A parked title that waits is in front again.</summary>
    /// <param name="left">As it was when it was parked.</param>
    public void Returned(string row, double position, FilmLeft? left = null)
    {
        _places[row] = position;
        if (left is not null)
            _left[row] = left;
        InFront();
        resume.Restoring(row, position);
        if (AnyWaits())
            Ask();
    }

    /// <summary>How the viewer has left the title that waits, or null.</summary>
    public FilmLeft? LeftOf(string row) => _left.GetValueOrDefault(row);

    /// <summary>What was parked is in front again, as the viewer chose.</summary>
    /// <param name="parked">What it was, when it has opened.</param>
    public void InFront(ParkedLane? parked = null)
    {
        (_choice, _wish) = (player.Choice, null);
        if (parked is { NotOpened: true })
            EndAside(parked.Source, parked.Position ?? 0); // it has had its turn: closing it leaves nothing on disk
    }

    /// <summary>The viewer has chosen something that has to be found or read first. A queue that is still being read does
    /// not come back. One that waits stays, here and on disk: the choice may come to nothing. When something opens,
    /// <see cref="Leave"/> follows.</summary>
    public void Choosing()
    {
        if (resume.Reading)
            resume.LeaveUnread();
    }

    /// <summary>Something else opens now, or the queue in front is closed. Call it before
    /// <see cref="IQueueReturnPlayer.Shown"/> changes.</summary>
    /// <param name="parks">It opens in the other lane. A title that waits is parked then, and stays on disk.</param>
    public void Leave(bool parks)
    {
        KeepLook();
        if (Front is { } front)
        {
            if (parks)
                resume.SetAside();
            else
                EndAside(front.Row, front.Position); // for a song that did not open
        }
        if (!parks)
            _left.Clear(); // from here on what the viewer chooses counts. A parked queue has its own.
        resume.Cancel();
        _lastPlayed = null;
        if (!parks && !_pageOpens && IsPage(player.Shown))
            DropPage(); // one that is parked stays
    }

    /// <summary>The Jellyfin film of the queue that is put away was opened again after the private session: it comes back as
    /// the viewer leaves it now, as it does at its new place. In a session it cannot open.</summary>
    private void KeepLook()
    {
        if (!resume.InPrivate && player.Active && player.Shown is { } shown && _opened.ContainsKey(shown)
            && resume.PutAway is { } away && RowOf(away.Source) == RowOf(shown) && player.Left is { Look: not null } left)
            away.LooksLike(left);
    }

    /// <summary>This one was parked, and something else took its place.</summary>
    public void Replaced(ParkedLane? parked)
    {
        if (parked is null || !Unplayed(parked))
            return;
        EndAside(parked.Source, parked.Position ?? 0);
        resume.Cancel();
        if (IsPage(parked.Source))
            DropPage();
    }

    private void DropPage()
    {
        _places.Remove(_page!);
        _page = null;
    }

    /// <summary>The core sees a title that is set aside in front again by the row it came back as.</summary>
    private void EndAside(string row, double position) => resume.Restoring(_opened.GetValueOrDefault(row, row), position);

    /// <summary>The viewer cleared History, and with it the places in films. Up Next forgets them, and a title that waits
    /// starts at its beginning. What is loaded stays where it is on screen.</summary>
    /// <returns>The films that are loaded or parked: the player goes on with them where they are.</returns>
    public string[] HistoryCleared(ParkedLane? parked)
    {
        var front = Front;
        string? loaded = front is null && player.Active ? player.Shown : null;
        double? at = loaded is null ? null : PlaceOf(loaded);
        _places.Clear();
        _lastPlayed = null;
        if (front is not null)
        {
            StartsOver(front.Row);
        }
        else if (IsPage(loaded))
        {
            StartsOver(loaded!); // it is still looked up
        }
        else if (at is { } place)
        {
            _places[loaded!] = place;
        }
        bool waits = Unplayed(parked);
        if (waits)
            _startsOver = parked;
        string[] films = [.. new[] { loaded, waits ? null : parked?.Source }.OfType<string>().Where(JellyfinPlayback.IsStream)];
        // The place they have on screen serves to bring them back, and not when they are opened anew.
        _cleared.UnionWith(films.Where(_opened.ContainsKey).Select(film => _opened[film]));
        player.Refresh();
        return films;
    }

    private void StartsOver(string row)
    {
        _places[row] = 0;
        resume.Restoring(row, 0);
    }

    /// <summary>Where a parked entry goes on.</summary>
    public double? PlaceOf(ParkedLane parked) => ReferenceEquals(_startsOver, parked) ? 0 : parked.Position;

    /// <summary>The viewer removed files from History. A queue that holds one of them is not kept, also when it is
    /// parked.</summary>
    public void HistoryRemoved(IReadOnlyCollection<string> paths, ParkedLane? parked)
    {
        BringOver(); // it may hold them only since the session
        resume.HistoryRemoved(paths, player.Queue);
        if (_page is { } page && paths.Contains(page, StringComparer.OrdinalIgnoreCase))
        {
            // It has not come to its place, so it starts at its beginning.
            if (parked?.Source == page)
                _startsOver = parked;
            else
                StartsOver(page);
            player.Refresh();
        }
        if (parked is not null && Unplayed(parked) && QueueResume.MayHold(parked.Queue, paths))
            resume.DiscardKept();
    }

    /// <summary>The viewer, or the queue, wants to open an entry this <see cref="Knows"/>. What plays goes on until its
    /// account has answered.</summary>
    /// <param name="keepPage">The queue chose it.</param>
    /// <param name="automatic">It did so because the entry before had ended.</param>
    public void Open(string row, bool keepPage = false, bool automatic = false)
    {
        if (IsPage(row))
        {
            PlayPage(row, PlaceOf(row) ?? 0);
            return;
        }
        if (!Waits(row) && _account?.OpensAgain(row) != true)
        {
            row = _opened.GetValueOrDefault(row, row);
            WaitAgain();
        }
        if (Waits(row))
        {
            (_wish, _choice) = (new Wish(row, keepPage, automatic), player.Choice);
            Ask();
        }
        else if (_opened.ContainsKey(row))
        {
            Load(row, PlaceOf(row) ?? 0, paused: row == player.Shown, keepPage);
        }
    }

    /// <summary>The playhead of what is open. Cheap enough to call for every frame. When its source breaks off, Retry goes
    /// on from here.</summary>
    /// <param name="position">0 says nothing: the player goes back there for the next file while this one is still
    /// <see cref="IQueueReturnPlayer.Shown"/>.</param>
    /// <param name="keepsPlace">False for a live broadcast and the like: the place means nothing later.</param>
    public void Plays(double position, double duration, bool keepsPlace = true)
    {
        if (!(position > 0) || !double.IsFinite(position) || player.Shown is not { } row)
            return;
        if (IsPage(row) && player.Active)
        {
            _page = null; // from here on its queue is one like any other
            _lastPlayed = (row, PlaceOf(row) ?? 0);
            _places.Remove(row);
            resume.PagePlaying();
        }
        if (player.Active)
            FollowFront(); // the queue may have come to it only now
        if (keepsPlace && player.Active)
        {
            _lastPlayed = (row, duration > 0 && position >= duration - 1 ? 0 : position);
            // Started in a private session and watched on after it: its queue comes back there.
            if (!resume.InPrivate && resume.PutAway is { } away && RowOf(away.Source) == RowOf(row))
                away.MoveTo(_lastPlayed.Value.Position);
        }
        if (!_opened.ContainsKey(row))
            return;
        if (player.Active)
            _left.Remove(row);
        _played.Add(row);
        if (duration > 0 && position >= duration - 1)
            _places.Remove(row);
        else
            _places[row] = position;
    }

    /// <summary>The private session was switched. In it nothing comes back and nothing is kept; what waits still waits
    /// after it.</summary>
    public ResumedQueue? PrivateChanged(bool privateSession)
    {
        if (privateSession)
            KeepLook(); // while it is still the location that plays
        // The new policy ends every location. A title that plays from one closes now, at the place it has now: the server
        // may take its time, and what is watched meanwhile is private.
        if (privateSession && !resume.HoldingJellyfin && (Front is not null || (player.Shown is { } open && _opened.ContainsKey(open))))
            WaitAgain(all: true);
        if (privateSession)
            BringOver(); // what this session does is not brought over
        Follow(null);
        if (resume.PrivateChanged(privateSession, privateSession ? WhatWaits() : null) is { } local)
            return local;
        SettlePutAway();
        if (!privateSession && resume.PutAway is not null)
        {
            Follow(_waited);
            FollowFront();
        }
        if (!AnyWaits())
            return null; // when a title that is open loses its location, the account says so
        if (privateSession)
        {
            _turn++;
            Say(PrivateSession);
        }
        else if (Account().User is null) // else the account applies its policy first, and its event asks
        {
            Ask();
        }
        return null;
    }

    /// <summary>A copy of the queue whose title has not opened, in front or under a song.</summary>
    private ParkedLane? WhatWaits()
    {
        if (resume.PutAway is null)
            _waited = Front is not null || LooksUpPage ? player.Queue : player.ParkedQueue;
        var front = Front ?? (LooksUpPage ? new WaitingTitle(_page!, PlaceOf(_page!) ?? 0, "", IsPage: true) : null);
        if (front is not null)
            return player.Waiting(front).Copy(front.Position);
        return player.Parked is { } parked && Unplayed(parked) ? parked.Copy(PlaceOf(parked)) : null;
    }

    /// <summary>The video that waited was started, and YouTube has not answered yet.</summary>
    private bool LooksUpPage => player.Active && IsPage(player.Shown);

    /// <summary>What was open is closed, did not open, or was replaced. Once nothing of a private session that is over is
    /// open, the queue that waited before it is back.</summary>
    public void Settle()
    {
        if (SettlePutAway() && AnyWaits())
            Ask();
    }

    /// <summary>What opens now was chosen when <see cref="QueueResume.PrivateSwitches"/> was <paramref name="switches"/>.
    /// Chosen in a private session that is over, it costs no queue that waits. Call it before it opens, and
    /// <see cref="QueueResume.OpenedSince"/> once it has.</summary>
    public void OpensAcross(int switches)
    {
        if (resume.OpensAcross(switches) && !resume.InPrivate && resume.PutAway is null)
        {
            resume.Hold(WhatWaits());
            if (resume.PutAway is not null) // the queue may go on with what was chosen, and the viewer with the queue
                Follow(_waited);
        }
    }

    /// <summary>What the viewer has done to the queue since the private session holds for the one from before it too, of which
    /// this one is a copy.</summary>
    private void BringOver()
    {
        if (_since is not { } since || resume.PutAway is not { Queue: { } kept } away)
            return;
        Playlist? changed = since.Onto(kept, out bool tookOut);
        if (tookOut)
        {
            Follow(null);
            if (since.Live == _waited) // else the viewer took it out of another queue, and has not seen this one there
                resume.LetPutAwayGo();
        }
        if (changed is null)
            return;
        resume.Changed(away.With(changed));
        Follow(since.Live);
    }

    /// <summary>What waited before the session may play in a queue of its own by now: it was closed and opened again in the
    /// session. Then the viewer sees that one, and what they do from now on is done to it.</summary>
    private void FollowFront()
    {
        if (resume.InPrivate || resume.PutAway is not { } away || player.Queue is not { Current: { } current } front
            || front == _since?.Live || player.Shown is not { } shown
            || RowOf(shown) != RowOf(away.Source) || RowOf(current) != RowOf(shown))
            return;
        BringOver();
        if (resume.PutAway is not null)
            Follow(front);
    }

    /// <summary>Remember what the viewer does to this queue from now on, and to no other. An ordinary one, or one in a private
    /// session, has nobody to tell.</summary>
    private void Follow(Playlist? queue)
    {
        _since?.Stop();
        _since = queue is null ? null : new QueueChanges(queue, RowOf);
    }

    /// <summary>A file is gone, also from the queue that is put away or was not shown yet.</summary>
    public void RemoveMedia(string path)
    {
        BringOver(); // else it would come there afterwards, as something new
        resume.FileLeft(path);
        resume.PutAway?.Queue?.RemoveMedia(path);
        Settle();
    }

    /// <summary>Retire the account's queues when the service signs out, before it asks the server to log out.</summary>
    public void SignedOut(
        MediaLanes lanes, Func<string, string> titleOf, Func<string, bool> isFromPrivate,
        Action<string> wait, Action close)
    {
        bool parked = resume.JellyfinSignedOut(lanes, titleOf, isFromPrivate, KeepsOnSignOut);
        string? shown = player.Shown;
        bool retiring = shown is not null && JellyfinPlayback.IsStream(shown)
            && (player.Active || !KeepsOnSignOut(shown));

        var gone = (player.Queue?.Items ?? []).Where(row =>
            JellyfinPlayback.IsStream(row) && (retiring || !KeepsOnSignOut(row))).ToHashSet(StringComparer.Ordinal);
        if (retiring)
            gone.Add(shown!);
        if (gone.Count == 0)
        {
            if (parked)
                player.Refresh();
            return;
        }

        var (then, next) = RefusedSongs.TakeOut(player.Queue, gone, shown, plays: false, autoAdvance: false);
        switch (then)
        {
            case AfterRefusal.Waits:
                wait(next!);
                break;
            case AfterRefusal.Closes:
                close();
                Settle();
                break;
        }
        player.Refresh();
    }

    /// <summary>The server does not give these songs any more.</summary>
    public void Withdraw(IReadOnlySet<string> songs) => resume.PutAway?.Queue?.Withdraw(songs);

    /// <summary>The queue that a private session has put away is shown again, once nothing of the session is open. What the
    /// session added to it is gone, and what the viewer has changed since is there.</summary>
    /// <returns>Whether another queue than before is shown.</returns>
    private bool SettlePutAway()
    {
        BringOver();
        if (resume.InPrivate || resume.PutAway is not { } away)
            return false;
        if (LooksUpPage && _pageOfSession)
            return false; // it goes on as what it is, something of the session
        bool waits = Front is not null || LooksUpPage;
        double place = away.Position ?? 0;
        if (waits && player.Queue is { } now && away.Queue is { } before && now.Items.SequenceEqual(before.Items)
            && now.CurrentIndex == before.CurrentIndex && now.Repeat == before.Repeat
            && now.ShuffledOrder.SequenceEqual(before.ShuffledOrder) && (PlaceOf(player.Shown!) ?? 0) == place)
        {
            GiveBack(away, parked: false); // nothing of it was played or changed
            if (_pageReason.Length > 0 && !LooksUpPage)
            {
                _pageReason = ""; // it may be about the private session
                player.Refresh();
            }
            return false;
        }
        if (!waits && player.Parked is { } parked && Unplayed(parked) && parked.Source == away.Source)
        {
            PutUnderASong(away);
            return true;
        }
        if (player.Active)
            return false; // something of the session
        PutInFront(away);
        return true;
    }

    private void PutUnderASong(ParkedLane away)
    {
        WaitsAgain(away);
        _left.Clear(); // of the queue that is replaced
        GiveBack(away, parked: true);
        player.PutBack(away, parked: true);
        player.Refresh();
    }

    private void PutInFront(ParkedLane away)
    {
        WaitsAgain(away);
        _places[away.Source] = away.Position ?? 0;
        _left.Clear(); // of the queue that is replaced
        if (away.Look is not null || away.ByHand is not null)
            _left[away.Source] = new(away.Look, away.ByHand);
        (_choice, _wish) = (player.Choice, null);
        GiveBack(away, parked: false);
        player.PutBack(away, parked: false);
    }

    private void GiveBack(ParkedLane away, bool parked)
    {
        Follow(null);
        resume.GiveBack(away, parked);
        if (!away.Guest) // else it is of an earlier session
            titles.History?.OnlyWaited(away.Source);
    }

    private void WaitsAgain(ParkedLane away)
    {
        if (YouTubeLink.Classify(away.Source, out _) == YouTubeLinkKind.Video)
            (_page, _pageReason) = (away.Source, "");
        // Its titles may have had their locations from the account in another copy of the queue, and need new ones here.
        foreach (string row in (away.Queue?.Items ?? []).Where(_opened.ContainsValue))
        {
            _waiting.Add(row);
            Name(row, WaitingName, titles.Find(row)?.SavedItem);
        }
    }

    /// <summary>A new queue replaced the one in front, which is of <paramref name="lane"/> now. A song replaces no film: after a
    /// private session it plays over the queue that was put away, as it would without the session.</summary>
    /// <param name="returning">What was parked and is brought back, or null. It replaces nothing: that was settled when it was
    /// opened, perhaps in a private session. Its queue may be new, when its folder was not listed by then.</param>
    public void QueueOpened(MediaLane lane, ParkedLane? returning = null)
    {
        if (returning is not null)
            return;
        BringOver();
        if (!resume.InPrivate && !resume.Across && resume.PutAway is { } away && away.Lane != lane)
            PutUnderASong(away);
        resume.QueueOpened(resume.InPrivate);
        if (resume.PutAway is null)
            Follow(null);
        else
            FollowFront();
    }

    /// <summary>The viewer chose what is in front once more, on Home, in History or in a list. After a private session its
    /// queue is one like any other then when it holds nothing else, as on Linux, or only the folder of the file, which opening
    /// the file would list again. A longer one may hold more of the session: it stays private, and the next start does not
    /// bring it back. When what is in front had waited with its queue before the session, that one stays put away, unless it is
    /// the queue in front, also when the viewer has taken everything else out of it, or has changed it since the session in any
    /// other way. How the session has shuffled or repeated it does not stay: then it plays as the one from before, with what the
    /// viewer has set since.</summary>
    /// <param name="lane">The one in front.</param>
    /// <returns>Whether the queue is one like any other.</returns>
    public bool ChosenAnew(MediaLane lane)
    {
        if (resume.InPrivate || resume.Across)
            return false;
        BringOver(); // what the viewer has done since the session makes no other queue of it, and what the session did does
        if (player.Active && resume.PutAway is { } before && before.Lane == lane
            && player.Shown is { } shown && RowOf(before.Source) == RowOf(shown))
        {
            bool same = IsInFront(before), alone = player.Queue is { Count: 1 };
            if (!same && !alone)
                return false;
            _pageOfSession = false;
            player.Queue?.PlayLike(before.Queue?.Repeat ?? before.Repeat, before.Queue?.Shuffle ?? before.Shuffle, before.Queue);
            if (same) // else the session has taken the others out, and they come back once this one is closed
            {
                Follow(null);
                resume.GiveBack(before, parked: false);
                if (!IsPage(before.Source)) // else YouTube has not answered, and it may still fail
                    resume.PagePlaying();
            }
            if (alone)
                resume.QueueReturned(withheld: false);
            if (resume.Guest)
                return false;
            player.DropSession(before.ByHand);
            return true;
        }
        // It is null while the folder is still being listed.
        if (player.Queue is not { Count: 1 } && !(resume.Guest && player.Queue is null or { OfFolder: true }))
            return false;
        if (Unplayed(player.Shown) || resume.PutAway is { } away && away.Lane != lane)
            resume.QueueReturned(withheld: false); // what is on disk or put away stays
        else
            resume.QueueOpened(privateSession: false);
        if (resume.PutAway is null)
            Follow(null);
        player.DropSession(null);
        return true;
    }

    /// <summary>What is parked, as it is to open when the viewer chooses it outside of a private session. The one that waited
    /// before the session has what it had then.</summary>
    public ParkedLane AsBefore(ParkedLane parked) =>
        !resume.InPrivate && resume.PutAway is { } away && RowOf(away.Source) == RowOf(parked.Source)
            ? parked.LeftLike(new(away.Look, away.ByHand)) : parked;

    /// <summary>The queue in front has the entries of this one, in the same order. A title may have a location by now.</summary>
    private bool IsInFront(ParkedLane before) =>
        (player.Queue?.Items ?? [player.Shown!]).Select(RowOf).SequenceEqual((before.Queue?.Items ?? [before.Source]).Select(RowOf));

    private string RowOf(string entry) => _opened.GetValueOrDefault(entry, entry);

    /// <summary>The player closes. Nothing opens any more.</summary>
    /// <param name="remembered">The place in History of the parked entry, when it had still to go there.</param>
    /// <param name="startsAt">Where a YouTube video in front was to start; see <see cref="ResumePlace.ForNextStart"/>.</param>
    /// <param name="kept">A further place that History holds on to for it.</param>
    /// <returns>The queue to keep for the next start in place of the one in front: its title has not opened yet, also when a
    /// song plays over it, or what plays is an album of the server, which cannot be kept. Null when the one in front is to
    /// be kept as usual.</returns>
    public FrontQueue? Close(ParkedLane? parked, MediaLane lane, bool autoAdvance, double? remembered = null,
        double? startsAt = null, double? kept = null)
    {
        _turn++;
        if (_account is { } account)
            account.Changed -= OnAccountChanged;
        BringOver();
        if (resume.PutAway is { } away)
        {
            // The private session is on, or something of it is still open. This queue is from before.
            resume.GiveBack(away, parked: false);
            return new FrontQueue(away.Queue, null, null, autoAdvance, away.Lane, PutAway: true);
        }
        bool unplayed = Unplayed(parked);
        if (parked is { Withheld: false } && (unplayed || player.Queue?.Items.Any(JellyfinPlayback.IsSong) == true))
        {
            bool watched = parked.Ended && YouTubeLink.Classify(parked.Source, out _) == YouTubeLinkKind.Video;
            double place = watched ? 0 : parked.Position ?? remembered ?? 0;
            resume.QueueReturned(withheld: false);
            if (unplayed)
                resume.Restoring(parked.Source, place);
            return new FrontQueue(
                parked.Queue, unplayed ? null : parked.Source, unplayed ? null : place, autoAdvance, parked.Lane);
        }
        if (Front is not { } front)
        {
            // It may still be loading or have failed, and a title the server did not offer has no other place.
            if (player.Shown is { } open && (PlaceOf(open) ?? FailedAt(open, startsAt, kept)) is { } last)
                resume.Restoring(open, last);
            return null;
        }
        resume.Restoring(front.Row, front.Position); // something may have been chosen that then did not open
        return new FrontQueue(player.Queue, null, null, autoAdvance, lane);
    }

    // ---- the account ----

    private JellyfinService Account()
    {
        if (_account is null)
        {
            _account = service();
            _account.Changed += OnAccountChanged;
        }
        return _account;
    }

    /// <summary>It signed in, applied another policy, or is gone. Locations from before are void.</summary>
    private void OnAccountChanged()
    {
        var account = Account();
        if (account.User is null)
            _profiles.Clear();
        _refused.Clear();
        _signInWaits = false;
        WaitAgain();
        if (!AnyWaits())
            return;
        if (account.User is null && !isPrivate())
        {
            _turn++;
            Say(SignIn);
        }
        else
        {
            Ask();
        }
    }

    /// <summary>Titles whose location is void wait for their account again, and keep their places.</summary>
    /// <param name="all">Every location is about to be.</param>
    private void WaitAgain(bool all = false)
    {
        // The same title may stand in the queue twice: then both have one row.
        var ofPrivate = _opened.Where(opened => titles.History?.IsFromPrivate(opened.Key) == true)
            .Select(opened => opened.Value).ToHashSet();
        foreach (var (stream, row) in _opened.ToArray())
        {
            if (!all && _account?.OpensAgain(stream) == true)
                continue;
            _opened.Remove(stream);
            _played.Remove(stream);
            _waiting.Add(row);
            Name(row, WaitingName, titles.Find(stream)?.SavedItem);
            bool shown = player.Shown == stream;
            double? known = PlaceOf(stream);
            _places.Remove(stream);
            player.Queue?.Rename(stream, row);
            player.ParkedQueue?.Rename(stream, row);
            resume.PutAway?.Queue?.Rename(stream, row);
            _waited?.Rename(stream, row); // unless it is one of these
            titles.History?.Renamed(stream, row, ofPrivate.Contains(row));
            if (_left.Remove(stream, out FilmLeft? kept))
                _left[row] = kept; // it did not load
            if (shown)
            {
                double place = (player.Active ? player.Place : null) ?? known ?? 0;
                _places[row] = place;
                if (player.Active && player.Left is { } left)
                    _left[row] = left;
                resume.Restoring(row, place);
                player.ShowWaiting(row);
            }
            else if (known is { } place)
            {
                _places[row] = place;
            }
        }
    }

    private void Ask()
    {
        Task before = Asking, asking = AskAsync();
        // The account may answer before this returns, and its event has asked again by then.
        Asking = Asking == before ? asking : Task.WhenAll(Asking, asking);
    }

    private async Task AskAsync()
    {
        int turn = ++_turn;
        if (isPrivate())
        {
            Say(PrivateSession);
            return;
        }
        if (Undisturbed && Front is { } front)
            resume.Restoring(front.Row, front.Position); // it is what loads, unless something else is chosen from now on
        Say(Connecting);
        try
        {
            var account = Account();
            if (account.User is null)
            {
                await account.RestoreAsync(); // its event asks again
                if (turn == _turn && account.User is null)
                    Say(SignIn);
                return;
            }
            if (!canPlay())
            {
                Say(JellyfinBrowser.PlaybackUnavailable);
                return;
            }
            if (account.AwaitsServer)
            {
                await account.AskServerAsync(); // its event asks again
                return;
            }
            if (account.PlaylistProfile is { } profile)
                _profiles.Add(profile);
            Identify(account, player.ParkedQueue);
            if (player.Queue is not { } queue)
                return;
            Identify(account, queue);
            if (await PrepareAsync(account, queue, turn) is not var (given, items))
                return;
            var names = await NamesAsync(account, given);
            if (!StillWanted(queue, turn))
                return;
            await account.ActivatePlaylistAsync(given);
            if (StillWanted(queue, turn))
                Answer(queue, given, names, items);
        }
        catch (JellyfinException e) when (turn == _turn)
        {
            _signInWaits = _account?.User is null && e.Kind == JellyfinFailureKind.Failed;
            bool goesOn = WantedWish() is { Automatic: true } wish
                && (_signInWaits || _account?.AwaitsServer == true || Refused(wish.Row));
            Say(e.Kind == JellyfinFailureKind.Expired ? SignIn : $"{e.Message} Your place is kept. Retry later.");
            if (goesOn)
            {
                // The server is away for the others too. The next end of a file asks it again.
                (bool waits, _signInWaits) = (_signInWaits, false);
                GoOn();
                _signInWaits = waits;
            }
        }
        catch (JellyfinException)
        {
            // A newer question has its own answer.
        }
        catch (OperationCanceledException)
        {
            if (turn == _turn) // else the account has changed, and its event asked again
                Say(isPrivate() ? PrivateSession : SignIn);
        }
    }

    /// <summary>Remember which film of this account waits in a queue, for its card on Home.</summary>
    private void Identify(JellyfinService account, Playlist? queue)
    {
        if (queue?.Current is { } row && Waits(row)
            && resume.JellyfinRows(queue, account.PlaylistProfile, _profiles, row) is [PlaylistSource.Jellyfin title])
            Name(row, WaitingName, title.Item);
    }

    /// <returns>The locations, and which titles they are. Null when there is nothing to open, which has been said, or when
    /// nobody wants it any more.</returns>
    private async Task<(JellyfinPlaylist Given, IReadOnlyList<PlaylistSource> Items)?> PrepareAsync(
        JellyfinService account, Playlist queue, int turn)
    {
        var sources = resume.JellyfinRows(queue, account.PlaylistProfile, _profiles);
        if (sources.Count == 0)
        {
            Say(OtherAccount);
            return null;
        }
        if (!Undisturbed)
        {
            // What the viewer has chosen may still be opening, perhaps from the same account, which prepares one queue
            // at a time.
            Say(Ready);
            return null;
        }
        JellyfinPlaylist given;
        try
        {
            given = await account.PreparePlaylistAsync(sources);
        }
        catch (JellyfinException e) when (sources.Count == 1 && turn == _turn
            && e.Kind is JellyfinFailureKind.Failed or JellyfinFailureKind.AccessDenied)
        {
            if (WantedWish() is { } asked) // else the server may only have been away for a moment
                Refuse(asked.Row);
            throw;
        }
        catch (JellyfinException e) when (sources.Count > 1 && StillWanted(queue, turn)
            && e.Kind is JellyfinFailureKind.Failed or JellyfinFailureKind.AccessDenied)
        {
            if (!Undisturbed)
            {
                Say(Ready);
                return null;
            }
            // One title that this account may not see refuses them all.
            string? only = WantedWish()?.Row ?? queue.Current;
            var one = resume.JellyfinRows(queue, account.PlaylistProfile, _profiles, only);
            if (one.Count == 0)
                throw;
            try
            {
                given = await account.PreparePlaylistAsync(sources = one);
            }
            catch (JellyfinException refused) when (turn == _turn && only is not null
                && refused.Kind is JellyfinFailureKind.Failed or JellyfinFailureKind.AccessDenied)
            {
                Refuse(only);
                throw;
            }
        }
        return StillWanted(queue, turn) ? (given, sources) : null;
    }

    /// <summary>The queue is still in front, and the locations that would go do not play.</summary>
    private bool StillWanted(Playlist queue, int turn) =>
        turn == _turn && ReferenceEquals(player.Queue, queue)
        && (WantedWish() is not null || player.Shown is not { } open || !_opened.ContainsKey(open));

    /// <summary>What the titles are called. Only an account that may see them is told.</summary>
    private static async Task<Dictionary<string, string>> NamesAsync(JellyfinService account, JellyfinPlaylist given)
    {
        var names = given.Streams.Where(JellyfinPlaylist.IsUnavailable).ToDictionary(stream => stream, _ => GoneName);
        var offered = given.Streams.Where(stream => !JellyfinPlaylist.IsUnavailable(stream)).ToList();
        if (offered.Count == 0)
            return names;
        try
        {
            var entries = await account.CapturePlaylistAsync(offered);
            for (int i = 0; i < offered.Count; i++)
            {
                if (entries[i] is { } entry)
                    names[offered[i]] = entry.Label;
            }
        }
        catch (JellyfinException e) when (e.Kind != JellyfinFailureKind.Expired)
        {
            // They play without a name.
        }
        return names;
    }

    private void Answer(
        Playlist queue, JellyfinPlaylist given, Dictionary<string, string> names, IReadOnlyList<PlaylistSource> items)
    {
        if (resume.Answered(given.Streams, queue) is not { } answer)
            return;
        var itemOf = given.Streams.Zip(items).ToDictionary(
            pair => pair.First, pair => (pair.Second as PlaylistSource.Jellyfin)?.Item);
        var wish = WantedWish();
        string? shown = player.Shown, wished = null, renamed = null;
        var ofPrivate = answer.Rows.Select(change => change.Row)
            .Where(row => titles.History?.IsFromPrivate(row) == true).ToHashSet();
        foreach (var (row, stream) in answer.Rows)
        {
            if (!queue.Rename(row, stream))
                continue;
            titles.History?.Renamed(row, stream, ofPrivate.Contains(row));
            _waiting.Remove(row);
            _refused.Remove(row);
            _opened[stream] = row;
            Name(stream, names.GetValueOrDefault(stream, "Jellyfin title"), itemOf.GetValueOrDefault(stream));
            if (_places.Remove(row, out double place))
                _places[stream] = place;
            if (_left.Remove(row, out FilmLeft? left))
                _left[stream] = left;
            if (wish?.Row == row)
                wished = stream;
            if (shown == row)
                renamed = stream;
        }

        bool another = wish is not null && wish.Row != shown; // the viewer does not want the one in front
        if (answer.Start is { } start && Undisturbed && !another && renamed is not null)
            Load(renamed, start, paused: true, keepPage: wish is null);
        else if (wished is not null && !JellyfinPlaylist.IsUnavailable(wished))
            Load(wished, PlaceOf(wished) ?? 0, paused: false, wish!.KeepPage);
        if (renamed is not null && player.Shown == shown)
            player.Renamed(renamed); // it did not load
        WaitAgain(); // locations of an earlier answer went with this one
        Say(wished is not null && JellyfinPlaylist.IsUnavailable(wished) ? Gone : OtherAccount,
            aloud: wish is not null && (wished is null || JellyfinPlaylist.IsUnavailable(wished)));
        if (wish is { Automatic: true } && wished is not null && JellyfinPlaylist.IsUnavailable(wished))
            GoOn();
    }

    // ---- the player ----

    private void Load(string stream, double start, bool paused, bool keepPage)
    {
        if (!paused && _cleared.Remove(_opened.GetValueOrDefault(stream, stream)))
            start = 0;
        var playback = (titles.Find(stream) ?? new JellyfinPlayback(stream, WaitingName, 0) { FromPlaylist = true })
            with { Start = start };
        _left.Remove(stream, out FilmLeft? left);
        // Opened again after a private session: with what it had before that, and what the viewer has chosen by hand since.
        if (left is null && !resume.InPrivate && resume.PutAway is { } away && RowOf(away.Source) == RowOf(stream))
        {
            HandTracks byHand = player.DropSession(away.ByHand);
            if (away.Look is not null)
                left = new(away.Look, byHand);
        }
        bool loads = player.Load(playback, paused, keepPage, left);
        if (left is not null)
            _left[stream] = left; // it may still fail
        titles.Remember(playback with { Start = 0 }); // the place counts once
        _places[stream] = start;
        if (!loads)
            return;
        _choice = player.Choice; // opening it counts as one
        resume.Restoring(stream, start);
    }

    /// <summary>Where a YouTube video goes on that did not open or broke off, also one that did not come back from the last
    /// start. Null for anything else. It does not wait here, so <see cref="Front"/> does not show it.</summary>
    private double? FailedAt(string row, double? startsAt, double? kept)
    {
        if (player.Active || YouTubeLink.Classify(row, out _) != YouTubeLinkKind.Video)
            return null;
        return kept ?? (_lastPlayed is { } played && played.Row == row ? played.Position : startsAt ?? 0);
    }

    private double? PlaceOf(string row) => _places.TryGetValue(row, out double place) ? place : null;

    /// <summary>The viewer has chosen nothing else since. What they chose may still be opening.</summary>
    private bool Undisturbed => _choice == player.Choice;

    private Wish? WantedWish() => Undisturbed ? _wish : null;

    /// <param name="item">The title on the server, when that is known.</param>
    private void Name(string location, string title, Guid? item = null) =>
        titles.Remember(new JellyfinPlayback(location, title, 0) { FromPlaylist = true, SavedItem = item });

    private bool AnyWaits() => Holds(_waiting.Contains);

    private bool Holds(Func<string, bool> found) =>
        player.Queue?.Items.Any(found) == true || player.ParkedQueue?.Items.Any(found) == true;

    private void Say(string reason) => Say(reason, aloud: WantedWish() is not null);

    /// <param name="aloud">The viewer asked for it.</param>
    private void Say(string reason, bool aloud)
    {
        _reason = reason;
        if (reason != Connecting)
            _wish = null;
        if (aloud)
            player.Say(reason);
        player.Refresh();
    }
}
