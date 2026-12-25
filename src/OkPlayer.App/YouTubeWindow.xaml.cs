using System;
using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.WindowsRuntime;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media.Imaging;
using OkPlayer.App.Controls;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage.Streams;
using Windows.System;

namespace OkPlayer.App;

/// <summary>Search YouTube, look through channels and the viewer's own lists, and pick something to play. It shows
/// what <see cref="YouTubeBrowser"/> says. Only the subscriptions need an account.</summary>
public sealed partial class YouTubeWindow : Window
{
    private static readonly (YouTubeStatusFilter Value, string Label)[] Statuses =
    [
        (YouTubeStatusFilter.Unwatched, "Unwatched"), (YouTubeStatusFilter.InProgress, "In Progress"),
        (YouTubeStatusFilter.Viewed, "Viewed"), (YouTubeStatusFilter.All, "All"),
    ];

    private static readonly (YouTubeLiveMode Value, string Label)[] LiveModes =
    [
        (YouTubeLiveMode.Separate, "Separate"), (YouTubeLiveMode.Hide, "Hide"), (YouTubeLiveMode.Inline, "Mix"),
    ];

    private static readonly (YouTubeDurationFilter Value, string Label)[] Durations =
    [
        (YouTubeDurationFilter.Any, "All lengths"), (YouTubeDurationFilter.QuickUnder10M, "Under 10 minutes"),
        (YouTubeDurationFilter.Standard10To30M, "10 to 30 minutes"), (YouTubeDurationFilter.DeepDiveOver30M, "Over 30 minutes"),
    ];

    private static readonly (YouTubeSortMode Value, string Label)[] Sorts =
    [
        (YouTubeSortMode.ForMe, "For Me"), (YouTubeSortMode.Newest, "Newest"), (YouTubeSortMode.Oldest, "Oldest"),
        (YouTubeSortMode.DurationAsc, "Shortest"), (YouTubeSortMode.DurationDesc, "Longest"), (YouTubeSortMode.Viewed, "Viewed"),
    ];

    private readonly YouTubeBrowser _browser;
    private readonly YouTubePictures _pictures = new();
    private readonly ObservableCollection<YouTubeRow> _videos = new();
    private readonly ObservableCollection<YouTubeSideRow> _side = new();
    private readonly DispatcherTimer _toastTimer = new() { Interval = TimeSpan.FromSeconds(4) };
    private (string Feed, bool Private)? _shown; // the list the rows belong to
    private bool _showingFilters;                // the boxes move because the state did
    private bool _closed;

    /// <summary>The viewer picked a video.</summary>
    public event Action<YouTubeCard>? PlayRequested;

    /// <summary>The viewer wants a video at the end of Up Next. <see cref="Notify"/> tells what came of it.</summary>
    public event Action<YouTubeCard>? QueueRequested;

    /// <summary>The viewer entered the address of a playlist. It opens in the player.</summary>
    public event Action<string>? PlaylistRequested;

    /// <summary>The lists it shows, for the player to say what was watched.</summary>
    internal YouTubeBrowser Browser => _browser;

