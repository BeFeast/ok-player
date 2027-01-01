using System;
using System.Collections.ObjectModel;
using System.Linq;
using Microsoft.UI.Xaml;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.App.Views;

/// <summary>Home and History beside the video: the card Home leads with, going there while media plays on, and
/// the way back.</summary>
public sealed partial class PlayerView
{
    private const double HomeButtonWidth = 46;
    private const double CaptionStripWidth = 138;

    private readonly HomeNavigation _navigation = new();
    private bool _queueStep;    // OpenMedia opens an entry of the queue in front
    private (Playlist List, int Index, int Direction)? _openingQueueRow;

    /// <summary>The card Home leads with; empty when there is no history. A list so that the template binds it.</summary>
    public ObservableCollection<HomeLeadEntry> HomeLeads { get; } = new();

    /// <summary>The window is the small always-on-top player, too small for Home. Set by the host.</summary>
    internal bool InMiniPlayer { get; set; }

    private bool _historyOpen => _navigation.HistoryOpen;
    private bool MediaActive => Vm.HasMedia || _loading;
    private PlayerPage CurrentPage => _navigation.Page(Vm.HasMedia, _loading);
    private bool OnVideo => CurrentPage == PlayerPage.Video;

    /// <summary>Show the page the navigation is on. Playback is not touched: the video plane keeps drawing while
    /// it is collapsed, as it does behind the audio card.</summary>
    private PlayerPage ApplyPage()
    {
        PlayerPage page = CurrentPage;
        bool canReturn = _navigation.CanReturn(Vm.HasMedia, _loading);
        WelcomeCard.Visibility = VisIf(page == PlayerPage.Home);
        HistorySurface.Visibility = VisIf(page == PlayerPage.History);
        VideoBackdrop.Visibility = VisIf(page == PlayerPage.Video);
        LoadingOverlay.Visibility = VisIf(page == PlayerPage.Loading);
        Microsoft.UI.Xaml.Controls.Canvas.SetZIndex(TitleChrome, page == PlayerPage.Loading ? 1 : 0); // or the overlay dims its buttons and takes their clicks

        BottomChrome.Visibility = VisIf(page == PlayerPage.Video); // unseen elsewhere, but Tab would still go through it
        if (page != PlayerPage.Home)
        {
            MoreRecentsLink.Flyout.Hide(); // one of its rows led away
            LeaveJellyfinShelf();
        }

        ActiveVideoBar.Visibility = VisIf(canReturn);
        ReturnButtonText.Text = HomeLead.ReturnLabel(_currentPath);
        ShowParked(page is PlayerPage.Home or PlayerPage.History);

        // The button only works outside the drag region, so that one gives way while it is there.
        HomeButton.Visibility = VisIf(page == PlayerPage.Video);
        TitleDragRegion.Margin = new Thickness(page == PlayerPage.Video ? HomeButtonWidth : 0, 0, CaptionStripWidth, 0);
        return page;
    }

    /// <summary>The bars must not cover the end of the page. They grow with their number, their text, its size and a
    /// narrow window.</summary>
    private void OnReturnBarsSizeChanged(object sender, SizeChangedEventArgs e)
    {
        double inset = HomeNavigation.InsetFor(e.NewSize.Height);
        VariationAScroll.Margin = WelcomeFirstRun.Margin = new Thickness(0, 0, 0, inset);
        HistorySurface.BottomInset = inset;
        Thickness panel = ChaptersPanel.Margin;
        ChaptersPanel.Margin = new Thickness(panel.Left, panel.Top, panel.Right, HomeNavigation.PanelInsetFor(e.NewSize.Height));
    }

    private void OnHomeClick(object sender, RoutedEventArgs e)
    {
        if (CurrentPage == PlayerPage.Home)
            return;
        LeaveVideo();
        _navigation.ShowHome(MediaActive);
        ApplyMediaPresence();
        Focus(FocusState.Programmatic);
    }

    private void OnReturnToVideoClick(object sender, RoutedEventArgs e) => ReturnToVideo();

    private void OnReturnBarPlayClick(object sender, RoutedEventArgs e) => Vm.TogglePlay();

    private void ReturnToVideo()
    {
        _navigation.ReturnToVideo();
        ApplyMediaPresence();
        Focus(FocusState.Programmatic);
    }

