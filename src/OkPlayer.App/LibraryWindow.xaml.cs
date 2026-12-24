using System;
using System.Collections.ObjectModel;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using OkPlayer.Core.Library;
using Windows.Storage.Pickers;
using Windows.System;

namespace OkPlayer.App;

/// <summary>The viewer's own folders with videos, beside the player. It shows what <see cref="FolderLibrary"/> says.
/// Looking around changes nothing in the player; only opening a video does, through <see cref="PlayRequested"/>.</summary>
public sealed partial class LibraryWindow : Window
{
    /// <summary>With more changes than this at once a new list is faster than changing the one on screen.</summary>
    private const int ManyChanges = 400;

    private readonly FolderLibrary _library;
    private readonly ObservableCollection<LibraryFolderRow> _folders = [];
    private readonly DispatcherTimer _typing = new() { Interval = TimeSpan.FromMilliseconds(150) };
    private readonly DispatcherTimer _progress = new() { Interval = TimeSpan.FromMilliseconds(300) }; // while folders are read
    private readonly DispatcherTimer _toastTimer = new() { Interval = TimeSpan.FromSeconds(4) };
    private ObservableCollection<LibraryEntryRow> _entries = [];
    private LibraryPlace _place = new(null);
    private FolderPage? _page; // what the rows on the right were made from
    private string? _focus;    // the path of the row that gets the focus with the next page
    private bool _choosing, _listing, _listAgain, _closed;

    /// <summary>The viewer chose a video.</summary>
    public event Action<LibraryRow>? PlayRequested;

    public LibraryWindow(FolderLibrary library)
    {
        _library = library;
        InitializeComponent();
        Title = "Library";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(DragRegion);
        try { AppWindow.SetIcon(System.IO.Path.Combine(AppContext.BaseDirectory, "Assets", "OkPlayer.ico")); }
        catch (Exception ex) { Log.Exception("library window icon", ex); }
        ResizeForDpi();
        ApplyTheme();
        FolderList.ItemsSource = _folders;
        EntryList.ItemsSource = _entries;
        App.Settings.Changed += ApplyTheme;
        _library.Changed += OnLibraryChanged;
        _typing.Tick += OnTyped;
        _progress.Tick += OnProgress;
        _toastTimer.Tick += OnToastOver;
        Root.KeyDown += OnRootKeyDown;
        Closed += (_, _) =>
        {
            _closed = true;
            App.Settings.Changed -= ApplyTheme;
            _library.Changed -= OnLibraryChanged;
            _typing.Stop();
            _progress.Stop();
            _toastTimer.Stop();
        };
        Sync();
        _ = _library.ReloadAsync();
    }

    /// <summary>Say why a video did not open.</summary>
    public void Notify(string message) => ShowToast(message);

    // ---- what is shown ----

    private void OnLibraryChanged() => DispatcherQueue.TryEnqueue(Sync); // raised on any thread

    private void OnProgress(object? sender, object e) => Sync();

    private void Sync()
    {
        if (_closed)
            return;
        var folders = _library.Folders;
        bool isPrivate = _library.IsPrivate;
        bool reading = folders.Any(folder => folder.State is FolderState.Waiting or FolderState.Reading);
        BusyRing.IsActive = reading;
        if (reading)
            _progress.Start();
        else
            _progress.Stop();

        Notice.Message = _library.Problem ?? "";
        Notice.IsOpen = _library.Problem is not null;
        PrivateNote.Visibility = Show(isPrivate);
        AddButton.IsEnabled = EmptyAddButton.IsEnabled = !isPrivate;
        SearchBox.Visibility = BrowsePanel.Visibility = Show(folders.Count > 0);
        EmptyPanel.Visibility = Show(folders.Count == 0 && _library.Loaded);

        _choosing = true;
        ListSync.Apply(_folders, folders, row => row.Path, folder => folder.Path,
            folder => new LibraryFolderRow(folder), (row, folder) =>
            {
                if (row.Folder == folder)
                    return;
                row.Folder = folder;
                Name(FolderList, row);
            });
        // The first folder is open until another one is chosen, also after the open one was removed.
        if (_folders.All(row => row.Path != _place.Folder))
            _place = new LibraryPlace(folders.Count > 0 ? folders[0].Path : null, Query: _place.Query);
        FolderList.SelectedItem = _place.IsSearch ? null : _folders.FirstOrDefault(row => row.Path == _place.Folder);
        _choosing = false;
        _ = ListAsync();
    }

    /// <summary>Go somewhere else.</summary>
    /// <param name="focus">The path of the row that gets the focus, or "" for the first one.</param>
    private void Go(LibraryPlace place, string? focus = null)
    {
        (_place, _focus) = (place, focus);
        Sync();
    }

    /// <summary>List the place where the viewer is. Sorting thousands of names is done elsewhere, one list at a time.</summary>
    private async Task ListAsync()
    {
        if (_listing)
        {
            _listAgain = true;
            return;
        }
        _listing = true;
        try
        {
            do
            {
                _listAgain = false;
                LibraryPlace place = _place;
                FolderPage page = await Task.Run(() => _library.Page(place));
                if (_closed)
                    return;
                if (place == _place)
                    ShowPage(page);
                else
                    _listAgain = true;
            }
            while (_listAgain);
        }
        catch (Exception ex)
        {
            Log.Exception("library list", ex);
        }
        finally
        {
            _listing = false;
        }
    }