    /// <param name="directory">Where the viewer's lists are kept.</param>
    public YouTubeWindow(string directory, bool isPrivate)
    {
        _browser = new YouTubeBrowser(privateSession => new YouTubePage(directory, privateSession), isPrivate,
            account: YouTubeSignIn.Account);
        InitializeComponent();
        Title = "YouTube";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(DragRegion);
        ResizeForDpi();
        Side.ItemsSource = _side;
        Videos.ItemsSource = _videos;
        _showingFilters = true;
        StatusBox.ItemsSource = Labels(Statuses);
        LiveBox.ItemsSource = Labels(LiveModes);
        DurationBox.ItemsSource = Labels(Durations);
        SortBox.ItemsSource = Labels(Sorts);
        _showingFilters = false;
        ApplyTheme();
        App.Settings.Changed += ApplyTheme;
        YouTubeSignIn.Account.Replaced += OnAccountReplaced;
        _browser.Changed += Sync;
        _browser.Notified += ShowToast;
        _pictures.Loaded += OnPictureLoaded;
        _toastTimer.Tick += OnToastOver;
        Root.KeyDown += OnRootKeyDown;
        Root.Loaded += (_, _) => SearchBox.Focus(FocusState.Programmatic);
        Closed += (_, _) =>
        {
            _closed = true;
            App.Settings.Changed -= ApplyTheme;
            YouTubeSignIn.Account.Replaced -= OnAccountReplaced;
            _toastTimer.Stop();
            Log.Step("close: the lists of the YouTube window");
            _browser.Dispose();
            Log.Step("close: its pictures");
            _pictures.Dispose();
            Log.Step("close: the YouTube window is gone");
        };
        Sync();
        _ = _browser.RefreshAsync();
    }

    /// <summary>The private session was switched on or off in the player.</summary>
    public void PrivateChanged(bool isPrivate)
    {
        _pictures.Clear();
        _ = _browser.SetPrivateAsync(isPrivate);
    }

    // Raised on the thread that signed in or out.
    private void OnAccountReplaced() => DispatcherQueue.TryEnqueue(() =>
    {
        if (_closed)
            return;
        _pictures.Clear();
        _ = _browser.AccountReplacedAsync();
    });

    /// <summary>What came of something the viewer asked for here.</summary>
    public void Notify(string message) => ShowToast(message);

    private static string[] Labels<T>((T Value, string Label)[] choices) => [.. choices.Select(choice => choice.Label)];

    private void Sync()
    {
        if (_closed)
            return;
        bool moved = _shown != (_browser.Feed, _browser.IsPrivate);
        _shown = (_browser.Feed, _browser.IsPrivate);
        if (moved)
            SearchBox.Text = _browser.Text;
        bool usable = _browser.CoreProblem is null;
        SearchBox.IsEnabled = usable;
        SearchButton.IsEnabled = _browser.CanSearch;
        RefreshButton.IsEnabled = usable && _browser.CanReload && !_browser.Busy;
        UndoItem.IsEnabled = _browser.Page?.CanUndo == true;
        HideKeywordItem.IsEnabled = _browser.Writable;

        PageTitle.Text = _browser.IsSearch ? "Search" : _browser.Page?.Title ?? "YouTube";
        Banner.Text = _browser.Banner ?? "";
        Banner.Visibility = Show(_browser.Banner is not null);
        TopicBar.Visibility = Show(_browser.IsSearch);
        TopicText.Text = $"YouTube results for \u201C{_browser.Query}\u201D";
        TopicButton.Content = _browser.Page?.SavedTopic == true ? "Remove Topic" : "Save Topic";
        TopicButton.IsEnabled = _browser.Writable;

        SyncFilters();
        SyncSide();
        SyncVideos(moved);
        SyncMessages();
    }

    private void SyncMessages()
    {
        var placeholder = _browser.Placeholder;
        bool waiting = _browser.Waiting;
        Placeholder.Visibility = Show(placeholder is not null);
        PlaceholderRing.IsActive = placeholder is not null && waiting;
        PlaceholderRing.Visibility = Show(PlaceholderRing.IsActive);
        SetText(PlaceholderTitle, placeholder?.Title ?? "");
        PlaceholderHint.Text = placeholder?.Hint ?? "";
        PlaceholderHint.Visibility = Show(PlaceholderHint.Text.Length > 0);
        // The filters can hide a whole page of a list that goes on.
        string? connect = _browser.ConnectLabel;
        PlaceholderButton.Content = connect ?? (_browser.Error is not null ? "Try again" : "Load More");
        PlaceholderButton.Visibility = Show(placeholder is not null && !waiting
            && (connect is not null || _browser.Error is not null || _browser.CanLoadMore));
        BusyRing.IsActive = _browser.Busy && placeholder is null;

        // With videos on screen the reason goes above them.
        string? notice = _browser.CoreProblem ?? (placeholder is null ? _browser.Error : null);
        Notice.Message = notice ?? "";
        Notice.IsOpen = notice is not null;
        NoticeRetryButton.Content = connect ?? "Try again";
        NoticeRetryButton.Visibility = Show(_browser.CoreProblem is null);
        MoreButton.Content = _browser.CanShowMore ? "Show More" : "Load More";
        MoreButton.IsEnabled = _browser.CanShowMore || !_browser.Busy;
        MoreButton.Visibility = Show(placeholder is null && (_browser.CanShowMore || _browser.CanLoadMore));
    }

