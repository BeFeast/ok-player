using System.Text.Json;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Jellyfin;

/// <param name="Directory">An absolute path. The core keeps one file there for each account.</param>
/// <param name="RetentionDays">How long to keep a place; 0 is forever.</param>
public sealed record JellyfinHistoryPlace(string Directory, Func<int> RetentionDays);

/// <summary>
/// Where the viewer is in a film. The player says what happens, the shared core keeps the place in OK Player's own
/// history and, only with the viewer's consent, tells the server when the film stops.
/// </summary>
public sealed partial class JellyfinService
{
    private const long CheckpointMilliseconds = 1000; // the core itself writes less often
    private const double EndTolerance = 1.0;

    /// <param name="PlaylistStreams">The locations of the saved playlist that plays. The core withdraws them with the
    /// policy they were given under.</param>
    /// <param name="SongStreams">The locations of songs, withdrawn in the same way.</param>
    /// <param name="Private">The policy is that of a private session.</param>
    private sealed record Viewing(
        bool Available, bool Writable, bool Sync, bool RevokePending, string? PlaylistProfile, HashSet<string> PlaylistStreams,
        HashSet<string> SongStreams, bool Private);

    private sealed record Sample(string Stream, double Position, double Duration, bool Playing);

    private Viewing? _viewing;      // what the core said with the policy it applies now
    private string? _open;          // the film the player has open, also when its place is not kept
    private double? _openAt;        // where it was seen last
    private bool _staysOut;         // the core knows by now that its place in this private session is not to be kept
    private string? _watching;      // the stream whose place is kept
    private bool _onlyShown;        // it came back paused, or is about to play, and has not played yet
    private Sample? _last;
    private bool _checking;         // a checkpoint is on its way
    private long _checkedAt;
    private bool _unsaved;          // the last place of this film could not be saved, and that was said
    private int _clearings;         // how often the viewer deleted the places
    private int _viewingEpoch;      // what was observed in an earlier one is not sent any more
    private bool _changingConsent;
    private bool _policyDue;
    private int _policies;          // how many were applied
    private int _openedUnder;       // of these, when the film was opened
    private int _retentionDays;
    private Task _saving = Task.CompletedTask;

    /// <summary><see cref="ReportingSummary"/>, <see cref="Notice"/> or the state of the switch changed.</summary>
    public event Action? ViewingChanged;

    /// <summary>The place in a film was saved when it stopped, or the places were deleted.</summary>
    public event Action? ViewingSaved;

    /// <summary>The viewer agreed to tell the server.</summary>
    public bool SyncEnabled => _viewing is { Writable: true, Sync: true, RevokePending: false } && !isPrivate();

    /// <summary>Consent was taken back but that could not be saved. Nothing is reported meanwhile.</summary>
    public bool RevokePending => _viewing is { RevokePending: true };

    public bool CanChangeSync => _ready && _viewing is { Writable: true } && !_changingConsent && !isPrivate();

    /// <summary>The account a question about consent is asked for. The answer counts only for that one.</summary>
    public object? ConsentScope => _ready ? _session : null;

    /// <summary>What happens to the place in a film, for the viewer.</summary>
    public string ReportingSummary =>
        isPrivate() ? "Private Session · No history or progress is saved."
        : _viewing is not { Available: true } ? "Direct Play · Progress sharing unavailable for this profile."
        : RevokePending ? "Sharing is paused. Retry saving before quitting or sharing may resume on your next launch."
        : !_viewing.Writable ? "Could not save viewing history for this profile."
        : SyncEnabled ? "Sync on · Only verified single editions can update Jellyfin."
        : "Saved to OK Player history. Jellyfin progress sharing is off.";

    /// <summary>Allow or stop telling the server. Stopping works at once; saving that decision takes a request.</summary>
    /// <param name="scope">The <see cref="ConsentScope"/> the viewer decided for.</param>
    public async Task SetSyncAsync(bool enabled, object? scope)
    {
        if (!CanChangeSync || _session is not { } session || session != scope
            || (RevokePending ? enabled : SyncEnabled == enabled))
            return;
        if (!enabled)
        {
            session.Transport.CancelReports();
            _viewing = _viewing! with { Sync = false };
        }
        _changingConsent = true;
        ViewingChanged?.Invoke();
        var state = new JellyfinConsentReply(RevokePending: !enabled); // unless the core says otherwise
        string? error = null;
        try
        {
            var reply = await ExchangeAsync(session, JellyfinRequests.Consent(enabled));
            error = reply.Error;
            state = Decode(reply, JellyfinContract.Default.JellyfinConsentReply);
        }
        catch (JellyfinException e)
        {
            error = e.Message;
        }
        finally
        {
            _changingConsent = false;
            if (_session == session && _viewing is { } viewing)
            {
                bool pending = state.RevokePending || (!enabled && (error is not null || state.Sync));
                _viewing = viewing with { Sync = state.Sync && !pending, RevokePending = pending };
            }
            ViewingChanged?.Invoke();
        }
        if (error is not null)
            throw new JellyfinException(JellyfinFailureKind.Failed, error);
    }

