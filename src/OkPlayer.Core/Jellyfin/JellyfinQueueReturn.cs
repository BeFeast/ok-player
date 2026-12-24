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

    /// <summary>What was opened last, or the title that waits in front.</summary>
    string? Shown { get; }

    /// <summary>Something is loaded or loading.</summary>
    bool Active { get; }

    /// <summary>Seconds into what is loaded, or where it is about to start.</summary>
    double? Place { get; }

    /// <summary>Changes when the viewer chooses something else: see <see cref="OpenTracker.Choice"/>.</summary>
    int Choice { get; }

    /// <summary>Open an entry of the queue at its <see cref="JellyfinPlayback.Start"/>.</summary>
    /// <param name="paused">It came back and waits for Play. Otherwise the viewer chose it.</param>
    /// <param name="keepPage">The queue chose it, not a click.</param>
    /// <returns>False when it did not open.</returns>
    bool Load(JellyfinPlayback playback, bool paused, bool keepPage);

    /// <summary>Close what is loaded and show this entry of the queue, which waits.</summary>
    void ShowWaiting(string row);

    /// <summary>The title in front has another location. Nothing loads.</summary>
    void Renamed(string row);

    /// <summary>The names in Up Next or <see cref="JellyfinQueueReturn.Front"/> changed.</summary>
    void Refresh();

    /// <summary>A short message for the viewer.</summary>
    void Say(string message);
}

/// <summary>A Jellyfin title in front that has not opened.</summary>
/// <param name="Position">Where it will start, in seconds.</param>
/// <param name="Reason">What it waits for, for the viewer.</param>
public sealed record WaitingTitle(string Row, double Position, string Reason)
{
    public override string ToString() => nameof(WaitingTitle);
}

