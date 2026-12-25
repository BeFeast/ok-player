using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Playlists;
using Windows.System;

namespace OkPlayer.App;

/// <summary>The saved playlists beside the player. It shows what <see cref="SavedPlaylists"/> says. Only Play changes
/// what the player does, through <see cref="PlayRequested"/>.</summary>
public sealed partial class PlaylistsWindow : Window
{
    private readonly SavedPlaylists _playlists;
    private readonly Func<PlayerQueue> _queue;
    private readonly DispatcherTimer _typing = new() { Interval = TimeSpan.FromMilliseconds(150) };
    private readonly DispatcherTimer _toastTimer = new() { Interval = TimeSpan.FromSeconds(4) };
    private IReadOnlyList<SavedPlaylist>? _shown;         // what the rows on the left were made from
    private IReadOnlyList<PlaylistEntry>? _shownEntries;  // and those on the right
    private IReadOnlyList<EntryState>? _shownStates;
    private ContentDialog? _dialog;
    private bool _filling, _closed;

    /// <summary>The viewer chose a playlist to play, and the entry to begin with or null.</summary>
    public event Action<SavedPlaylist, int?>? PlayRequested;

    /// <param name="queue">The queue of the player as it is now.</param>
    public PlaylistsWindow(SavedPlaylists playlists, Func<PlayerQueue> queue)
    {
        (_playlists, _queue) = (playlists, queue);
        InitializeComponent();
        Title = "Playlists";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(DragRegion);
        try { AppWindow.SetIcon(System.IO.Path.Combine(AppContext.BaseDirectory, "Assets", "OkPlayer.ico")); }
        catch (Exception ex) { Log.Exception("playlists window icon", ex); }
        ResizeForDpi();
        ApplyTheme();
        App.Settings.Changed += ApplyTheme;
        _playlists.Changed += Sync;
        _playlists.Notified += ShowToast;
        _playlists.SearchEnded += ClearSearch;
        _typing.Tick += OnTyped;
        _toastTimer.Tick += OnToastOver;
        Root.KeyDown += OnRootKeyDown;
        Closed += (_, _) =>
        {
            _closed = true;
            App.Settings.Changed -= ApplyTheme;
            _playlists.Changed -= Sync;
            _playlists.Notified -= ShowToast;
            _playlists.SearchEnded -= ClearSearch;
            _typing.Stop();
            _toastTimer.Stop();
        };
        Sync();
        _ = _playlists.ReloadAsync();
    }

    /// <summary>The private session was switched on or off in the player.</summary>
    public void PrivateChanged()
    {
        _dialog?.Hide(); // it may name what is in a playlist, and so may the message
        ToastText.Text = "";
        OnToastOver(null, EventArgs.Empty);
        _ = _playlists.PrivateChangedAsync();
    }

    /// <summary>What Play had to leave out.</summary>
    public void Notify(string message) => ShowToast(message);

    // ---- what is shown ----

    private void Sync()
    {
        if (_closed)
            return;
        bool isPrivate = _playlists.IsPrivate, busy = _playlists.Busy;
        var playlists = _playlists.Visible;
        bool searching = _playlists.Query.Length > 0 && _playlists.Playlists.Count > 0;
        bool empty = isPrivate || playlists.Count == 0;

        BusyRing.IsActive = busy;
        SearchBox.Visibility = Show(!isPrivate && _playlists.Playlists.Count > 0);
        LinkButton.Visibility = SaveButton.Visibility = Show(!isPrivate);
        LinkButton.IsEnabled = SaveButton.IsEnabled = MoreButton.IsEnabled = !busy;

        Notice.Message = _playlists.Problem ?? "";
        Notice.IsOpen = _playlists.Problem is not null;
        ReloadButton.Visibility = Show(_playlists.ReloadHelps);
        HiddenText.Text = _playlists.HiddenNote ?? "";
        HiddenText.Visibility = Show(HiddenText.Text.Length > 0);

        BrowsePanel.Visibility = Show(!empty);
        EmptyPanel.Visibility = Show(empty && (isPrivate || searching || (_playlists.Loaded && _playlists.HiddenNote is null)));
        EmptyIcon.Glyph = isPrivate ? "\uE72E" : "\uE90B";
        SetText(EmptyTitle, isPrivate ? "Playlists are hidden" : searching ? "No matching playlists" : "No saved playlists");
        EmptyText.Text = isPrivate ? "End the private session to see your saved playlists."
            : searching ? "" : "Save the current queue, or add a playlist from YouTube.";
        EmptyText.Visibility = Show(EmptyText.Text.Length > 0);

        SyncList(playlists);
        SyncDetail();
    }

