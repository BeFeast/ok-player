using System;
using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core.Jellyfin;
using Windows.System;

namespace OkPlayer.App;

/// <summary>Sign in to a Jellyfin server and pick something to play. It shows what <see cref="JellyfinService"/>
/// and <see cref="JellyfinBrowser"/> say; the account stays when the window closes.</summary>
public sealed partial class JellyfinWindow : Window
{
    /// <summary>Rows before the end of a folder at which the next page is fetched.</summary>
    private const int LoadAhead = 8;

    private readonly JellyfinService _service;
    private readonly Windows.UI.ViewManagement.UISettings _ui = new(); // the size of text
    private readonly JellyfinBrowser _browser;
    private readonly JellyfinPosters _posters;
    private readonly ObservableCollection<JellyfinRow> _rows = new();
    private JellyfinPage? _shown;                          // the page the rows belong to
    private IReadOnlyList<JellyfinSection>? _shownSections;
    private string? _coreProblem;
    private string? _error;                                // of the last sign-in or account action
    private bool _busy;
    private bool _canRetryRestore;
    private bool _closed;
    private bool _showingSync;                             // the switch moves because the state did

    /// <summary>Something is ready to play.</summary>
    public event Action<JellyfinPlayback>? PlayRequested;

    /// <summary>An album is ready to play, from the song that was clicked on.</summary>
    public event Action<JellyfinMusic>? MusicRequested;

    /// <summary>See <see cref="JellyfinBrowser.Choosing"/>.</summary>
    public event Action? Choosing;

    public JellyfinWindow(JellyfinService service, Func<bool> canPlay, Func<string> whyNot)
    {
        _service = service;
        _browser = new JellyfinBrowser(service, canPlay, whyNot);
        _posters = new JellyfinPosters(service);
        InitializeComponent();
        Title = "Jellyfin";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(DragRegion);
        ResizeForDpi();
        Rows.ItemsSource = _rows;
        PlaybackNote.Text = whyNot();
        PlaybackNote.Visibility = Show(!canPlay());
        FitSearch();
        _ui.TextScaleFactorChanged += OnTextScaleChanged;
        ApplyTheme();
        App.Settings.Changed += ApplyTheme;
        _browser.Changed += Sync;
        _browser.Choosing += () => Choosing?.Invoke();
        _service.ViewingChanged += Sync;
        _posters.Loaded += OnPosterLoaded;
        Root.KeyDown += OnRootKeyDown;
        Root.AddHandler(UIElement.PointerPressedEvent, new PointerEventHandler(OnRootPointerPressed), handledEventsToo: true);
        Closed += (_, _) =>
        {
            _closed = true;
            _ui.TextScaleFactorChanged -= OnTextScaleChanged;
            App.Settings.Changed -= ApplyTheme;
            _browser.Changed -= Sync;
            _service.ViewingChanged -= Sync;
            _posters.Loaded -= OnPosterLoaded;
            _browser.Dispose();
            _posters.Dispose();
        };
        _coreProblem = _service.CoreProblem();
        Sync();
        if (_coreProblem is null && _service.User is null)
            _ = RestoreAsync();
    }

    /// <summary>The private session was switched on or off in the player.</summary>
    public async void PrivateChanged()
    {
        if (_service.User is null)
            Sync();
        else
            await RunAsync(_service.PrivateChangedAsync);
    }

    private async Task RestoreAsync()
    {
        _canRetryRestore = false;
        await RunAsync(async () =>
        {
            try
            {
                await _service.RestoreAsync();
            }
            catch (JellyfinException e) when (e.Kind == JellyfinFailureKind.Failed)
            {
                _canRetryRestore = true;
                throw;
            }
        });
    }

    private async void OnRetryRestore(object sender, RoutedEventArgs e) => await RestoreAsync();

    private async void OnSignIn(object sender, RoutedEventArgs e) => await SignInAsync();

