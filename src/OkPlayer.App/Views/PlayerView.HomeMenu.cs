using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using OkPlayer.App.Controls;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using Windows.Foundation;

namespace OkPlayer.App.Views;

/// <summary>The menu of the cards on Home, and where the focus goes when one of them is removed.</summary>
public sealed partial class PlayerView
{
    /// <summary>A right-click on a card, or the Menu key or Shift+F10 while it has the focus.</summary>
    private void OnHomeCardContextRequested(UIElement sender, ContextRequestedEventArgs e)
    {
        e.Handled = true; // the menu of the player stays away
        if (sender is not FrameworkElement { Tag: string path } card)
            return;
        if (e.TryGetPosition(card, out Point at))
            ShowHomeMenu(path, card, at);
        else
            ShowHomeMenu(path, e.OriginalSource as FrameworkElement ?? card, null);
    }

    private void OnHomeCardMoreClick(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: string path } button)
            ShowHomeMenu(path, button, null);
    }

    private readonly ReusedMenu _homeMenu = new(styled: true);

    private void ShowHomeMenu(string path, FrameworkElement target, Point? at)
    {
        if (Recents.FirstOrDefault(entry => entry.Path == path) is not { } card || _history.Get(path) is not { } record)
            return;
        var items = new List<MenuFlyoutItemBase>();
        HomeMenuAction? chosen = null;
        foreach (HomeMenuItem item in HomeMenu.For(path, record, App.Settings.Current.ResumePlayback,
                     MediaActive ? _currentPath : null, _lanes.Parked))
        {
            if (item.BeginsGroup)
                items.Add(new MenuFlyoutSeparator());
            items.Add(HistoryView.MenuItem(item.Text, (_, _) => chosen = item.Action));
        }
        // A menu that closes gives the focus back to the card. Only then may it move on, or it would be taken back.
        _homeMenu.Show(items, target, at, closed: () =>
        {
            if (chosen is { } action && !_viewUnloaded)
                RunHomeMenu(action, card);
        });
    }

    private void RunHomeMenu(HomeMenuAction action, RecentEntry card)
    {
        switch (action)
        {
            case HomeMenuAction.Open:
                OpenFromHome(card.Path);
                break;
            case HomeMenuAction.PlayFromStart:
                OpenFromHome(card.Path, fromStart: true);
                break;
            case HomeMenuAction.PlayNext:
                QueueNext(card.Path, card.Title);
                break;
            case HomeMenuAction.SaveVideo:
                SaveVideo(new VideoToSave(card.Path, card.Title, Live: false));
                break;
            case HomeMenuAction.ShowInHistory:
                OpenHistory();
                HistorySurface.ShowEntry(card.Path);
                break;
            case HomeMenuAction.Remove:
                RemoveFromHome(card.Path);
                break;
        }
    }

    /// <summary>"Play Next" on Home and in History: what plays goes on.</summary>
    private async void QueueNext(string path, string title)
    {
        int switches = _queueResume.PrivateSwitches;
        if (!path.Contains("://", StringComparison.Ordinal))
        {
            bool there = await Task.Run(() => File.Exists(path)); // a drive that is away takes its time
            if (_viewUnloaded)
                return;
            if (!there)
            {
                ShowToast($"\u201C{title}\u201D cannot be opened. Its folder may be away, or the file was moved.");
                return;
            }
        }
        ShowToast(AddToQueue(path, title, QueueInsertMode.PlayNext, switched: switches != _queueResume.PrivateSwitches));
    }

    /// <summary>Put a file or video into the queue of its kind.</summary>
    /// <returns>What to tell the viewer.</returns>
    private string AddToQueue(string path, string title, QueueInsertMode mode, bool switched = false)
    {
        ParkedLane? parked = _lanes.Parked;
        bool privateFile = parked is { Queue: null, Withheld: true }; // its folder was still being listed
        Playlist? front = (MediaActive || QueueWaits || _queueReturn.Front is not null) && _currentPath is { } current
            ? _playlist ?? new Playlist(new[] { current }, current, sort: false) { Repeat = _repeat, Shuffle = _shuffle } : null;
        var insertion = NextInsertion.Insert(_lanes, front, _currentPath, path, title, mode, switched);
        if (insertion.Outcome == NextInsertionOutcome.Queued)
        {
            if (IsYouTube(path))
                _playlistTitles[path] = title; // Up Next has no other name for it
            if (insertion.Waits)
            {
                if (privateFile)
                    _privateQueues.Keep(parked!.Queue);
                NameInQueue(parked!.Source, parked.Title);
            }
            else
            {
                NameInQueue(_currentPath);
                if (_playlist is null) // its folder was still being listed: the queue is what the viewer has chosen
                    _privateQueues.Listed(_playlist = front!);
                RebuildUpNext();
            }
        }
        return insertion.Message;
    }

    /// <summary>An online video that was alone in its queue gets company. Up Next, which was hidden, has no name for it
    /// but its address.</summary>
    private void NameInQueue(string? path, string? otherwise = null)
    {
        if (path is not null && IsYouTube(path) && (QueueName(path) ?? otherwise) is { Length: > 0 } name)
            _playlistTitles[path] = name;
    }

    /// <summary>Forget it. The file stays, and when it plays, it plays on.</summary>
    private void RemoveFromHome(string path)
    {
        var before = Recents.Select(entry => entry.Path).ToList();
        HistoryEditResult result = _history.Remove(path);
        ShowToast(HistoryFormat.RemovalLabel(result));
        if (result != HistoryEditResult.NotSaved)
            DispatcherQueue.TryEnqueue(() => // after OnHistoryChanged, which lists the cards again
                FocusHomeCard(HomeMenu.NeighbourOf(path, before, Recents.Select(entry => entry.Path).ToList())));
    }

    /// <summary>Focus the card of <paramref name="path"/>, wherever it is now: the large one, one of the row, or one
    /// behind "+N more". With null, what an empty Home begins with.</summary>
    private void FocusHomeCard(string? path)
    {
        if (_viewUnloaded || CurrentPage != PlayerPage.Home)
            return;
        RecentEntry? card = Recents.FirstOrDefault(entry => entry.Path == path);
        bool overflow = card is not null && OverflowRecents.Contains(card);
        if (MoreRecentsLink.Flyout.IsOpen && !overflow)
        {
            // The last row of the list is gone. The list gives the focus back when it closes, so wait for that.
            void OnClosed(object? sender, object e)
            {
                MoreRecentsLink.Flyout.Closed -= OnClosed;
                FocusHomeCard(path);
            }
            MoreRecentsLink.Flyout.Closed += OnClosed;
            MoreRecentsLink.Flyout.Hide();
            return;
        }
        if (card is null)
        {
            WelcomeCard.UpdateLayout();
            (WelcomeVariationA.Visibility == Visibility.Visible ? HomeOpenButton : FirstRunOpenButton).Focus(FocusState.Programmatic);
        }
        else if (overflow && !MoreRecentsLink.Flyout.IsOpen)
            MoreRecentsLink.Focus(FocusState.Programmatic);
        else if (overflow)
            FocusItem(OverflowRecentsList, card);
        else if (HomeLeads.FirstOrDefault() is { } lead && lead.Item == card)
            FocusItem(HomeLeadList, lead);
        else
            FocusItem(RecentsList, card);
    }

    private static void FocusItem(ItemsControl list, object item)
    {
        list.UpdateLayout(); // the card may have been listed only now
        if (list.ContainerFromItem(item) is { } container)
            (FocusManager.FindFirstFocusableElement(container) as Control)?.Focus(FocusState.Programmatic);
    }
}