    /// <summary>Before Home or History takes the window from the video.</summary>
    private void LeaveVideo()
    {
        if (!OnVideo)
            return;
        SaveProgress(); // Home leads with the latest item, which is this one
        if (_panelOpen)
            TogglePanel(); // the panel belongs to the video
        CloseInFocus(); // so does this one, and it is drawn above Home and History
        if (InMiniPlayer)
            MiniPlayerRequested?.Invoke(this, EventArgs.Empty);
    }

    /// <summary>Open an item of Home or History. The one that is loaded already is shown where it is, and the one
    /// that is parked comes back, unless the user asked for its start.</summary>
    private void OpenFromHome(string path, bool fromStart = false)
    {
        if (!fromStart && MediaActive && HomeLead.IsSameMedia(path, _currentPath))
        {
            Choose(); // a playlist that is still being read does not replace it
            ChosenAgain(path);
            ReturnToVideo();
        }
        else if (!fromStart && _lanes.Parked is { } parked && HomeLead.IsSameMedia(path, parked.Source))
            _ = ReturnToParkedAsync(chosen: true); // with its queue
        else
            OpenMedia(path, fromStart);
    }

    /// <summary>The viewer chose what is open, and it goes on where it is. That counts as opening it, also when it was removed
    /// from History meanwhile, or is of a private session that is over.</summary>
    /// <returns>Whether it was private and is not any more.</returns>
    private bool ChosenAgain(string path)
    {
        bool wasPrivate = _history.IsPrivate(path);
        _history.ChosenAgain(path);
        ReleaseQueue();
        MediaControlMetadataChanged?.Invoke(this, EventArgs.Empty); // it may have a name again
        return wasPrivate && !_history.IsPrivate(path);
    }

    /// <summary>The same for a title in front that waits.</summary>
    private bool ChosenWaiting(string row)
    {
        bool wasPrivate = _history.IsPrivate(row);
        _history.Chosen(row);
        ReleaseQueue();
        return wasPrivate && !_history.IsPrivate(row);
    }

    private void ReleaseQueue()
    {
        if (_queueReturn.ChosenAnew(_lanes.Active))
            _privateQueues.Release(_playlist);
        if (_playlist is not { } queue || (queue.Repeat, queue.Shuffle) == (_repeat, _shuffle))
            return;
        (_repeat, _shuffle) = (queue.Repeat, queue.Shuffle); // without what the private session had set
        RebuildUpNext(); // and the buttons
    }

    /// <summary>Play an item of the playlist, also after a file that has played out and left the player paused.</summary>
    /// <param name="keepPage">The playlist chose it, not a click on it.</param>
    private void PlayFromPlaylist(string path, bool keepPage, (Playlist List, int Index, int Direction)? row = null)
    {
        if (JellyfinPlayback.IsStream(path))
        {
            _ = ReopenJellyfinAsync(path, keepPage, row); // the address opened once already
            return;
        }
        if (keepPage)
        {
            OpenFromPlaylist(path, row: row);
        }
        else
        {
            _queueStep = true;
            try { OpenMedia(path); }
            finally { _queueStep = false; }
        }
        Vm.Play();
    }

    /// <summary>Open another item of the playlist. Someone who is on Home or History stays there.</summary>
    private void OpenFromPlaylist(string path, double? startAt = null, (Playlist List, int Index, int Direction)? row = null)
    {
        _queueStep = true;
        _openingQueueRow = row;
        try { _opens.OpenOnPage(keepsPage: true, () => OpenMedia(path, startAt: startAt)); }
        finally
        {
            _openingQueueRow = null;
            _queueStep = false;
        }
    }

    private void OnHomeLeadClick(object sender, RoutedEventArgs e)
    {
        if (HomeLeads.FirstOrDefault() is { } shown)
            OpenFromHome(shown.Item.Path);
    }

    /// <summary>Project the latest item, the first of <see cref="Recents"/>, to the large card.</summary>
    private void RefreshHomeLead()
    {
        HomeLeadEntry? lead = null;
        if (Recents.FirstOrDefault() is { } item && _history.Get(item.Path) is { } record)
            lead = new HomeLeadEntry(item, HomeLead.For(item.Path, record, item.TimeLeft,
                App.Settings.Current.ResumePlayback, MediaActive ? _currentPath : null));
        HomeLeadEntry? shown = HomeLeads.FirstOrDefault();
        if (ReferenceEquals(shown?.Item, lead?.Item) && shown?.Lead == lead?.Lead)
            return; // drawing it again would make the poster flicker
        HomeLeads.Clear();
        if (lead is not null)
            HomeLeads.Add(lead);
    }
}