    /// <summary>The shelves of the home page with the places kept here, or null when none are kept.</summary>
    public async Task<JellyfinHome?> HomeAsync() => _viewing is { Available: true } && !isPrivate()
        ? (await AskAsync(JellyfinRequests.History, JellyfinContract.Default.JellyfinHistoryReply)).Home
        : null;

    /// <summary>Whether this stream was opened from a queue of a private session that is over, as
    /// <see cref="OkPlayer.App.Services.HistoryService.IsPrivate"/> says.</summary>
    public Func<string, bool>? FromPrivate { get; init; }

    /// <summary>The player opened this stream, and has told History so. Nothing is kept of it in a private session or when it
    /// is <see cref="FromPrivate"/>, nor of a title of a queue that is only shown paused.</summary>
    /// <param name="begins">The viewer opened it, or its turn in the queue came. False when the player brings back what
    /// was there before: a place that the viewer cleared, or reached in a private session, stays out of the history then.
    /// The core knows which one that is.</param>
    public void Watch(JellyfinPlayback playback, bool begins = true)
    {
        StopWatching();
        if (playback.Audio)
            return;
        (_open, _openAt, _staysOut) = (playback.Stream, null, false);
        _openedUnder = _policies;
        if (!isPrivate() && FromPrivate?.Invoke(playback.Stream) == true)
        {
            // It neither begins nor is followed, and the core keeps its place out until the viewer opens it anew.
            Tell(JellyfinRequests.FilmInPrivate(playback.Stream, 0, playing: true));
            return;
        }
        if (begins)
            Tell(JellyfinRequests.FilmBegins(playback.Stream));
        if (_viewing is { Writable: true } && !isPrivate())
            (_watching, _checking, _checkedAt, _unsaved, _onlyShown) =
                (playback.Stream, false, long.MinValue / 2, false, playback.FromPlaylist);
    }

    /// <summary>The viewer chose the film that is open once more, after a private session, and its place is kept from now
    /// on, also when it goes under a song before that.</summary>
    /// <returns>Whether that takes a new location: see <see cref="NeedsNewLocation"/>. Nothing is kept until then.</returns>
    public bool KeepFromNow(JellyfinPlayback film)
    {
        if (isPrivate())
            return false;
        if (NeedsNewLocation(film.Stream))
        {
            Tell(JellyfinRequests.FilmBegins(film.Stream)); // it is the same film for the core wherever it opens next
            return true;
        }
        Watch(film);
        return false;
    }

    /// <summary>The film is open and its place is not kept, although it is not private. A private session has ended its
    /// location for the core, which follows it only from a new one.</summary>
    public bool NeedsNewLocation(string stream) =>
        !isPrivate() && _open == stream && _openedUnder != _policies && _viewing is not { Writable: false };

    /// <summary>The playhead moved. Cheap enough to call for every frame.</summary>
    public void Observe(double position, double duration, bool playing)
    {
        if (_open is { } open && double.IsFinite(position) && position >= 0 && duration > 0)
        {
            _openAt = position;
            if (isPrivate() && !_staysOut)
                _staysOut = Tell(JellyfinRequests.FilmInPrivate(open, position, playing));
        }
        if (_watching is not { } stream || !double.IsFinite(position) || !double.IsFinite(duration)
            || position < 0 || duration <= 0 || (_onlyShown && !playing))
            return;
        _onlyShown = false;
        bool turned = _last?.Playing != playing;
        _last = new Sample(stream, Math.Min(position, duration), duration, playing);
        if (turned || Environment.TickCount64 - _checkedAt >= CheckpointMilliseconds)
            Checkpoint(_last);
    }

    /// <summary>The film was paused or goes on.</summary>
    public void SetPlaying(bool playing)
    {
        if (_last is { } last && last.Playing != playing)
            Observe(last.Position, last.Duration, playing);
    }

    /// <summary>The engine has nothing more to play. That is the end of the film only when the playhead is there:
    /// a broken connection looks the same.</summary>
    public void ReachedEnd()
    {
        if (_last is { } last && last.Position >= last.Duration - EndTolerance)
            EndWatching(finished: true);
    }

    /// <summary>The film was closed or replaced, or it failed. The last place is saved in the background.</summary>
    public void StopWatching()
    {
        EndWatching(finished: false);
        _open = null;
    }

    /// <summary>Delete the places in films, as the viewer asked, on this computer and for every account. They are gone
    /// when this returns to its caller for the first time: no request to a server comes before. The consent stays with a
    /// signed-in account.</summary>
    /// <param name="films">The locations that are loaded or parked. They go on, and are not kept.</param>
    public async Task ClearViewingAsync(params string[] films)
    {
        _clearings++;
        ForgetViewing();
        if (!Tell(JellyfinRequests.PlacesCleared(history?.Directory, films, User is not null)))
            log("jellyfin: not every place was deleted");
        if (_viewing is { Available: true } && !isPrivate())
        {
            await SendAsync(Current(), JellyfinRequests.ClearViewing); // what the core still has in memory
            ViewingSaved?.Invoke();
        }
    }