    private void ShowPage(FolderPage page)
    {
        bool same = _page?.Place == page.Place;
        if (same && _page!.Rows.SequenceEqual(page.Rows))
            _page = page;
        else
            ShowRows(page, same);
        if (_focus is { } wanted)
        {
            _focus = null;
            if ((_entries.FirstOrDefault(entry => entry.Row.ShownPath == wanted) ?? _entries.FirstOrDefault()) is { } target)
                Reveal(target);
        }

        var folder = _folders.FirstOrDefault(row => row.Path == page.Place.Folder)?.Folder;
        string videos = LibraryText.Videos(page.Videos);
        BackButton.Visibility = Show(!page.Place.IsSearch && page.Place.Level is not null);
        if (page.Place.IsSearch)
        {
            PageTitle.Text = $"Videos with \u201C{page.Place.Query.Trim()}\u201D";
            PageDetail.Text = videos;
        }
        else
        {
            string path = page.Place.Level ?? page.Place.Folder ?? "";
            PageTitle.Text = page.Place.Level is null ? folder?.Name ?? "" : System.IO.Path.GetFileName(path);
            PageDetail.Text = page.Videos > 0 ? $"{videos} \u00B7 {path}" : path;
        }
        ToolTipService.SetToolTip(PageDetail, PageDetail.Text);
        SetText(PageEmpty, page.Rows.Count > 0 || folder is null ? ""
            : page.Place.IsSearch ? "No matching videos"
            : LibraryText.Empty(folder.State));
        PageEmpty.Visibility = Show(PageEmpty.Text.Length > 0);
    }

    private void ShowRows(FolderPage page, bool same)
    {
        string? chosen = same ? (EntryList.SelectedItem as LibraryEntryRow)?.Row.Key : null;
        bool focused = HasFocus(EntryList);
        _page = page;
        int added = page.Rows.Count - _entries.Count;
        if (same && Math.Abs(added) <= ManyChanges)
        {
            ListSync.Apply(_entries, page.Rows, row => row.Row.Key, row => row.Key,
                row => new LibraryEntryRow(row), (row, next) =>
                {
                    if (row.Row == next)
                        return;
                    row.Row = next;
                    Name(EntryList, row);
                });
        }
        else
        {
            EntryList.ItemsSource = _entries = new(page.Rows.Select(row => new LibraryEntryRow(row)));
            if (chosen is not null)
                EntryList.SelectedItem = _entries.FirstOrDefault(row => row.Row.Key == chosen);
        }
        if (!focused || _focus is not null || HasFocus(EntryList))
            return;
        if (EntryList.SelectedItem is LibraryEntryRow selected)
            Reveal(selected);
        else
            EntryList.Focus(FocusState.Programmatic); // it was on a row that is gone
    }

    /// <summary>Bring a row into view, and the keyboard to it.</summary>
    private void Reveal(LibraryEntryRow row)
    {
        EntryList.SelectedItem = row;
        EntryList.ScrollIntoView(row);
        EntryList.UpdateLayout(); // or a row far down has no container yet
        (EntryList.ContainerFromItem(row) as Control)?.Focus(FocusState.Programmatic);
    }

    private bool HasFocus(ListView list)
    {
        var part = Root.XamlRoot is { } root ? FocusManager.GetFocusedElement(root) as DependencyObject : null;
        while (part is not null && !ReferenceEquals(part, list))
            part = Microsoft.UI.Xaml.Media.VisualTreeHelper.GetParent(part);
        return part is not null;
    }

    private void OnRowShown(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (!args.InRecycleQueue)
            AutomationProperties.SetName(args.ItemContainer, args.Item?.ToString() ?? "");
    }

    /// <summary>What a screen reader says about a row that is on screen may be different now.</summary>
    private static void Name(ListView list, object row)
    {
        if (list.ContainerFromItem(row) is { } container)
            AutomationProperties.SetName(container, row.ToString());
    }

    // ---- look around ----

    private void OnFolderChosen(object sender, SelectionChangedEventArgs e)
    {
        if (_choosing || FolderList.SelectedItem is not LibraryFolderRow row)
            return;
        ClearSearch();
        Go(new LibraryPlace(row.Path));
    }

    /// <summary>A click on the folder that is open leads back to where it begins.</summary>
    private void OnFolderTapped(object sender, TappedRoutedEventArgs e)
    {
        if (_place.Level is not null && (e.OriginalSource as FrameworkElement)?.DataContext is LibraryFolderRow row && row.Path == _place.Folder)
            Go(new LibraryPlace(row.Path));
    }

    private void ClearSearch()
    {
        _typing.Stop();
        SearchBox.Text = "";
    }