    private async void OnSignInKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key != VirtualKey.Enter)
            return;
        e.Handled = true;
        await SignInAsync();
    }

    private async Task SignInAsync()
    {
        if (_busy)
            return;
        string password = PasswordInput.Password;
        PasswordInput.Password = "";
        _canRetryRestore = false;
        await RunAsync(() => _service.SignInAsync(ServerBox.Text, UserBox.Text, password, RememberBox.IsChecked == true));
    }

    private async void OnSignOut(object sender, RoutedEventArgs e) => await RunAsync(_service.SignOutAsync);

    private async void OnRefresh(object sender, RoutedEventArgs e) => await RunAsync(_service.RefreshAsync);

    private async void OnSyncToggled(object sender, RoutedEventArgs e)
    {
        if (_showingSync)
            return;
        bool enable = SyncSwitch.IsOn;
        ShowSync(); // the switch shows what is saved, not what was clicked
        object? scope = _service.ConsentScope;
        if (!enable)
        {
            await SetSyncAsync(false, scope);
            return;
        }
        var dialog = new ContentDialog
        {
            Title = JellyfinText.SyncTitle, Content = new TextBlock { Text = JellyfinText.SyncDetail, TextWrapping = TextWrapping.Wrap },
            PrimaryButtonText = "Allow", CloseButtonText = "Cancel", DefaultButton = ContentDialogButton.Close,
            XamlRoot = Root.XamlRoot, RequestedTheme = Root.ActualTheme,
        };
        try
        {
            if (await dialog.ShowAsync() == ContentDialogResult.Primary && !_closed)
                await SetSyncAsync(true, scope);
        }
        catch (COMException)
        {
            // Another dialog is open.
        }
    }

    private async void OnRetrySaving(object sender, RoutedEventArgs e) => await SetSyncAsync(false, _service.ConsentScope);

    /// <summary>Not through <see cref="RunAsync"/>: stopping must not wait for another account action.</summary>
    private async Task SetSyncAsync(bool enabled, object? scope)
    {
        try
        {
            await _service.SetSyncAsync(enabled, scope);
        }
        catch (OperationCanceledException)
        {
            // Signed out meanwhile.
        }
        catch (JellyfinException e)
        {
            _error = e.Message;
            Sync();
        }
    }

    private void ShowSync()
    {
        _showingSync = true;
        SyncSwitch.IsOn = _service.SyncEnabled;
        _showingSync = false;
        SyncSwitch.IsEnabled = _service.CanChangeSync && !_service.RevokePending;
        SyncSummary.Text = _service.ReportingSummary;
        RetrySavingButton.Visibility = Show(_service.RevokePending);
        RetrySavingButton.IsEnabled = _service.CanChangeSync;
    }

    /// <summary>One account action at a time. Its failure becomes the notice.</summary>
    private async Task RunAsync(Func<Task> action)
    {
        if (_busy)
            return;
        (_busy, _error) = (true, null);
        Sync();
        try
        {
            await action();
        }
        catch (OperationCanceledException)
        {
            // Something newer took over.
        }
        catch (JellyfinException e)
        {
            _error = e.Message;
        }
        catch (Exception e)
        {
            Log.Warn($"jellyfin: {e.GetType().Name}"); // type only: a message may name the server
            _error = "Something went wrong. Try again.";
        }
        _busy = false;
        Sync();
    }

    private void Sync()
    {
        if (_closed)
            return;
        bool signedIn = _service.User is not null;
        ConnectingPanel.Visibility = Show(_busy && !signedIn);
        SignInPanel.Visibility = Show(!_busy && !signedIn);
        BrowsePanel.Visibility = Show(signedIn);
        SignInForm.Visibility = Show(_coreProblem is null);
        RetryRestoreButton.Visibility = Show(_canRetryRestore);
        bool isPrivate = App.History.Private;
        PrivateNote.Visibility = Show(isPrivate);
        RememberBox.Visibility = Show(!isPrivate);

        string? message = _coreProblem ?? _error ?? _browser.Notice ?? _service.Notice;
        Notice.Severity = _coreProblem is not null || _error is not null ? InfoBarSeverity.Error : InfoBarSeverity.Warning;
        Notice.IsClosable = _coreProblem is null;
        if (Notice.Message != (message ?? "") || message is null)
        {
            Notice.Message = message ?? "";
            Notice.IsOpen = message is not null;
        }

        if (!signedIn)
        {
            _rows.Clear();
            (_shown, _shownSections) = (null, null);
            SearchBox.Text = "";
            return;
        }
        AccountItem.Text = $"Signed in as {_service.User}";
        ShowSync();
        SyncPage(_browser.Current);
    }

    private void SyncPage(JellyfinPage page)
    {
        BackButton.Visibility = Show(_browser.CanGoBack);
        PageTitle.Text = page.Kind == JellyfinPageKind.Search ? $"Results for \u201C{page.Title}\u201D" : page.Title;
        bool moved = _shown != page;
        if (moved)
            SearchBox.Text = page.Kind == JellyfinPageKind.Search ? page.Title : "";
        if (moved || !ReferenceEquals(_shownSections, page.Sections))
        {
            ShowRows(page, moved);
            (_shown, _shownSections) = (page, page.Sections);
        }
        PageBusy.IsActive = page.Loading;
        PageMessage.Text = page.Error ?? (page.IsEmpty
            ? page.Kind == JellyfinPageKind.Search ? "Nothing found." : "There is nothing here."
            : "");
        PageMessage.Visibility = Show(PageMessage.Text.Length > 0);
        MoreButton.Content = page.Error is null ? "Show more" : "Try again";
        MoreButton.Visibility = Show(!page.Loading && (page.Error is not null || page.HasMore));
        PlacePageState();
    }

    /// <summary>What the page says of itself is below its rows, or in the middle when it has none.</summary>
    private void PlacePageState()
    {
        bool empty = _rows.Count == 0;
        if (empty == (EmptyPage.Child is not null))
            return;
        if (empty)
        {
            Rows.Footer = null; // an element has one parent
            EmptyPage.Child = PageState;
        }
        else
        {
            EmptyPage.Child = null;
            Rows.Footer = PageState;
        }
    }

    /// <summary>The words in the empty box have to fit when Windows shows text larger.</summary>
    private void FitSearch() => SearchBox.Width = JellyfinText.SearchWidth(_ui.TextScaleFactor);

    private void OnTextScaleChanged(Windows.UI.ViewManagement.UISettings sender, object args) => // on another thread
        DispatcherQueue.TryEnqueue(() =>
        {
            if (!_closed)
                FitSearch();
        });

    private void ShowRows(JellyfinPage page, bool moved)
    {
        List<JellyfinRow> rows = new();
        foreach (var section in page.Sections)
        {
            if (section.Title is { } title)
                rows.Add(JellyfinRow.Heading(title));
            rows.AddRange(section.Entries.Select(JellyfinRow.Of));
        }
        // A longer version of the same list keeps the rows that are there, and with them the scroll position.
        int kept = 0;
        if (!moved)
            while (kept < _rows.Count && kept < rows.Count
                   && ReferenceEquals(_rows[kept].Entry, rows[kept].Entry) && _rows[kept].Title == rows[kept].Title)
                kept++;
        if (kept == 0)
            _rows.Clear();
        while (_rows.Count > kept)
            _rows.RemoveAt(_rows.Count - 1);
        foreach (var row in rows.Skip(kept))
            _rows.Add(row);

        if (!moved || _rows.Count == 0)
            return;
        var anchor = page.Anchor is { } id ? _rows.FirstOrDefault(row => row.Entry?.Id == id) : null;
        Rows.UpdateLayout();
        Rows.ScrollIntoView(anchor ?? _rows[0], ScrollIntoViewAlignment.Leading);
    }

    /// <summary>Remember the row at the top before another page takes over.</summary>
    private void SaveAnchor()
    {
        if (_shown is null || Rows.ItemsPanelRoot is not ItemsStackPanel panel)
            return;
        int first = panel.FirstVisibleIndex;
        _shown.Anchor = first > 0 && first < _rows.Count
            ? _rows.Skip(first).FirstOrDefault(row => row.Entry is not null)?.Entry?.Id
            : null; // the top, with its heading
    }

    private async void OnRowClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is not JellyfinRow { Entry: { } entry })
            return;
        if (entry.Folder)
        {
            SaveAnchor();
            await _browser.OpenAsync(entry);
        }
        else if (entry.Video is { } video)
        {
            await PlayAsync(video);
        }
        else if (entry.IsSong && await _browser.PlaySongAsync(entry) is { } music && !_closed)
        {
            MusicRequested?.Invoke(music);
        }
    }

    private async Task PlayAsync(JellyfinVideo video)
    {
        var result = await _browser.PlayAsync(video);
        if (result is { Versions.Count: > 0 } && !_closed)
        {
            if (await JellyfinVersionDialog.PickAsync(video.Title, result.Versions, Root.XamlRoot, Root.ActualTheme) is not { } version || _closed)
                return;
            result = await _browser.PlayAsync(video, version.Id);
        }
        if (result?.Playback is { } playback && !_closed)
            PlayRequested?.Invoke(playback);
    }

    private void GoBack()
    {
        if (_service.User is null)
            return;
        SaveAnchor();
        _browser.GoBack();
    }

    private void OnBack(object sender, RoutedEventArgs e) => GoBack();

    private void OnRootKeyDown(object sender, KeyRoutedEventArgs e)
    {
        bool alt = Microsoft.UI.Input.InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Menu)
            .HasFlag(Windows.UI.Core.CoreVirtualKeyStates.Down);
        if (e.Key == VirtualKey.GoBack || (alt && e.Key == VirtualKey.Left))
        {
            e.Handled = true;
            GoBack();
        }
    }

    private void OnRootPointerPressed(object sender, PointerRoutedEventArgs e)
    {
        if (e.GetCurrentPoint(Root).Properties.IsXButton1Pressed)
            GoBack();
    }

    private async void OnSearch(AutoSuggestBox sender, AutoSuggestBoxQuerySubmittedEventArgs args)
    {
        SaveAnchor();
        await _browser.SearchAsync(args.QueryText);
    }

    private async void OnSearchTextChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        if (args.Reason == AutoSuggestionBoxTextChangeReason.UserInput && sender.Text.Length == 0)
            await _browser.SearchAsync(""); // cleared: return to where the search began
    }

    private async void OnMore(object sender, RoutedEventArgs e)
    {
        if (_browser.Current.Error is null)
            await _browser.LoadMoreAsync();
        else
            await _browser.RetryAsync();
    }

    private async void OnRowShown(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (args.InRecycleQueue || args.Item is not JellyfinRow row)
            return;
        args.ItemContainer.IsHitTestVisible = row.Entry is not null;
        args.ItemContainer.IsTabStop = row.Entry is not null;
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(args.ItemContainer, row.ToString());
        if (row is { Poster: null, Entry: { Artwork: true } entry } && _posters.Get(entry.Id) is { } image)
            await SetPosterAsync(row, image);
        var page = _browser.Current;
        if (page == _shown && args.ItemIndex >= _rows.Count - LoadAhead && page is { HasMore: true, Loading: false, Error: null })
            DispatcherQueue.TryEnqueue(async () => await _browser.LoadMoreAsync()); // not inside a layout pass
    }

    private async void OnPosterLoaded(string id, byte[] image)
    {
        foreach (var row in _rows.Where(row => row.Entry?.Id == id).ToList())
            await SetPosterAsync(row, image);
    }

    private static async Task SetPosterAsync(JellyfinRow row, byte[] image)
    {
        if (await PosterImage.DecodeAsync(image, 96) is { } poster)
            row.Poster = poster; // else the icon stays
    }

    private void OnNoticeClosed(InfoBar sender, InfoBarClosedEventArgs args)
    {
        if (args.Reason != InfoBarCloseReason.CloseButton)
            return;
        _error = null;
        _service.DismissNotice();
        _browser.DismissNotice();
    }

    private void ApplyTheme() => AccentManager.ApplyTo(this);

    private static Visibility Show(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    private void ResizeForDpi()
    {
        uint dpi = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this));
        double scale = dpi > 0 ? dpi / 96.0 : 1;
        AppWindow.Resize(new Windows.Graphics.SizeInt32((int)Math.Round(900 * scale), (int)Math.Round(720 * scale)));
    }
}
