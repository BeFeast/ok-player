using System.IO;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using OkPlayer.Core;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.App.Views;

/// <summary>The film and the music beside each other: a song from Music parks the film with its queue and place, an
/// open from anywhere else parks the song, and Home and the menus lead back.</summary>
public sealed partial class PlayerView
{
    private readonly MediaLanes _lanes = new();
    private ParkedLane? _returning; // OpenMedia is bringing it back
    private ParkedLane? _returningAnew; // the same as it opens then, when the viewer chose it outside of a private session
    private int _parkedChosenAt; // QueueResume.PrivateSwitches when the viewer chose what was on its way back

    /// <summary>The queue in front as it is left. Null when nothing is open, or when it has played to its end: the last
    /// entry, not just the one in front.</summary>
    /// <param name="evenAtTheEnd">Also when it has played to its end.</param>
    private ParkedLane? FrontLane(bool evenAtTheEnd = false)
    {
        if (_queueReturn.Front is { } waiting)
            return WaitingLane(waiting);
        if (QueueWaits && _currentPath is { } next)
            return new ParkedLane(_lanes.Active, next, _playlist)
            {
                Paused = true,
                AwaitingPlay = true,
                Repeat = _repeat,
                Shuffle = _shuffle,
                Title = ParkedLane.DisplayTitle(WaitingName(next)),
                Withheld = _queueResume.Withheld,
                Guest = _queueResume.Guest,
                Private = _history.IsFromPrivate(next),
            };
        if (!MediaActive || _currentPath is not { } path)
            return null;
        bool ended = _queueResume.ReachedEnd && Vm.HasMedia && Vm.Position >= Vm.Duration - 1.0;
        if (ended && !evenAtTheEnd && _playlist?.PeekNext is null)
            return null;
        string? title = Vm.HasMedia ? Vm.MediaTitle : null;
        return new ParkedLane(_lanes.Active, path, _playlist)
        {
            Position = _resume.Left(Vm.HasMedia, Vm.Position, Vm.Duration, _youTubeVideo),
            Paused = Vm.IsPaused,
            AwaitingPlay = _awaitingPlay,
            Ended = ended,
            Repeat = _repeat,
            Shuffle = _shuffle,
            ByHand = _filmTracks.ByHand,
            Title = ParkedLane.DisplayTitle(string.IsNullOrWhiteSpace(title) ? DisplayNameFor(path) : title),
            Withheld = _queueResume.Withheld,
            Guest = _queueResume.Guest,
            Private = _history.IsFromPrivate(path),
            Reached = _history.IsReached(path),
            Look = LookNow() is { } look ? look with { OfSession = _history.Private || _history.IsFromPrivate(path) } : null,
        };
    }

    /// <summary>The engine has accepted <paramref name="path"/>: park what it replaces when that is of the other
    /// lane. Call it while the state of the outgoing media is still there.</summary>
    private void EnterLane(string path, MediaLane? chosen)
    {
        ParkedLane? front = FrontLane(), parked = _lanes.Parked;
        if (_returning is { } back)
        {
            if (_lanes.Parked == back) // else it was in front, and what is parked stays so
                _lanes.Return(front);
            _playlist = back.Queue;
            (_repeat, _shuffle) = (back.Repeat, back.Shuffle);
        }
        else if (_lanes.Open(chosen, _queueResume.GoesOn(_playlist, path, _queueStep), front))
        {
            _playlist = null; // it waits with what was parked, and this open makes its own
            _queueReturn.Replaced(parked);
        }
    }

    /// <summary>Somebody chose something to open or close: it wins over whatever was chosen before and is still being
    /// read.</summary>
    /// <returns>To compare with <see cref="OpenTracker.Choice"/> once it has been read.</returns>
    private int Choose()
    {
        _youTubePlaylists.Cancel();
        _jellyfinQueue.Cancel();
        EndPlaylistFile();
        return _opens.Choose();
    }

    private void OnReturnToParkedClick(object sender, RoutedEventArgs e) => _ = ReturnToParkedAsync();

    /// <summary>Bring back what is parked, where it was left. What plays now goes on until that can be opened, and when
    /// it cannot, everything stays as it is and the viewer is told why.</summary>
    /// <param name="chosen">The viewer chose the media itself, on Home, in History or in a list, which counts as opening it. The
    /// way back does not.</param>
    /// <param name="film">What it is, when they chose it on its card.</param>
    private async Task ReturnToParkedAsync(bool chosen = false, JellyfinVideo? film = null)
    {
        if (_lanes.Parked is not { } parked)
            return;
        string source = parked.Source;
        if (_jellyfinQueue.Opening == source)
        {
            if (chosen) // it is on its way, and counts as chosen when it is there
            {
                _jellyfinQueue.ChooseOpening();
                _parkedChosenAt = _queueResume.PrivateSwitches;
            }
            return;
        }
        int choice = Choose(), switches = _queueResume.PrivateSwitches;
        if (_queueReturn.Waits(source) || _queueReturn.IsPage(source))
        {
            BringBackWaiting(parked, source, chosen);
            return;
        }
        bool Superseded() => _viewUnloaded || choice != _opens.Choice || _lanes.Parked != parked;

        JellyfinPlayback? playback = null;
        if (JellyfinPlayback.IsStream(source))
        {
            if (_jellyfin?.OpensAgain(source) != true) // else there is nothing to wait for
                ShowToast($"Opening \u201C{parked.Title}\u201D\u2026");
            var answer = await _jellyfinQueue.BringBackAsync(
                source, () => _lanes.Parked == parked ? parked.Queue : null, film); // the address opened once already
            if (Superseded())
                return;
            (playback, string? problem) = answer;
            if (answer.Chosen)
                (chosen, switches) = (true, _parkedChosenAt);
            if (playback is null)
            {
                if (problem is not null)
                    await ShowProblemAsync($"Couldn't open \u201C{parked.Title}\u201D", problem);
                return;
            }
            source = playback.Stream;
        }
        else if (!source.Contains("://"))
        {
            bool there = await Task.Run(() => File.Exists(source)); // a drive that is away takes its time
            if (Superseded())
                return;
            if (!there)
            {
                ShowToast($"\u201C{parked.Title}\u201D cannot be opened. Its folder may be away, or the file was moved.");
                return;
            }
        }
        BringBack(parked, source, playback, chosen, switches);
    }