    private void OnSearchChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        if (args.Reason != AutoSuggestionBoxTextChangeReason.UserInput)
            return;
        _typing.Stop();
        _typing.Start();
    }

    private void OnTyped(object? sender, object e)
    {
        _typing.Stop();
        Go(_place with { Query = SearchBox.Text }); // without a search the viewer is back where it began
    }

    private void OnBack(object sender, RoutedEventArgs e) => Back();

    /// <summary>One level up, with the focus on the folder that was left.</summary>
    private bool Back()
    {
        if (_folders.FirstOrDefault(row => row.Path == _place.Folder) is not { } folder || _place.Up(folder.Folder.Shown) is not { } above)
            return false;
        Go(above, focus: _place.Level);
        return true;
    }

    private void Open(LibraryRow row)
    {
        switch (row.Kind)
        {
            case LibraryRowKind.Folder:
                Go(_place with { Level = row.ShownPath }, focus: "");
                break;
            case LibraryRowKind.Video:
                PlayRequested?.Invoke(row);
                break;
            default:
                ShowToast($"\u201C{row.Name}\u201D did not open. {row.Detail}.");
                break;
        }
    }

    private void OnEntryDoubleTapped(object sender, DoubleTappedRoutedEventArgs e)
    {
        if ((e.OriginalSource as FrameworkElement)?.DataContext is LibraryEntryRow row)
            Open(row.Row);
    }

    // Before KeyDown: the list keeps Enter for itself.
    private void OnEntryKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Back)
            e.Handled = Back();
        else if (e.Key == VirtualKey.Enter && e.OriginalSource is ListViewItem { Content: LibraryEntryRow row })
        {
            e.Handled = true;
            Open(row.Row);
        }
    }

    // ---- the list of folders ----

    private void OnFolderKeyDown(object sender, KeyRoutedEventArgs e)
    {
        // Enter on the button of a row is a click on that button.
        if (e.OriginalSource is not ListViewItem { Content: LibraryFolderRow row })
            return;
        if (e.Key == VirtualKey.Delete)
        {
            e.Handled = true;
            _ = RemoveAsync(row.Path);
        }
        else if (e.Key == VirtualKey.Enter)
        {
            e.Handled = true;
            ClearSearch();
            Go(new LibraryPlace(row.Path), focus: "");
        }
    }

    private void OnRemoveRow(object sender, RoutedEventArgs e)
    {
        if ((sender as FrameworkElement)?.Tag is string path)
            _ = RemoveAsync(path);
    }

    private async Task RemoveAsync(string path)
    {
        if (_library.IsPrivate)
        {
            ShowToast("Folders cannot be removed in a private session.");
            return;
        }
        int at = _folders.TakeWhile(row => row.Path != path).Count();
        string name = _folders.ElementAtOrDefault(at)?.Title ?? path;
        string? next = (_folders.ElementAtOrDefault(at + 1) ?? _folders.ElementAtOrDefault(at - 1))?.Path;
        bool wasOpen = _place.Folder == path;
        string? problem = await _library.RemoveAsync(path);
        if (_closed)
            return;
        ShowToast(problem ?? $"\u201C{name}\u201D is no longer in the library. Its files stay where they are.");
        if (problem is null && wasOpen && next is not null)
            Go(new LibraryPlace(next, Query: _place.Query)); // the one beside it, not the first of the list
        FocusFolder(problem is null ? next : path);
    }

    /// <summary>The row that had the focus is gone. The list makes its rows a moment later.</summary>
    private void FocusFolder(string? path) => DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
    {
        if (_closed)
            return;
        if (_folders.Count == 0)
        {
            EmptyAddButton.Focus(FocusState.Programmatic);
            return;
        }
        Control? item = null;
        if ((_folders.FirstOrDefault(row => row.Path == path) ?? FolderList.SelectedItem) is { } row)
        {
            FolderList.ScrollIntoView(row);
            FolderList.UpdateLayout(); // or a row far down has no container yet
            item = FolderList.ContainerFromItem(row) as Control;
        }
        (item ?? FolderList).Focus(FocusState.Programmatic);
    });

    private async void OnAddFolder(object sender, RoutedEventArgs e)
    {
        try
        {
            var picker = new FolderPicker { SuggestedStartLocation = PickerLocationId.VideosLibrary };
            picker.FileTypeFilter.Add("*"); // the picker refuses to open without one
            WinRT.Interop.InitializeWithWindow.Initialize(picker, WinRT.Interop.WindowNative.GetWindowHandle(this));
            if (await picker.PickSingleFolderAsync() is not { } picked || _closed)
                return;
            string? problem = await _library.AddAsync(picked.Path);
            if (_closed)
                return;
            if (problem is not null)
            {
                ShowToast(problem);
                return;
            }
            ClearSearch();
            if (_library.Folders is { Count: > 0 } folders)
                Go(new LibraryPlace(folders[^1].Path)); // the new one is the last
        }
        catch (Exception ex)
        {
            Log.Exception("library folder picker", ex);
            ShowToast("The folder could not be added.");
        }
    }

    private void OnRefresh(object sender, RoutedEventArgs e) => _ = _library.ReloadAsync();

    // ---- window ----

    private void OnRootKeyDown(object sender, KeyRoutedEventArgs e)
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
            _ = _library.ReloadAsync();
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