    private readonly Windows.UI.ViewManagement.UISettings _ui = new();

    private void OnHeaderSizeChanged(object sender, SizeChangedEventArgs e)
    {
        bool own = YouTubeText.TitleNeedsARow(Header.ActualWidth, HeaderControls.ActualWidth, _ui.TextScaleFactor);
        Grid.SetRow(HeaderControls, own ? 1 : 0);
        Grid.SetColumn(HeaderControls, own ? 0 : 1);
        Grid.SetColumnSpan(HeaderControls, own ? 2 : 1);
        Grid.SetColumnSpan(PageTitle, own ? 2 : 1);
        Header.RowSpacing = own ? 8 : 0;
    }

    private void SyncFilters()
    {
        bool ready = _browser.Page is not null;
        SideButton.IsEnabled = StatusBox.IsEnabled = FiltersButton.IsEnabled = SortBox.IsEnabled = ready;
        var prefs = _browser.Page?.Prefs;
        bool side = prefs?.RailVisible != false && _browser.CoreProblem is null;
        Side.Visibility = Show(side);
        SideButton.IsChecked = side;
        if (prefs is null)
            return;
        _showingFilters = true;
        StatusBox.SelectedIndex = Array.FindIndex(Statuses, choice => choice.Value == prefs.StatusFilter);
        LiveBox.SelectedIndex = Array.FindIndex(LiveModes, choice => choice.Value == prefs.LiveMode);
        DurationBox.SelectedIndex = Array.FindIndex(Durations, choice => choice.Value == prefs.DurationFilter);
        SortBox.SelectedIndex = Array.FindIndex(Sorts, choice => choice.Value == prefs.SortMode);
        ShortsBox.IsChecked = prefs.HideShorts;
        _showingFilters = false;
    }

    private void SyncSide()
    {
        var links = _browser.Links;
        var wanted = new List<YouTubeSideRow>();
        AddSection("Feeds", "feeds");
        AddSection("Groups & Topics", "groups", "topics");
        AddSection("Pinned", "pinned");
        AddSection("All Channels", "channels");
        ListSync.Apply(_side, wanted, row => row.Key, row => row.Key, row => row, (row, next) =>
        {
            if (next.Link is { } link)
                row.Update(link);
            NameContainer(Side, row);
        });
        // A pinned channel is listed twice: keep the row that was clicked.
        if ((Side.SelectedItem as YouTubeSideRow)?.Link?.Id != _browser.Feed)
            Side.SelectedItem = _side.FirstOrDefault(row => row.Link?.Id == _browser.Feed);

        void AddSection(string heading, params string[] sections)
        {
            var rows = links.Where(link => sections.Contains(link.Section)).Select(YouTubeSideRow.Of).ToList();
            if (rows.Count == 0)
                return;
            wanted.Add(YouTubeSideRow.Of(heading));
            wanted.AddRange(rows);
        }
    }