    /// <param name="switches"><see cref="OkPlayer.Core.Ffi.QueueResume.PrivateSwitches"/> when it was chosen.</param>
    private void BringBack(ParkedLane parked, string source, JellyfinPlayback? playback, bool chosen, int switches)
    {
        bool across = switches != _queueResume.PrivateSwitches; // then it is of the session it was chosen in
        if (across)
            _queueReturn.OpensAcross(switches);
        bool paused = Vm.IsPaused;
        if (parked.Paused)
            Vm.Pause(); // the engine takes commands in order: before the file is there, so that it never starts
        (_returning, _returningAnew) = (parked, chosen && !across && !_history.Private ? _queueReturn.AsBefore(parked) : null);
        try { OpenMedia(source, fromStart: parked.Position is not null); }
        finally { (_returning, _returningAnew) = (null, null); }
        if (_lanes.Parked == parked)
        {
            if (!paused)
                Vm.Play(); // it did not open, and the viewer has been told
            return;
        }
        _queueReturn.InFront(parked);
        _queueResume.QueueReturned(parked.Withheld, parked.Guest);
        if (parked.Queue is null && parked.Withheld)
            _privateQueues.Keep(_playlist); // its folder is listed again
        if (across)
            OpenedSince(switches);
        bool released = chosen && !across && ChosenAgain(source);
        double? place = _queueReturn.PlaceOf(parked) ?? playback?.Start;
        if (place > 0)
            _resume.Exact = place;
        if (playback is not null)
        {
            Vm.ApplyNfoTitle(playback.Title);
            _jellyfin?.Watch(playback, begins: released); // else the core knows whether its place is kept
        }
        if (parked.Paused)
            Vm.Pause();
        else
            Vm.Play();
        _awaitingPlay = parked.AwaitingPlay;
        _queueResume.ReachedEnd = parked.Ended; // it was watched, and stays so
        Focus(FocusState.Programmatic); // the button that was pressed is gone
    }

    /// <summary>Open again what was in front and was closed for nothing: its queue, at the same place, paused. The page
    /// stays.</summary>
    private bool Reopen(ParkedLane closed)
    {
        if (_navigation.HistoryOpen)
            _navigation.ShowHistory(active: true);
        else
            _navigation.ShowHome(active: true);
        bool paused = Vm.IsPaused;
        Vm.Pause(); // before the file is there, so that it never starts
        _awaitingPlay = false;
        _returning = closed;
        try { _opens.OpenAgain(() => OpenMedia(closed.Source, fromStart: closed.Position is not null)); }
        finally { _returning = null; }
        if (!_loading)
        {
            _navigation.Closed();
            if (!paused)
                Vm.Play(); // it did not open; the next file must not wait
            return false;
        }
        _queueResume.QueueReturned(closed.Withheld, closed.Guest);
        if (closed.Queue is null && closed.Withheld)
            _privateQueues.Keep(_playlist); // its folder is listed again
        if (closed.Position is > 0)
            _resume.Exact = closed.Position;
        _awaitingPlay = closed.AwaitingPlay;
        _queueResume.ReachedEnd = closed.Ended;
        return true;
    }

    /// <summary>The way back, on Home, in History and in both menus.</summary>
    private void ShowParked(bool onPage)
    {
        ShowWaitingBar(onPage);
        ParkedLane? parked = _lanes.Parked;
        ReturnMenuItem.Visibility = ReturnMoreItem.Visibility = VisIf(parked is not null);
        ParkedBar.Visibility = VisIf(onPage && parked is not null);
        if (parked is null)
            return;
        string label = MediaLanes.ReturnLabel(parked.Lane);
        ReturnMenuItem.Text = ReturnMoreItem.Text = ParkedButtonText.Text = label;
        ParkedTitle.Text = parked.Title;
        ParkedTime.Text = _queueReturn.PlaceOf(parked) is { } position ? FormatPreviewTime(position) : string.Empty;
        ParkedIcon.Glyph = parked.Lane == MediaLane.Music ? "\uE8D6" : "\uE714";
        Microsoft.UI.Xaml.Controls.ToolTipService.SetToolTip(ParkedButton, MediaLanes.ReturnHint(parked.Lane));
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(ParkedButton, $"{label}: {parked.Title}");
    }
}