    private void SyncList(IReadOnlyList<SavedPlaylist> playlists)
    {
        _filling = true;
        if (_shown is null || !_shown.SequenceEqual(playlists))
        {
            _shown = playlists;
            PlaylistList.ItemsSource = playlists.Select(playlist => new PlaylistRow(playlist)).ToList();
        }
        var chosen = (PlaylistList.ItemsSource as List<PlaylistRow>)?.Find(row => row.Playlist.Id == _playlists.Selection?.Id);
        if (!ReferenceEquals(PlaylistList.SelectedItem, chosen))
        {
            PlaylistList.SelectedItem = chosen;
            if (chosen is not null)
                PlaylistList.ScrollIntoView(chosen);
        }
        _filling = false;
    }

    private void SyncDetail()
    {
        var playlist = _playlists.Selection;
        DetailPanel.Visibility = Show(playlist is not null);
        ChooseText.Visibility = Show(playlist is null);
        OpeningRing.IsActive = _playlists.Opening is not null;
        LoadingPanel.Visibility = Show(_playlists.LoadingEntries);
        LoadingRing.IsActive = _playlists.LoadingEntries;
        if (playlist is null)
        {
            (_shownEntries, _shownStates, EntryList.ItemsSource) = (null, null, null);
            return;
        }
        var original = playlist.Content as PlaylistContent.Original;
        DetailTitle.Text = playlist.Label;
        var sources = PlaylistText.Sources(playlist);
        DetailText.Text = original is not null ? "YouTube \u00B7 Play reads the latest order from YouTube."
            : sources.Count > 1 ? $"{PlaylistText.Caption(playlist)}: {string.Join(", ", sources)}" : PlaylistText.Caption(playlist);
        LinkText.Text = original?.Url ?? "";
        LinkText.Visibility = Show(original is not null);
        ReplaceItem.Visibility = Show(original is null);

        if (!ReferenceEquals(_shownEntries, _playlists.Entries))
        {
            (_shownEntries, _shownStates) = (_playlists.Entries, null);
            EntryList.ItemsSource = _shownEntries?
                .Select((entry, index) => new PlaylistEntryRow(entry, index, canStart: original is null)).ToList();
        }
        if (!ReferenceEquals(_shownStates, _playlists.States) && EntryList.ItemsSource is List<PlaylistEntryRow> rows)
        {
            _shownStates = _playlists.States;
            foreach (var row in rows)
            {
                row.State = _shownStates?[row.Index] ?? EntryState.Unknown;
                if (EntryList.ContainerFromItem(row) is { } container)
                    AutomationProperties.SetName(container, row.ToString());
            }
        }
    }

    private void OnEntryShown(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (!args.InRecycleQueue && args.Item is PlaylistEntryRow row)
            AutomationProperties.SetName(args.ItemContainer, row.ToString());
    }

    private void OnPlaylistChosen(object sender, SelectionChangedEventArgs e)
    {
        if (!_filling)
            _playlists.Select((PlaylistList.SelectedItem as PlaylistRow)?.Playlist);
    }