    private void SyncVideos(bool moved)
    {
        if (moved || _browser.Page is null)
            _videos.Clear(); // another list starts from its top, and one of a former account goes at once
        if (_browser.Page is not { } page)
            return;
        bool writable = page.Writable;
        var wanted = page.Items.Select(card => YouTubeRow.Of(card, writable)).ToList();
        if (page.Live.Count > 0)
        {
            wanted.Add(YouTubeRow.Of("Live & Premieres"));
            wanted.AddRange(page.Live.Select(card => YouTubeRow.Of(card, writable)));
        }
        ListSync.Apply(_videos, wanted, row => row.Key, row => row.Key, row => row, (row, next) =>
        {
            if (next.Card is not { } card)
                return;
            row.Update(card, writable);
            if (NameContainer(Videos, row))
                ShowPicture(row);
        });
    }

    /// <summary>Tell a screen reader what a row on screen now says. False when it is not on screen.</summary>
    private static bool NameContainer(ListView list, object row)
    {
        if (list.ContainerFromItem(row) is not { } container)
            return false;
        AutomationProperties.SetName(container, row.ToString());
        return true;
    }

    private void OnSideRowShown(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (!args.InRecycleQueue && args.Item is YouTubeSideRow row)
            PrepareContainer(args.ItemContainer, row, clickable: row.Link is not null);
    }

    private void OnVideoShown(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (args.InRecycleQueue || args.Item is not YouTubeRow row)
            return;
        PrepareContainer(args.ItemContainer, row, clickable: row.Card is not null);
        ShowPicture(row);
    }

    private static void PrepareContainer(Control container, object row, bool clickable)
    {
        container.IsHitTestVisible = clickable;
        container.IsTabStop = clickable;
        AutomationProperties.SetName(container, row.ToString());
        AutomationProperties.SetHeadingLevel(container, clickable ? AutomationHeadingLevel.None : AutomationHeadingLevel.Level2);
    }

    private async void ShowPicture(YouTubeRow row)
    {
        if (row is { Picture: null, Card.Thumbnail: { } address } && _pictures.Get(address) is { } picture)
            await SetPictureAsync(row, address, picture);
    }

    private async void OnPictureLoaded(string address, byte[] picture)
    {
        foreach (var row in _videos.Where(row => row.Card?.Thumbnail == address).ToList())
            await SetPictureAsync(row, address, picture);
    }

    private static async Task SetPictureAsync(YouTubeRow row, string address, byte[] picture)
    {
        try
        {
            using var stream = new InMemoryRandomAccessStream();
            await stream.WriteAsync(picture.AsBuffer());
            stream.Seek(0);
            var bitmap = new BitmapImage { DecodePixelWidth = 320 };
            await bitmap.SetSourceAsync(stream);
            if (row.Card?.Thumbnail == address)
                row.Picture = bitmap;
        }
        catch (Exception e) when (e is COMException or IOException or ArgumentException)
        {
            // Not an image Windows can read: the icon stays.
        }
    }