    private bool Tell(string film) => (filmEvent ?? JellyfinClient.FilmEvent)(film);

    /// <summary>The setting for how long history is kept may have changed.</summary>
    public async Task RetentionChangedAsync()
    {
        int days = history?.RetentionDays() ?? 0;
        if (_viewing is not { Available: true } || isPrivate() || days == _retentionDays)
            return;
        _retentionDays = days;
        await SendAsync(Current(), JellyfinRequests.RetainViewing(days));
    }

    /// <summary>The app closes: save the last place, wait for it no longer than <paramref name="limit"/>, and end the
    /// session here. The core writes the place before it asks the server for anything.</summary>
    public void Shutdown(TimeSpan limit)
    {
        StopWatching();
        Saved(limit);
        Dispose();
    }

    /// <summary>Wait for the last place, which <see cref="StopWatching"/> sends on its way, and for a sign-out. Any thread may
    /// do so.</summary>
    /// <returns>False when they took longer.</returns>
    public bool Saved(TimeSpan limit)
    {
        if (Task.WhenAll(_saving, Retiring).Wait(limit))
            return true;
        log("jellyfin: closed without waiting for the server");
        return false;
    }

    /// <summary>The place is not followed any more. The film may stay open: a new policy or the end of the account does not
    /// close it.</summary>
    private void EndWatching(bool finished)
    {
        Sample? last = _last;
        (_watching, _last) = (null, null);
        if (last is null || _session is not { } session || isPrivate())
            return;
        _ = SaveAsync(session, last with { Position = finished ? last.Duration : last.Position, Playing = false }, stopped: true, finished);
    }

    /// <summary>Drop what is playing and everything observed but not yet saved, and stop a report on its way.</summary>
    private void ForgetViewing()
    {
        Interlocked.Increment(ref _viewingEpoch);
        (_watching, _last) = (null, null);
        _session?.Transport.CancelReports();
    }

    private void Checkpoint(Sample sample)
    {
        if (_checking)
            return; // the next one says it all
        (_checking, _checkedAt) = (true, Environment.TickCount64);
        _ = SaveAsync(_session!, sample, stopped: false, finished: false);
    }

    private async Task SaveAsync(Session session, Sample sample, bool stopped, bool finished)
    {
        int epoch = _viewingEpoch;
        string request = JellyfinRequests.Observe(
            sample.Stream, sample.Position, sample.Duration, sample.Playing, stopped, finished);
        // Not SendAsync: a stop is saved also when its account has been left meanwhile.
        var sent = InTurn(session, () =>
        {
            if (epoch != Volatile.Read(ref _viewingEpoch) || isPrivate())
                return null;
            try
            {
                return session.Transport.Request(request);
            }
            catch (Exception e)
            {
                log($"jellyfin: the place was not saved ({e.GetType().Name})");
                return new JellyfinReply(default, "Could not save your place in this film.", false, false);
            }
        });
        _saving = _saving.IsCompleted ? sent : Task.WhenAll(_saving, sent);
        var reply = await sent;

        if (!stopped)
            _checking = false;
        if (reply is null || _session != session || isPrivate())
            return;
        if (reply.Expired)
        {
            await ExpireAsync(session, reply);
        }
        else if (reply.Error is { } error)
        {
            bool watched = _watching == sample.Stream;
            bool goesOn = !stopped && Observed(reply) is { Watching: true };
            if (Observed(reply) is not { Unknown: true } && (!goesOn || !watched || !_unsaved))
                Notice = error; // once, not at every attempt
            if (watched)
                _unsaved = goesOn;
            if (goesOn)
                CatchUp(sample);
            else if (watched)
                (_watching, _last) = (null, null); // the core has let go of the stream too
        }
        else if (Observed(reply) is { Reported: false })
        {
            Notice = "The Jellyfin edition or progress changed. Your local position is saved.";
        }
        else if (!stopped)
        {
            if (_watching == sample.Stream && Observed(reply) is { Saved: true })
                _unsaved = false;
            CatchUp(sample);
            return;
        }
        ViewingChanged?.Invoke();
        if (stopped)
            await StoppedAsync(session);
    }

    /// <summary>Paused while the request was running: no later one would say so.</summary>
    private void CatchUp(Sample sample)
    {
        if (_last is { } last && last.Stream == sample.Stream && last.Playing != sample.Playing)
            Checkpoint(last);
    }

    private async Task StoppedAsync(Session session)
    {
        if (_policyDue && _watching is null && _session == session)
        {
            try
            {
                await ApplyPolicyAsync(session); // which lists home again
            }
            catch (Exception e) when (e is JellyfinException or OperationCanceledException)
            {
                // The notice says why the account is closed.
            }
        }
        else if (_session == session)
        {
            ViewingSaved?.Invoke();
        }
    }

    private static JellyfinObserveReply? Observed(JellyfinReply reply)
    {
        if (reply.Body.ValueKind != JsonValueKind.Object)
            return null; // the request failed on the way, the core said nothing
        try
        {
            return Decode(reply, JellyfinContract.Default.JellyfinObserveReply);
        }
        catch (JellyfinException)
        {
            return null;
        }
    }
}