    private void OnSearchChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        if (args.Reason != AutoSuggestionBoxTextChangeReason.UserInput)
            return;
        _typing.Stop();
        _typing.Start();
    }

    /// <summary>Not from <see cref="Sync"/>: the box reports what was typed only a moment later, and until then an empty
    /// search says nothing about it.</summary>
    private void ClearSearch()
    {
        _typing.Stop();
        SearchBox.Text = "";
    }

    private void OnTyped(object? sender, object e)
    {
        _typing.Stop();
        _playlists.Query = SearchBox.Text;
    }

    private async void OnReload(object sender, RoutedEventArgs e) => await _playlists.ReloadAsync();

    // ---- play ----

    private void Play(SavedPlaylist? playlist, int? start = null)
    {
        if (playlist is not null)
            PlayRequested?.Invoke(playlist, start);
    }

    private void OnPlay(object sender, RoutedEventArgs e) => Play(_playlists.Selection);

    private void OnPlayRow(object sender, RoutedEventArgs e) => Play((sender as FrameworkElement)?.Tag as SavedPlaylist);

    private void OnPlaylistDoubleTapped(object sender, DoubleTappedRoutedEventArgs e) =>
        Play(((e.OriginalSource as FrameworkElement)?.DataContext as PlaylistRow)?.Playlist);

    private void OnPlayEntry(object sender, RoutedEventArgs e)
    {
        if ((sender as FrameworkElement)?.Tag is int index)
            Play(_playlists.Selection, index);
    }

    private void OnEntryDoubleTapped(object sender, DoubleTappedRoutedEventArgs e)
    {
        if ((e.OriginalSource as FrameworkElement)?.DataContext is PlaylistEntryRow { CanStart: true } row)
            Play(_playlists.Selection, row.Index);
    }

    private void OnEntryKeyDown(object sender, KeyRoutedEventArgs e)
    {
        // Enter on the button of a row is a click on that button.
        if (e.Key != VirtualKey.Enter || e.OriginalSource is not ListViewItem { Content: PlaylistEntryRow { CanStart: true } row })
            return;
        e.Handled = true;
        Play(_playlists.Selection, row.Index);
    }

    private void OnPlaylistKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.OriginalSource is not ListViewItem { Content: PlaylistRow row })
            return;
        switch (e.Key)
        {
            case VirtualKey.Enter:
                e.Handled = true;
                Play(row.Playlist);
                break;
            case VirtualKey.F2:
                e.Handled = true;
                _ = RenameAsync(row.Playlist);
                break;
            case VirtualKey.Delete:
                e.Handled = true;
                _ = RemoveAsync(row.Playlist);
                break;
        }
    }

    // ---- save and change ----

    private async void OnSaveQueue(object sender, RoutedEventArgs e)
    {
        if (await _playlists.CaptureAsync(_queue()) is not { } queue || _closed)
            return;
        var name = NameBox(queue.Name);
        var content = new StackPanel { Spacing = 12, Width = 380 };
        content.Children.Add(Text($"Saves the current order of Up Next, {PlaylistText.Items(queue.Entries.Count)}. The files stay where they are."));
        content.Children.Add(name);
        AddLeftOut(content, queue);
        if (await AskAsync("Save queue as playlist", content, "Save", name) == ContentDialogResult.Primary)
            await _playlists.SaveCopyAsync(name.Text, queue.Entries);
    }

    private async void OnReplace(object sender, RoutedEventArgs e)
    {
        if (_playlists.Selection is not { } playlist || await _playlists.CaptureAsync(_queue()) is not { } queue || _closed)
            return;
        var content = new StackPanel { Spacing = 12, Width = 380 };
        content.Children.Add(Text(
            $"The current order of Up Next, {PlaylistText.Items(queue.Entries.Count)}, will replace the tracks in \u201C{playlist.Label}\u201D."));
        AddLeftOut(content, queue);
        if (await AskAsync("Replace saved tracks?", content, "Replace", safeDefault: true) == ContentDialogResult.Primary)
            await _playlists.ReplaceAsync(playlist, queue.Entries);
    }

    private void OnRename(object sender, RoutedEventArgs e)
    {
        if (_playlists.Selection is { } playlist)
            _ = RenameAsync(playlist);
    }

    private async Task RenameAsync(SavedPlaylist playlist)
    {
        var name = NameBox(playlist.Label);
        if (await AskAsync("Rename playlist", name, "Rename", name) == ContentDialogResult.Primary)
            await _playlists.RenameAsync(playlist, name.Text);
        FocusList();
    }

    private void OnRemove(object sender, RoutedEventArgs e)
    {
        if (_playlists.Selection is { } playlist)
            _ = RemoveAsync(playlist);
    }

    private async Task RemoveAsync(SavedPlaylist playlist)
    {
        var text = Text($"Removing \u201C{playlist.Label}\u201D keeps your media files and the original source.");
        if (await AskAsync("Remove playlist from your library?", text, "Remove", safeDefault: true) == ContentDialogResult.Primary)
            await _playlists.RemoveAsync(playlist);
        FocusList();
    }

    /// <summary>The row that had the focus may have been made again. The list makes its rows a moment later.</summary>
    private void FocusList() => DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
    {
        if (_closed || BrowsePanel.Visibility != Visibility.Visible)
            return;
        Control? row = null;
        if (PlaylistList.SelectedItem is { } chosen)
            PlaylistList.ScrollIntoView(chosen);
        PlaylistList.UpdateLayout(); // or a row far down has no container yet, and a list without rows takes no focus
        if (PlaylistList.SelectedItem is { } shown)
            row = PlaylistList.ContainerFromItem(shown) as Control;
        (row ?? PlaylistList).Focus(FocusState.Programmatic);
    });

    /// <summary>Show what a YouTube playlist holds, then save its link or a copy.</summary>
    private async void OnAddLink(object sender, RoutedEventArgs e)
    {
        var address = new TextBox { PlaceholderText = "https://www.youtube.com/playlist?list=\u2026", Header = "Link of the playlist" };
        var look = new Button { Content = "Show tracks", IsEnabled = false, CornerRadius = new CornerRadius(7) };
        var status = Text("");
        AutomationProperties.SetLiveSetting(status, AutomationLiveSetting.Polite);
        var name = NameBox("");
        var tracks = new ListView { MaxHeight = 220, SelectionMode = ListViewSelectionMode.None };
        AutomationProperties.SetName(tracks, "Tracks");
        name.Visibility = tracks.Visibility = Visibility.Collapsed;
        var content = new StackPanel { Spacing = 10, Width = 420 };
        foreach (UIElement part in new UIElement[] { address, look, status, tracks, name })
            content.Children.Add(part);
        var dialog = new ContentDialog
        {
            Title = "Add YouTube playlist", Content = content, PrimaryButtonText = "Save link", SecondaryButtonText = "Save copy",
            CloseButtonText = "Cancel", IsPrimaryButtonEnabled = false, IsSecondaryButtonEnabled = false,
        };

        CancellationTokenSource? lookup = null;
        PlaylistPage? page = null;
        void Refresh() => dialog.IsPrimaryButtonEnabled = dialog.IsSecondaryButtonEnabled =
            page is not null && !string.IsNullOrWhiteSpace(name.Text);
        void Forget()
        {
            lookup?.Cancel();
            (lookup, page) = (null, null);
            name.Visibility = tracks.Visibility = Visibility.Collapsed;
            tracks.ItemsSource = null;
            look.Content = "Show tracks";
            look.IsEnabled = !string.IsNullOrWhiteSpace(address.Text);
            Refresh();
        }
        async Task LookAsync()
        {
            if (lookup is not null)
            {
                Forget(); // the button says Stop
                SetText(status, "");
                return;
            }
            Forget();
            if (!look.IsEnabled)
                return;
            var mine = lookup = new CancellationTokenSource();
            look.Content = "Stop";
            SetText(status, "Reading the playlist on YouTube\u2026");
            try
            {
                var found = await _playlists.LookUpAsync(address.Text, mine.Token);
                if (mine.IsCancellationRequested)
                    return;
                page = found;
                tracks.ItemsSource = found.Entries.Select((entry, index) => $"{index + 1}. {entry.Label}").ToList();
                name.Text = found.Name;
                name.Visibility = tracks.Visibility = Visibility.Visible;
                SetText(status, $"{PlaylistText.Items(found.Entries.Count)}. The link follows changes on YouTube. A copy keeps this order.");
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (PlaylistProblem problem)
            {
                SetText(status, problem.Message);
            }
            lookup = null;
            look.Content = "Show tracks";
            Refresh();
        }
        address.TextChanged += (_, _) => { Forget(); SetText(status, ""); };
        address.KeyDown += (_, args) =>
        {
            if (args.Key != VirtualKey.Enter)
                return;
            args.Handled = true;
            if (lookup is null)
                _ = LookAsync();
        };
        look.Click += (_, _) => _ = LookAsync();
        name.TextChanged += (_, _) => Refresh();
        dialog.Opened += (_, _) => address.Focus(FocusState.Programmatic);

        var answer = await ShowAsync(dialog);
        lookup?.Cancel();
        if (page is null || _closed)
            return;
        if (answer == ContentDialogResult.Primary)
            await _playlists.SaveLinkAsync(name.Text, page);
        else if (answer == ContentDialogResult.Secondary)
            await _playlists.SaveCopyAsync(name.Text, page.Entries);
    }

    private static TextBox NameBox(string name)
    {
        var box = new TextBox { Header = "Name", Text = name, MaxLength = 512 };
        AutomationProperties.SetName(box, "Playlist name");
        return box;
    }

    private static TextBlock Text(string text) => new() { Text = text, TextWrapping = TextWrapping.Wrap };

    /// <summary>Name what cannot be saved, before anything is.</summary>
    private static void AddLeftOut(StackPanel content, CapturedQueue queue)
    {
        if (queue.LeftOut.Count == 0)
            return;
        content.Children.Add(Text($"{PlaylistText.Items(queue.LeftOut.Count)} cannot be saved and will be left out:"));
        var rows = new StackPanel { Spacing = 8 };
        foreach (var item in queue.LeftOut.Take(100))
        {
            var row = new StackPanel();
            row.Children.Add(new TextBlock { Text = item.Title, TextTrimming = TextTrimming.CharacterEllipsis });
            row.Children.Add(new TextBlock { Text = item.Reason, TextWrapping = TextWrapping.Wrap, FontSize = 12, Opacity = 0.7 });
            rows.Children.Add(row);
        }
        if (queue.LeftOut.Count > 100)
            rows.Children.Add(Text($"and {queue.LeftOut.Count - 100} more"));
        content.Children.Add(new ScrollViewer { Content = rows, MaxHeight = 180, IsTabStop = true });
    }

    /// <param name="name">A name that has to be there, and that has the focus.</param>
    /// <param name="safeDefault">Enter cancels.</param>
    private async Task<ContentDialogResult> AskAsync(
        string title, UIElement content, string action, TextBox? name = null, bool safeDefault = false)
    {
        var dialog = new ContentDialog
        {
            Title = title, Content = content, PrimaryButtonText = action, CloseButtonText = "Cancel",
            DefaultButton = safeDefault ? ContentDialogButton.Close : ContentDialogButton.Primary,
        };
        if (name is not null)
        {
            dialog.IsPrimaryButtonEnabled = !string.IsNullOrWhiteSpace(name.Text);
            name.TextChanged += (_, _) => dialog.IsPrimaryButtonEnabled = !string.IsNullOrWhiteSpace(name.Text);
            dialog.Opened += (_, _) =>
            {
                name.Focus(FocusState.Programmatic);
                name.SelectAll();
            };
        }
        return await ShowAsync(dialog);
    }

    private async Task<ContentDialogResult> ShowAsync(ContentDialog dialog)
    {
        if (_dialog is not null || _closed || _playlists.IsPrivate)
            return ContentDialogResult.None;
        (dialog.XamlRoot, dialog.RequestedTheme) = (Root.XamlRoot, Root.ActualTheme);
        _dialog = dialog;
        try
        {
            var answer = await dialog.ShowAsync();
            return _closed ? ContentDialogResult.None : answer;
        }
        catch (COMException)
        {
            return ContentDialogResult.None; // another dialog is open
        }
        finally
        {
            _dialog = null;
        }
    }

    // ---- window ----

    private async void OnRootKeyDown(object sender, KeyRoutedEventArgs e)
    {
        bool control = Microsoft.UI.Input.InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Control)
            .HasFlag(Windows.UI.Core.CoreVirtualKeyStates.Down);
        if (control && e.Key == VirtualKey.F)
        {
            e.Handled = true;
            SearchBox.Focus(FocusState.Keyboard);
        }
        else if (e.Key == VirtualKey.F5)
        {
            e.Handled = true;
            await _playlists.ReloadAsync();
        }
    }

    private void ShowToast(string message)
    {
        if (_closed)
            return;
        Toast.Visibility = Visibility.Visible;
        ToastText.Text = "";
        SetText(ToastText, message);
        _toastTimer.Stop();
        _toastTimer.Start();
    }

    private void OnToastOver(object? sender, object e)
    {
        _toastTimer.Stop();
        Toast.Visibility = Visibility.Collapsed;
    }

    /// <summary>Change a text that a screen reader should read out by itself.</summary>
    private static void SetText(TextBlock block, string text)
    {
        if (block.Text == text)
            return;
        block.Text = text;
        if (text.Length > 0)
            FrameworkElementAutomationPeer.CreatePeerForElement(block)?.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
    }

    private void ApplyTheme() => AccentManager.ApplyTo(this);

    private static Visibility Show(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    private void ResizeForDpi()
    {
        uint dpi = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this));
        double scale = dpi > 0 ? dpi / 96.0 : 1;
        AppWindow.Resize(new Windows.Graphics.SizeInt32((int)Math.Round(980 * scale), (int)Math.Round(680 * scale)));
    }
}