    private async void OnSideClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is YouTubeSideRow { Link: { } link })
            await _browser.OpenAsync(link.Id);
    }

    private void OnVideoClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is YouTubeRow { Card: { } card })
            PlayRequested?.Invoke(card);
    }

    private async void OnSearch(AutoSuggestBox sender, AutoSuggestBoxQuerySubmittedEventArgs args) => await SearchAsync();

    private async void OnSearchClick(object sender, RoutedEventArgs e) => await SearchAsync();

    private async Task SearchAsync()
    {
        if (YouTubePlaylistOpener.PageOf(SearchBox.Text) is { } playlist)
        {
            PlaylistRequested?.Invoke(playlist);
            ShowToast("Opening the playlist in the player");
            return;
        }
        _ = _browser.FilterAsync(SearchBox.Text); // the last letter may not have been reported yet
        await _browser.SearchAsync();
    }

    private async void OnSearchTextChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        if (args.Reason == AutoSuggestionBoxTextChangeReason.UserInput)
            await _browser.FilterAsync(sender.Text);
    }

    private async void OnRefresh(object sender, RoutedEventArgs e) => await _browser.ReloadAsync();

    private async void OnRetry(object sender, RoutedEventArgs e)
    {
        if (!Connect())
            await _browser.RetryAsync();
    }

    /// <summary>Open the sign-in window when that is what the button offers. The account says when it is done.</summary>
    private bool Connect()
    {
        if (_browser.ConnectLabel is null)
            return false;
        YouTubeSignIn.Show();
        return true;
    }

    private async void OnMore(object sender, RoutedEventArgs e) => await _browser.ShowMoreAsync();

    private async void OnPlaceholderClick(object sender, RoutedEventArgs e)
    {
        if (Connect())
            return;
        if (_browser.Error is not null)
            await _browser.RetryAsync();
        else
            await _browser.ShowMoreAsync();
    }

    private async void OnTopic(object sender, RoutedEventArgs e) => await _browser.ToggleTopicAsync();

    private async void OnUndo(object sender, RoutedEventArgs e) => await _browser.UndoAsync();

    private async void OnToggleSide(object sender, RoutedEventArgs e)
    {
        bool visible = SideButton.IsChecked == true;
        await _browser.SetPrefsAsync(prefs => prefs with { RailVisible = visible });
    }

    private async void OnShortsClick(object sender, RoutedEventArgs e)
    {
        bool hide = ShortsBox.IsChecked == true;
        await _browser.SetPrefsAsync(prefs => prefs with { HideShorts = hide });
    }

    private async void OnFilterChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_showingFilters || sender is not ComboBox { SelectedIndex: >= 0 and var index })
            return;
        await _browser.SetPrefsAsync(prefs =>
            ReferenceEquals(sender, StatusBox) ? prefs with { StatusFilter = Statuses[index].Value }
            : ReferenceEquals(sender, LiveBox) ? prefs with { LiveMode = LiveModes[index].Value }
            : ReferenceEquals(sender, DurationBox) ? prefs with { DurationFilter = Durations[index].Value }
            : prefs with { SortMode = Sorts[index].Value });
    }

    private async void OnHideKeyword(object sender, RoutedEventArgs e)
    {
        var word = new TextBox { PlaceholderText = "Word or phrase" };
        AutomationProperties.SetName(word, "Word or phrase");
        var dialog = new ContentDialog
        {
            Title = "Hide videos with this word or phrase", Content = word,
            PrimaryButtonText = "Hide", CloseButtonText = "Cancel", DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Root.XamlRoot, RequestedTheme = Root.ActualTheme,
        };
        try
        {
            if (await dialog.ShowAsync() == ContentDialogResult.Primary && !_closed)
                await _browser.HideKeywordAsync(word.Text);
        }
        catch (COMException)
        {
            // Another dialog is open.
        }
    }

    private static YouTubeCard? CardOf(object? source) => source switch
    {
        ContentControl { Content: YouTubeRow row } => row.Card, // the row itself, when it has the focus
        FrameworkElement { DataContext: YouTubeRow row } => row.Card,
        _ => null,
    };

    private async void OnChannelClick(object sender, RoutedEventArgs e)
    {
        if (CardOf(sender) is { ChannelId: { } channel })
            await _browser.OpenChannelAsync(channel);
    }

    private void OnLaterClick(object sender, RoutedEventArgs e) => Mark(sender, YouTubeMark.Later);

    private void OnViewedClick(object sender, RoutedEventArgs e) => Mark(sender, YouTubeMark.Viewed);

    private void OnFavoriteClick(object sender, RoutedEventArgs e) => Mark(sender, YouTubeMark.Star);

    private async void Mark(object sender, YouTubeMark mark)
    {
        if (CardOf(sender) is { } card)
            await _browser.MarkAsync(card, mark);
    }

    private void OnVideoMenuClick(object sender, RoutedEventArgs e)
    {
        if (CardOf(sender) is { } card)
            ShowVideoMenu(card, (FrameworkElement)sender, null);
    }

    /// <summary>A right click, or the menu key on a row: everything the buttons of the row do is here too.</summary>
    private void OnVideoContextRequested(UIElement sender, ContextRequestedEventArgs e)
    {
        if (e.OriginalSource is not FrameworkElement target || CardOf(target) is not { } card)
            return;
        e.Handled = true;
        ShowVideoMenu(card, target, e.TryGetPosition(target, out var point) ? point : null);
    }

    private readonly ReusedMenu _videoMenu = new();
    private readonly MenuFlyoutSubItem _groups = new() { Text = "Channel Groups" }; // it opens a menu too, so it stays as well

    private void ShowVideoMenu(YouTubeCard card, FrameworkElement target, Windows.Foundation.Point? at)
    {
        bool writable = _browser.Writable;
        var items = new List<MenuFlyoutItemBase>();
        items.Add(Item("Play", () => PlayRequested?.Invoke(card)));
        items.Add(Item("Add to Up Next", () => QueueRequested?.Invoke(card)));
        items.Add(new MenuFlyoutSeparator());
        items.Add(Toggle("Watch Later", card.Later, () => _browser.MarkAsync(card, YouTubeMark.Later)));
        items.Add(Toggle("Viewed", card.Viewed, () => _browser.MarkAsync(card, YouTubeMark.Viewed)));
        items.Add(Toggle("Favorite", card.Starred, () => _browser.MarkAsync(card, YouTubeMark.Star)));
        items.Add(Toggle("More Like This", card.Taste > 0, () => _browser.MarkAsync(card, YouTubeMark.More)));
        items.Add(Toggle("Less Like This", card.Taste < 0, () => _browser.MarkAsync(card, YouTubeMark.Less)));
        items.Add(new MenuFlyoutSeparator());
        if (card.ChannelId is { } channel)
        {
            items.Add(Item("Open Channel Videos", () => _ = _browser.OpenChannelAsync(channel)));
            items.Add(Item(card.Pinned ? "Unpin Channel" : "Pin Channel",
                () => _ = _browser.ChannelAsync(channel, YouTubeChannelAction.Pin), writable));
            items.Add(Item(card.Muted ? "Show Channel" : "Hide Channel",
                () => _ = _browser.ChannelAsync(channel, YouTubeChannelAction.Mute), writable));
            _groups.IsEnabled = writable;
            _groups.Items.Clear();
            foreach (var group in _browser.Links.Where(link => link.Section == "groups"))
                _groups.Items.Add(Toggle(group.Title, YouTubeBrowser.InGroup(card, group),
                    () => _browser.ToggleGroupAsync(channel, group)));
            if (_groups.Items.Count > 0)
                items.Add(_groups);
            items.Add(new MenuFlyoutSeparator());
        }
        items.Add(Item("Hide Video", () => _ = _browser.MarkAsync(card, YouTubeMark.Hide), writable));
        items.Add(Item("Copy Link", () => CopyLink(card)));
        _videoMenu.Show(items, target, at);

        static MenuFlyoutItem Item(string text, Action run, bool enabled = true)
        {
            var item = new MenuFlyoutItem { Text = text, IsEnabled = enabled };
            item.Click += (_, _) => run();
            return item;
        }

        ToggleMenuFlyoutItem Toggle(string text, bool on, Func<Task> run)
        {
            var item = new ToggleMenuFlyoutItem { Text = text, IsChecked = on, IsEnabled = writable };
            item.Click += (_, _) => _ = run();
            return item;
        }
    }

    private void CopyLink(YouTubeCard card)
    {
        try
        {
            var data = new DataPackage();
            data.SetText(card.Url);
            Clipboard.SetContent(data);
            ShowToast("Link copied");
        }
        catch (COMException)
        {
            ShowToast("Couldn't copy"); // another app holds the clipboard
        }
    }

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
            if (RefreshButton.IsEnabled)
                await _browser.ReloadAsync();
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
        AppWindow.Resize(new Windows.Graphics.SizeInt32((int)Math.Round(1040 * scale), (int)Math.Round(760 * scale)));
    }
}