/// <summary>
/// The Jellyfin titles of the queue that came back from the last start (#1476). They wait, visible in Up Next, until
/// their account is there; then the one in front loads paused where it was. Nothing waits for the server. When the account
/// or the content policy goes, its titles wait again. The rules are the shared core's (<c>okp_core::queue_handoff</c>),
/// behind <see cref="QueueResume"/>. Call it from the UI thread.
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
    private sealed record Wish(string Row, bool KeepPage, int Choice);

    private readonly HashSet<string> _waiting = [];
    private readonly Dictionary<string, string> _opened = []; // locations of the account, and the rows they stand for
    private readonly HashSet<string> _profiles = [];          // those this sign-in had
    private (string Row, double Position)? _place;            // of the title that came back
    private JellyfinService? _account;
    private Wish? _wish;
    private string _reason = SignIn;
    private int _turn; // an answer to an earlier question is void

    /// <summary>The last question to the account, for tests.</summary>
    internal Task Asking { get; private set; } = Task.CompletedTask;

    /// <summary>The title in front that has not opened, or null.</summary>
    public WaitingTitle? Front =>
        player.Shown is { } row && (Waits(row) || !player.Active) && PlaceOf(row) is { } place
            ? new WaitingTitle(row, place, Waits(row) ? _reason : JellyfinPlaylist.IsUnavailable(row) ? Gone : Ready)
            : null;

    /// <summary>A queue of the player has a title from Jellyfin, so the libraries must not be listed again; see
    /// <see cref="JellyfinService.PlaylistInUse"/>.</summary>
    public bool InUse => Holds(JellyfinPlayback.IsStream);

    /// <summary>This entry opens nothing before its account is there.</summary>
    public bool Waits(string? row) => row is not null && _waiting.Contains(row);

    /// <summary>Whether <see cref="Open"/> is the way to open this entry: it waits, or its place is still known.</summary>
    public bool Knows(string row) =>
        Waits(row) || PlaceOf(row) is not null || (_opened.ContainsKey(row) && _account?.OpensAgain(row) != true);

    /// <summary>The queue is in front. Call it before Up Next shows it, and once the player has everything else.</summary>
    public void CameBack(ResumedQueue queue)
    {
        var rows = queue.Playlist.Items.Where(JellyfinPlayback.IsStream).ToList();
        if (rows.Count == 0)
            return;
        foreach (string row in rows)
        {
            _waiting.Add(row);
            Name(row, WaitingName);
        }
        if (queue is { Waits: true, Playlist.Current: { } current })
            _place = (current, queue.Position); // the core knows it already
        Ask();
    }

    /// <summary>A parked title that waits is in front again.</summary>
    public void Returned(string row, double position)
    {
        _place = (row, position);
        resume.Restoring(row, position);
        Ask();
    }

    /// <summary>The viewer, or the queue, wants to open an entry this <see cref="Knows"/>. What plays goes on until its
    /// account has answered.</summary>
    /// <param name="keepPage">The queue chose it.</param>
    public void Open(string row, bool keepPage = false)
    {
        if (!Waits(row) && _account?.OpensAgain(row) != true)
        {
            row = _opened.GetValueOrDefault(row, row);
            WaitAgain();
        }
        if (Waits(row))
        {
            _wish = new Wish(row, keepPage, player.Choice);
            Ask();
        }
        else if (PlaceOf(row) is { } place)
        {
            Load(row, place, paused: row == player.Shown, keepPage);
        }
    }

    /// <summary>The playhead of what is open. Cheap enough to call for every frame. When its source breaks off, Retry goes
    /// on from here.</summary>
    public void Plays(double position, double duration)
    {
        if (_place is { } place && place.Row == player.Shown && double.IsFinite(position) && position >= 0)
            _place = duration > 0 && position >= duration - 1 ? null : place with { Position = position };
    }

    /// <summary>The private session was switched. In it nothing comes back and nothing is kept; what waits still waits
    /// after it.</summary>
    public void PrivateChanged(bool privateSession)
    {
        resume.PrivateChanged(privateSession, Front is { } front && Waits(front.Row) ? player.Queue : null);
        if (!AnyWaits())
            return; // when a title that is open loses its location, the account says so
        if (privateSession)
        {
            _turn++;
            Say(PrivateSession);
        }
        else if (Account().User is null) // else the account applies its policy first, and its event asks
        {
            Ask();
        }
    }

    /// <summary>The player closes. Nothing opens any more.</summary>
    /// <returns>The queue to keep for the next start because its title has not opened yet, also when a song plays over it.
    /// Null when the one in front is to be kept as usual.</returns>
    public FrontQueue? Close(ParkedLane? parked, MediaLane lane, bool autoAdvance)
    {
        _turn++;
        if (_account is { } account)
            account.Changed -= OnAccountChanged;
        if (parked is { Withheld: false, Queue: { } queue } && Waits(parked.Source))
        {
            resume.QueueReturned(withheld: false);
            resume.Restoring(parked.Source, parked.Position ?? 0);
            return new FrontQueue(queue, null, null, autoAdvance, parked.Lane);
        }
        if (Front is not { } front)
            return null;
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

    /// <summary>Titles whose location is void wait for their account again. The one in front keeps its place.</summary>
    private void WaitAgain()
    {
        foreach (var (stream, row) in _opened.ToArray())
        {
            if (_account?.OpensAgain(stream) == true)
                continue;
            _opened.Remove(stream);
            _waiting.Add(row);
            bool shown = player.Shown == stream;
            double place = (shown && player.Active ? player.Place : null) ?? PlaceOf(stream) ?? 0;
            player.Queue?.Rename(stream, row);
            player.ParkedQueue?.Rename(stream, row);
            if (!shown)
            {
                if (_place?.Row == stream)
                    _place = (row, place);
                continue;
            }
            _place = (row, place);
            resume.Restoring(row, place);
            player.ShowWaiting(row);
        }
    }

    private void Ask() => Asking = AskAsync();

    private async Task AskAsync()
    {
        int turn = ++_turn, choice = player.Choice;
        if (isPrivate())
        {
            Say(PrivateSession);
            return;
        }
        if (Front is { } front)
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
            if (player.Queue is not { } queue || await PrepareAsync(account, queue, turn) is not { } given)
                return;
            var names = await NamesAsync(account, given);
            if (!StillWanted(queue, turn))
                return;
            await account.ActivatePlaylistAsync(given);
            if (StillWanted(queue, turn))
                Answer(queue, given, names, undisturbed: choice == player.Choice);
        }
        catch (JellyfinException e) when (turn == _turn)
        {
            Say(e.Kind == JellyfinFailureKind.Expired ? SignIn : $"{e.Message} Your place is kept. Retry later.");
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

    /// <returns>Null when there is nothing to open, which has been said, or when nobody wants it any more.</returns>
    private async Task<JellyfinPlaylist?> PrepareAsync(JellyfinService account, Playlist queue, int turn)
    {
        if (account.PlaylistProfile is { } profile)
            _profiles.Add(profile);
        var sources = resume.JellyfinRows(queue, account.PlaylistProfile, _profiles);
        if (sources.Count == 0)
        {
            Say(OtherAccount);
            return null;
        }
        JellyfinPlaylist given;
        try
        {
            given = await account.PreparePlaylistAsync(sources);
        }
        catch (JellyfinException e) when (sources.Count > 1 && StillWanted(queue, turn)
            && e.Kind is JellyfinFailureKind.Failed or JellyfinFailureKind.AccessDenied)
        {
            // One title that this account may not see refuses them all.
            string? only = WantedWish()?.Row ?? queue.Current;
            var one = resume.JellyfinRows(queue, account.PlaylistProfile, _profiles, only);
            if (one.Count == 0)
                throw;
            given = await account.PreparePlaylistAsync(one);
        }
        return StillWanted(queue, turn) ? given : null;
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
                names[offered[i]] = entries[i].Label;
        }
        catch (JellyfinException e) when (e.Kind != JellyfinFailureKind.Expired)
        {
            // They play without a name.
        }
        return names;
    }

    private void Answer(Playlist queue, JellyfinPlaylist given, Dictionary<string, string> names, bool undisturbed)
    {
        if (resume.Answered(given.Streams, queue) is not { } answer)
            return;
        var wish = WantedWish();
        string? shown = player.Shown, wished = null, renamed = null;
        foreach (var (row, stream) in answer.Rows)
        {
            if (!queue.Rename(row, stream))
                continue;
            _waiting.Remove(row);
            _opened[stream] = row;
            Name(stream, names.GetValueOrDefault(stream, "Jellyfin title"));
            if (_place is { } place && place.Row == row)
                _place = place with { Row = stream };
            if (wish?.Row == row)
                wished = stream;
            if (shown == row)
                renamed = stream;
        }

        bool another = wish is not null && wish.Row != shown; // the viewer does not want the one in front
        if (answer.Start is { } start && undisturbed && !another && renamed is not null)
            Load(renamed, start, paused: true, keepPage: false);
        else if (wished is not null && !JellyfinPlaylist.IsUnavailable(wished))
            Load(wished, PlaceOf(wished) ?? 0, paused: false, wish!.KeepPage);
        if (renamed is not null && player.Shown == shown)
            player.Renamed(renamed); // it did not load
        WaitAgain(); // locations of an earlier answer went with this one
        Say(wished is not null && JellyfinPlaylist.IsUnavailable(wished) ? Gone : OtherAccount,
            aloud: wish is not null && (wished is null || JellyfinPlaylist.IsUnavailable(wished)));
    }

    // ---- the player ----

    private void Load(string stream, double start, bool paused, bool keepPage)
    {
        var playback = new JellyfinPlayback(stream, titles.TitleOf(stream) ?? WaitingName, start) { FromPlaylist = true };
        bool loads = player.Load(playback, paused, keepPage);
        titles.Remember(playback with { Start = 0 }); // the place counts once
        if (!loads)
            return;
        _place = (stream, start);
        resume.Restoring(stream, start);
    }

    private double? PlaceOf(string row) => _place is { } place && place.Row == row ? place.Position : null;

    private Wish? WantedWish() => _wish is { } wish && wish.Choice == player.Choice ? wish : null;

    private void Name(string location, string title) =>
        titles.Remember(new JellyfinPlayback(location, title, 0) { FromPlaylist = true });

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
