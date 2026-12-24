using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using Windows.ApplicationModel.DataTransfer;
using Windows.Foundation;
using Windows.System;

namespace OkPlayer.App.Views;

/// <summary>The full History surface (Claude Design "OK Player — History"): a canvas-takeover idle state
/// listing everything ever opened, grouped by day, with search, per-row resume/remove and the welcome
/// footer reused with its left slot flipped. Reads <see cref="App.History"/>; raises events the host
/// (<see cref="PlayerView"/>) turns into opens, a close, or Settings navigation.</summary>
public sealed partial class HistoryView : UserControl
{
    /// <summary>A request to play a history row: resume from the saved position, or restart from 0.</summary>
    public readonly record struct OpenRequest(string Path, bool FromStart);

    public event EventHandler<OpenRequest>? OpenRequested;
    public event EventHandler? CloseRequested;
    public event EventHandler? SettingsRequested;
    public event EventHandler<string>? ToastRequested;
    public event Action<HistoryRow>? SaveVideoRequested;
    public event Action<HistoryRow>? PlayNextRequested;

    /// <summary>Something to read for longer than usual.</summary>
    internal event Action<string, TimeSpan>? LongToastRequested;

    /// <summary>Closes the file at this path if it plays; see <see cref="HistoryTrash"/>.</summary>
    internal Func<string, Func<bool>?>? ClosePlayback { get; set; }

    /// <summary>Takes a file that is in the Recycle Bin out of the queues.</summary>
    internal Action<string>? DropFromQueues { get; set; }

    private readonly HistoryService _history = App.History;
    private readonly List<(HistoryRow Row, HistoryBucket Bucket)> _allRows = new();
    private readonly HistorySelection _selection = new(); // the filter and the search
    private bool _suppressSearch;   // guards programmatic SearchBox.Text changes
    private bool _sawItems;         // distinguishes "first run" (never had history) from "cleared"
    private bool _reloading;        // guards against our own Remove re-triggering a full reload via Changed
    private HistoryLayout _layout;
    private string? _revealed;      // the entry "Show in History" led to, marked until History is opened again
    private IReadOnlyList<HistoryGroup> _groups = Array.Empty<HistoryGroup>(); // as they are listed
    private bool _dialogOpen;       // a Find or Remove question is on screen; a second one can't open

    public HistoryView()
    {
        InitializeComponent();
        KeyDown += OnViewKeyDown;
        // Reflect out-of-band history changes (Settings "Clear history" / retention prune) while open.
        _history.Changed += OnHistoryChanged;
        _history.AvailabilityChanged += OnAvailabilityChanged;
        App.Settings.Changed += OnSettingsChanged; // how long history is kept
        App.Karaoke.FinishedChanged += MarkKaraoke;
        Unloaded += (_, _) => // shared instance outlives the view
        {
            _history.Changed -= OnHistoryChanged;
            _history.AvailabilityChanged -= OnAvailabilityChanged;
            App.Settings.Changed -= OnSettingsChanged;
            App.Karaoke.FinishedChanged -= MarkKaraoke;
        };
    }

    /// <summary>Room the host needs at the bottom, above the footer.</summary>
    internal double BottomInset
    {
        set => Scroll.Margin = new Thickness(0, 0, 0, value);
    }

    private void OnSettingsChanged() => DispatcherQueue.TryEnqueue(() => RefreshFooter(_history.Private));

    /// <summary>The private session began or ended while History is shown.</summary>
    internal void PrivateChanged()
    {
        if (Visibility == Visibility.Visible)
            Refresh();
    }

    private void OnHistoryChanged()
    {
        if (_reloading)
            return; // our own Remove already updated the list in place
        DispatcherQueue.TryEnqueue(() => { if (Visibility == Visibility.Visible) Refresh(); });
    }

    /// <summary>A background look found a file gone or back. Rows change in place; the list is rebuilt only
    /// where the filter depends on it.</summary>
    private void OnAvailabilityChanged() => DispatcherQueue.TryEnqueue(() =>
    {
        foreach (var (row, _) in _allRows)
            row.Availability = _history.Availability(row.Path);
        LookForPosters(again: true); // a drive may be back
        if (_selection.Filter == HistoryFilter.Missing)
            Rebuild();
        else
            RefreshFilter();
    });

    /// <summary>(Re)populate from history. Call each time the surface is shown.</summary>
    public void Load()
    {
        _suppressSearch = true;
        SearchBox.Text = string.Empty;
        _suppressSearch = false;
        _selection.Reset();
        SearchClear.Visibility = Visibility.Collapsed; // OnSearchChanged is suppressed above, so clear it here
        _revealed = null;
        _layout = HistoryLayouts.Of(App.Settings.Current);

        Refresh();
        Scroll.ChangeView(null, 0, null, disableAnimation: true);
    }

    /// <summary>Mark an entry, scroll to it and focus it. Call it after <see cref="Load"/>, which has cleared the search
    /// and the filter, so that nothing hides the entry.</summary>
    internal void ShowEntry(string path)
    {
        _revealed = path;
        foreach (var (row, _) in _allRows)
            row.Revealed = HomeLead.IsSameMedia(row.Path, path);
        // Once the page is laid out, and what led here has let go of the focus.
        DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
        {
            if (FocusRow(_allRows.FirstOrDefault(x => x.Row.Revealed).Row) is { } element)
                element.StartBringIntoView(new BringIntoViewOptions { AnimationDesired = false, VerticalAlignmentRatio = 0.5 });
        });
    }

    /// <returns>What shows the row, or null when nothing does.</returns>
    private FrameworkElement? FocusRow(HistoryRow? row)
    {
        if (Visibility != Visibility.Visible || row is null || ElementOf(row) is not { } element)
            return null;
        (FocusManager.FindFirstFocusableElement(element) as Control)?.Focus(FocusState.Programmatic);
        return element;
    }

    /// <summary>The entries on the page, in their order.</summary>
    private List<HistoryRow> ShownRows() =>
        ListPanel.Visibility == Visibility.Visible ? _groups.SelectMany(group => group.Rows).ToList() : [];

    /// <summary>An entry went, and the focus with it. Its neighbour gets it, not whatever comes first in the
    /// window.</summary>
    /// <param name="before">The entries that were on the page.</param>
    private void FocusNeighbourOf(string removed, IReadOnlyList<string> before) =>
        DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () => // the list is rebuilt first
        {
            List<HistoryRow> after = ShownRows();
            string? next = HomeMenu.NeighbourOf(removed, before, after.Select(row => row.Path).ToList());
            FocusRow(after.FirstOrDefault(row => row.Path == next));
        });

    /// <summary>What shows a row, in the list or among the cards. The cards are made only near the visible part, so
    /// this one is made now.</summary>
    private FrameworkElement? ElementOf(HistoryRow row)
    {
        ItemsControl list = _layout == HistoryLayout.Grid ? CardGroupsList : GroupsList;
        list.UpdateLayout();
        int group = _groups.ToList().FindIndex(x => x.Rows.Contains(row));
        if (group < 0 || list.ContainerFromIndex(group) is not { } container
            || VisualTreeHelper.GetChildrenCount(container) == 0 || VisualTreeHelper.GetChild(container, 0) is not Panel panel)
            return null;
        if (panel.Children.OfType<ItemsControl>().FirstOrDefault() is { } rows)
            return rows.ContainerFromItem(row) as FrameworkElement;
        var card = panel.Children.OfType<ItemsRepeater>().FirstOrDefault()?
            .GetOrCreateElement(_groups[group].Rows.ToList().IndexOf(row)) as FrameworkElement;
        card?.UpdateLayout();
        return card;
    }

    /// <summary>Re-read history, keeping the search and the filter, and have the files looked at again.</summary>
    private void Refresh()
    {
        _allRows.Clear();
        DateTime now = DateTime.Now;
        foreach (var (path, rec) in _history.All())
        {
            DateTime opened = ParseLocal(rec.LastOpenedUtc, now);
            var state = HistoryFormat.DeriveState(path, rec.Position, rec.Duration, rec.Finished);
            var row = new HistoryRow
            {
                Path = path,
                Title = string.IsNullOrEmpty(rec.Title) ? Path.GetFileNameWithoutExtension(path) : rec.Title!,
                Folder = HistoryFormat.FolderLabel(path),
                When = HistoryFormat.WhenLabel(opened, now),
                StateKind = state.Kind,
                StateLabel = state.Label,
                Percent = state.Percent,
                PlaceholderGradient = AccentManager.PosterPlaceholderBrush(_allRows.Count),
                AllowFind = !_history.Private,
                Availability = _history.Availability(path),
                Revealed = HomeLead.IsSameMedia(path, _revealed),
            };
            if (!string.IsNullOrEmpty(rec.PosterPath) && File.Exists(rec.PosterPath))
            {
                // Decode to ~thumbnail size, not the poster's native frame size — a long history would
                // otherwise hold hundreds of full-res bitmaps for 64px rows.
                try { row.Poster = PosterImage.Load(rec.PosterPath!, decodePixelWidth: PosterWidth); }
                catch { /* unreadable poster -> gradient */ }
            }
            _allRows.Add((row, HistoryFormat.BucketFor(opened, now)));
        }

        if (_allRows.Count > 0)
            _sawItems = true;
        LookForPosters(again: true);
        Rebuild();
        _history.CheckFiles();
        MarkKaraoke();
    }

    /// <summary>Rebuild the visible groups/state for the current query without re-reading history.</summary>
    private void Rebuild()
    {
        bool isPrivate = _history.Private;
        RefreshFilter();
        RefreshLayoutSwitch();
        bool searching = _selection.IsSearching;
        MissingBar.Visibility = _selection.Filter == HistoryFilter.Missing && !searching ? Visibility.Visible : Visibility.Collapsed;
        SearchWrap.Visibility = _allRows.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        PrivateBanner.Visibility = _allRows.Count > 0 && isPrivate ? Visibility.Visible : Visibility.Collapsed;
        RefreshFooter(isPrivate);

        var shown = _allRows.Where(x => _selection.Shows(x.Row.Entry)).ToList();
        if (shown.Count == 0)
        {
            ShowNothing(_selection.Nothing(_allRows.Count, _sawItems));
            return;
        }

        if (searching)
        {
            var matches = shown.Select(x => x.Row).ToList();
            ResultsCaption.Text = $"{matches.Count} result{(matches.Count == 1 ? "" : "s")}";
            ResultsCaption.Visibility = Visibility.Visible;
            ShowGroups(new[] { new HistoryGroup { Header = string.Empty, ShowHeader = false, Rows = matches } });
        }
        else
        {
            ResultsCaption.Visibility = Visibility.Collapsed;
            var groups = new List<HistoryGroup>();
            foreach (HistoryBucket bucket in new[] { HistoryBucket.Today, HistoryBucket.Yesterday, HistoryBucket.EarlierThisWeek, HistoryBucket.Earlier })
            {
                var rows = shown.Where(x => x.Bucket == bucket).Select(x => x.Row).ToList();
                if (rows.Count > 0)
                    groups.Add(new HistoryGroup { Header = HistoryFormat.BucketHeader(bucket), ShowHeader = true, Rows = rows });
            }
            ShowGroups(groups);
        }

        ListPanel.Visibility = Visibility.Visible;
        StateCard.Visibility = Visibility.Collapsed;
    }

    /// <summary>Fill the list or the cards, whichever the user chose, and empty the other.</summary>
    private void ShowGroups(IReadOnlyList<HistoryGroup> groups)
    {
        _groups = groups;
        bool grid = _layout == HistoryLayout.Grid;
        GroupsList.ItemsSource = grid ? null : groups;
        CardGroupsList.ItemsSource = grid ? groups : null;
        GroupsList.Visibility = grid ? Visibility.Collapsed : Visibility.Visible;
        CardGroupsList.Visibility = grid ? Visibility.Visible : Visibility.Collapsed;
        LookForPosters();
    }

    private void RefreshLayoutSwitch()
    {
        bool grid = _layout == HistoryLayout.Grid;
        LayoutSwitch.Visibility = _allRows.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        ListLayoutActive.Visibility = grid ? Visibility.Collapsed : Visibility.Visible;
        GridLayoutActive.Visibility = grid ? Visibility.Visible : Visibility.Collapsed;
        AutomationProperties.SetItemStatus(ListLayoutButton, grid ? string.Empty : "Selected");
        AutomationProperties.SetItemStatus(GridLayoutButton, grid ? "Selected" : string.Empty);
    }

    private void OnListLayoutClick(object sender, RoutedEventArgs e) => SetLayout(HistoryLayout.List);
    private void OnGridLayoutClick(object sender, RoutedEventArgs e) => SetLayout(HistoryLayout.Grid);

    private void SetLayout(HistoryLayout layout)
    {
        if (!HistoryLayouts.Choose(App.Settings, layout))
            return;
        _layout = layout;
        Refresh(); // the posters are decoded for the size they are shown at
        Scroll.ChangeView(null, 0, null, disableAnimation: true);
    }

    /// <summary>The buttons of the filters. Missing is offered while any file is missing; when the last one is found or
    /// removed, the list goes back to all.</summary>
    private void RefreshFilter()
    {
        int missing = _allRows.Count(x => x.Row.IsMissing);
        _selection.Settle(_allRows.Count, missing);
        if (missing == 0 && XamlRoot is not null && ReferenceEquals(FocusManager.GetFocusedElement(XamlRoot), MissingFilter))
            AllFilter.Focus(FocusState.Programmatic); // the button goes, and the focus would go with it
        FilterBar.Visibility = _allRows.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        MissingFilter.Visibility = missing > 0 ? Visibility.Visible : Visibility.Collapsed;
        MarkFilter(HistoryFilter.All, AllFilter, AllFilterActive);
        MarkFilter(HistoryFilter.Videos, VideosFilter, VideosFilterActive);
        MarkFilter(HistoryFilter.YouTube, YouTubeFilter, YouTubeFilterActive);
        MarkFilter(HistoryFilter.Audio, AudioFilter, AudioFilterActive);
        MarkFilter(HistoryFilter.Finished, FinishedFilter, FinishedFilterActive);
        MarkFilter(HistoryFilter.Missing, MissingFilter, MissingFilterActive);
        MissingFilterText.Text = $"Missing {missing}";
        AutomationProperties.SetName(MissingFilter, $"Show missing {missing}");
        MissingBarTitle.Text = missing == 1 ? "1 file is no longer where you opened it"
            : $"{missing} files are no longer where you opened them";
        RemoveMissingButton.Content = missing == 1 ? "Remove…" : $"Remove All {missing}…";
    }

    private void MarkFilter(HistoryFilter filter, Button button, Border active)
    {
        bool selected = _selection.Filter == filter;
        active.Visibility = selected ? Visibility.Visible : Visibility.Collapsed;
        AutomationProperties.SetItemStatus(button, selected ? "Selected" : string.Empty);
    }

    private void OnFilterClick(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: string name } && Enum.TryParse(name, out HistoryFilter filter))
            SetFilter(filter);
    }

    /// <summary>Left and Right go from filter to filter; Space or Enter chooses, and Tab goes on as well.</summary>
    private void OnFilterKeyDown(object sender, KeyRoutedEventArgs e)
    {
        int step = e.Key == VirtualKey.Left ? -1 : e.Key == VirtualKey.Right ? 1 : 0;
        var buttons = FilterBar.Children.OfType<Button>().Where(button => button.Visibility == Visibility.Visible).ToList();
        int at = buttons.FindIndex(button => ReferenceEquals(button, e.OriginalSource));
        if (step == 0 || at < 0)
            return;
        if (at + step >= 0 && at + step < buttons.Count)
            buttons[at + step].Focus(FocusState.Keyboard);
        e.Handled = true;
    }

    /// <summary>The way out of a filter that lists nothing. The search stays.</summary>
    private void OnShowAllClick(object sender, RoutedEventArgs e)
    {
        AllFilter.Focus(FocusState.Programmatic); // the button that was pressed goes
        SetFilter(HistoryFilter.All);
    }

    private void SetFilter(HistoryFilter filter)
    {
        if (_selection.Filter == filter)
            return;
        _selection.Filter = filter;
        Rebuild();
        Scroll.ChangeView(null, 0, null, disableAnimation: true);
    }

    private void ShowNothing(HistoryNothing nothing)
    {
        StateIcon.Glyph = _allRows.Count > 0 ? "\uE721" : _sawItems ? "\uE73E" : "\uE81C";
        StateTitle.Text = nothing.Title;
        StateBody.Text = nothing.Body;
        StateClearSearch.Visibility = nothing.OffersClearSearch ? Visibility.Visible : Visibility.Collapsed;
        StateShowAll.Visibility = nothing.OffersShowAll ? Visibility.Visible : Visibility.Collapsed;
        StateCard.Visibility = Visibility.Visible;
        ListPanel.Visibility = Visibility.Collapsed;
    }

    private void RefreshFooter(bool isPrivate)
    {
        string kept = HistoryFormat.RetentionLabel(App.Settings.SavedRetentionDays);
        RetentionText.Text = kept;
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(RetentionLink, kept);
        EndCapText.Text = $"End of history · {kept}";
        FooterPill.Text = HistoryFormat.RecordingLabel(isPrivate);
        FooterDot.Opacity = isPrivate ? 0.4 : 1.0;
    }

    private static DateTime ParseLocal(string iso, DateTime fallback)
        => DateTime.TryParse(iso, CultureInfo.InvariantCulture, DateTimeStyles.RoundtripKind, out var t)
            ? t.ToLocalTime() : fallback;

    // ---- search ----

    private void OnSearchChanged(object sender, TextChangedEventArgs e)
    {
        if (_suppressSearch)
            return;
        _selection.Query = SearchBox.Text;
        ShowSearchClear();
        Rebuild();
    }

    private void OnSearchFocusChanged(object sender, RoutedEventArgs e) => ShowSearchClear();

    /// <summary>The text box has a cross of its own while it is focused.</summary>
    private void ShowSearchClear() => SearchClear.Visibility =
        SearchBox.Text.Length > 0 && SearchBox.FocusState == FocusState.Unfocused ? Visibility.Visible : Visibility.Collapsed;

    private void OnSearchKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key != VirtualKey.Escape)
            return;
        if (!string.IsNullOrEmpty(SearchBox.Text))
            SearchBox.Text = string.Empty;       // first Esc clears the query
        else
            CloseRequested?.Invoke(this, EventArgs.Empty); // a second Esc closes History
        e.Handled = true;
    }

    private void OnClearSearchClick(object sender, RoutedEventArgs e)
    {
        SearchBox.Text = string.Empty;
        SearchBox.Focus(FocusState.Programmatic);
    }

    private void OnViewKeyDown(object sender, KeyRoutedEventArgs e)
    {
        var focused = FocusManager.GetFocusedElement(XamlRoot) as FrameworkElement;
        bool inSearch = ReferenceEquals(focused, SearchBox);
        if (e.Key == (VirtualKey)0xBF && !inSearch && SearchWrap.Visibility == Visibility.Visible) // "/" focuses search
        {
            SearchBox.Focus(FocusState.Programmatic);
            e.Handled = true;
        }
        else if (e.Key == VirtualKey.Escape && !inSearch)
        {
            CloseRequested?.Invoke(this, EventArgs.Empty);
            e.Handled = true;
        }
    }

    // ---- navigation / footer ----

    private void OnBackClick(object sender, RoutedEventArgs e) => CloseRequested?.Invoke(this, EventArgs.Empty);
    private void OnFooterLeftClick(object sender, RoutedEventArgs e) => CloseRequested?.Invoke(this, EventArgs.Empty);
    private void OnSettingsClick(object sender, RoutedEventArgs e) => SettingsRequested?.Invoke(this, EventArgs.Empty);
    private void OnRetentionClick(object sender, RoutedEventArgs e) => SettingsRequested?.Invoke(this, EventArgs.Empty);

    // ---- row interaction ----

    /// <summary>The row an element of the list or the grid belongs to. Both templates put it in Tag:
    /// ItemsRepeater, unlike ItemsControl, sets no DataContext on a template that uses x:Bind.</summary>
    private static HistoryRow? RowOf(object sender) => (sender as FrameworkElement)?.Tag as HistoryRow;

    private void OnRowPointerEntered(object sender, PointerRoutedEventArgs e)
    {
        if (RowOf(sender) is { } row)
            row.Hovered = true;
    }

    private void OnRowPointerExited(object sender, PointerRoutedEventArgs e)
    {
        if (RowOf(sender) is { } row)
            row.Hovered = false;
    }

    private void OnRowTapped(object sender, TappedRoutedEventArgs e)
    {
        if (RowOf(sender) is not { } row)
            return;
        if (row.IsAvailable)
        {
            Open(row, fromStart: false);
            return;
        }
        ToastRequested?.Invoke(this, row.IsMissing
            ? "This file is no longer where you opened it"
            : "This file can't be reached. Connect its drive and try again");
        _history.CheckFiles(); // it may be back since the last look
    }

    private void OnRowContextRequested(UIElement sender, ContextRequestedEventArgs e)
    {
        if (RowOf(sender) is not { } row)
            return;
        Point pt = e.TryGetPosition(sender, out var p) ? p : new Point(0, 0);
        ShowRowMenu(row, (FrameworkElement)sender, pt);
        e.Handled = true;
    }

    private void OnRowMenuClick(object sender, RoutedEventArgs e)
    {
        if (RowOf(sender) is { } row)
            ShowRowMenu(row, (FrameworkElement)sender, null);
    }

    /// <summary>The overflow button opens its menu via <see cref="OnRowMenuClick"/> (Click). Swallow the
    /// Tapped that bubbles up from the same press so the row's <see cref="OnRowTapped"/> doesn't also fire and
    /// open the file — which would dismiss the just-opened menu and make the button look like it only works on
    /// right-click.</summary>
    private void OnRowMenuButtonTapped(object sender, TappedRoutedEventArgs e) => e.Handled = true;

    /// <summary>Swallow the surface-level right-click so the player's context menu never shows over
    /// History; rows that want a menu handle ContextRequested themselves (and mark it handled first).</summary>
    private void OnSurfaceContextRequested(UIElement sender, ContextRequestedEventArgs e) => e.Handled = true;

    private void ShowRowMenu(HistoryRow row, FrameworkElement target, Point? at)
    {
        MenuFlyout menu = NewMenu();
        if (row.IsMissing && row.AllowFind)
        {
            menu.Items.Add(MenuItem("Find file…", (_, _) => _ = FindAsync(row)));
            menu.Items.Add(new MenuFlyoutSeparator());
        }

        // "Resume" only when there is somewhere to resume to (matches the design: not finished, started).
        bool resumable = row.StateKind != HistoryStateKind.Finished && row.Percent > 0;
        if (resumable)
            menu.Items.Add(MenuItem("Resume", (_, _) => Open(row, fromStart: false), row.IsAvailable));
        menu.Items.Add(MenuItem("Play from start", (_, _) => Open(row, fromStart: true), row.IsAvailable));
        menu.Items.Add(MenuItem("Play Next", (_, _) => PlayNextRequested?.Invoke(row), row.IsAvailable));

        menu.Items.Add(new MenuFlyoutSeparator());
        if (row.IsOnline)
            menu.Items.Add(MenuItem("Save Video…", (_, _) => SaveVideoRequested?.Invoke(row)));
        else
            menu.Items.Add(MenuItem("Reveal in Explorer", (_, _) => Reveal(row), row.IsAvailable));
        menu.Items.Add(MenuItem(row.IsOnline ? "Copy link" : "Copy path", (_, _) => CopyPath(row)));
        menu.Items.Add(new MenuFlyoutSeparator());
        menu.Items.Add(MenuItem("Remove from history", (_, _) => Remove(row)));
        if (!row.IsOnline)
            menu.Items.Add(MenuItem("Move to Trash…", (_, _) => _ = MoveToTrashAsync(row), row.IsAvailable));

        if (at is { } pt)
            menu.ShowAt(target, new FlyoutShowOptions { Position = pt });
        else
            menu.ShowAt(target);
    }

    internal static MenuFlyout NewMenu()
    {
        var menu = new MenuFlyout();
        if (Application.Current.Resources.TryGetValue("OkMenuFlyoutPresenterStyle", out var style) && style is Style s)
            menu.MenuFlyoutPresenterStyle = s;
        return menu;
    }

    internal static MenuFlyoutItem MenuItem(string text, RoutedEventHandler onClick, bool enabled = true)
    {
        var item = new MenuFlyoutItem { Text = text, IsEnabled = enabled };
        item.Click += onClick;
        return item;
    }

    // ---- actions ----

    private void Open(HistoryRow row, bool fromStart)
        => OpenRequested?.Invoke(this, new OpenRequest(row.Path, fromStart));

    private void Reveal(HistoryRow row)
    {
        try
        {
            System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo
            {
                FileName = "explorer.exe",
                Arguments = $"/select,\"{row.Path}\"",
                UseShellExecute = true,
            });
        }
        catch { ToastRequested?.Invoke(this, "Couldn't open Explorer"); }
    }

    private void CopyPath(HistoryRow row)
    {
        var data = new DataPackage();
        data.SetText(row.Path);
        Clipboard.SetContent(data);
        ToastRequested?.Invoke(this, row.IsOnline ? "Link copied" : "Path copied");
    }

    private void Remove(HistoryRow row)
    {
        var before = ShownRows().Select(shown => shown.Path).ToList();
        _reloading = true;
        HistoryEditResult result = _history.Remove(row.Path); // fires Changed so the welcome recents refresh too
        _reloading = false;        // ...but our own Changed shouldn't trigger a full reload (we update in place)
        if (result == HistoryEditResult.NotSaved)
        {
            ToastRequested?.Invoke(this, HistoryFormat.RemovalLabel(result));
            return;
        }
        _allRows.RemoveAll(x => ReferenceEquals(x.Row, row));
        _sawItems = true;          // a removal that empties the list reads as "cleared", not "first run"
        if (_history.All().Count == _allRows.Count)
            Rebuild();
        else
            Refresh();             // the file was read only now, and there is more in it
        FocusNeighbourOf(row.Path, before);
        ToastRequested?.Invoke(this, HistoryFormat.RemovalLabel(result));
    }

    /// <summary>Ask, then move the file to the Recycle Bin and forget it. The steps are those of
    /// <see cref="HistoryTrash"/>.</summary>
    private async Task MoveToTrashAsync(HistoryRow row)
    {
        if (_dialogOpen)
            return;
        _dialogOpen = true;
        string name = Path.GetFileName(row.Path);
        try
        {
            void Failed(Exception ex) => Log.Exception("history: move to Trash", ex);
            var trash = new HistoryTrash(new RecycleBin(Failed), _history.Remove,
                path => _history.NamesOf(path).Select(of => ClosePlayback?.Invoke(of)).FirstOrDefault(back => back is not null),
                path =>
                {
                    foreach (string of in _history.NamesOf(path))
                        DropFromQueues?.Invoke(of);
                }, Failed);
            IReadOnlyList<string> before = [];
            TrashOutcome outcome = await trash.MoveAsync(row.Path, async () =>
            {
                bool move = await ConfirmTrashAsync(row.Path);
                before = ShownRows().Select(shown => shown.Path).ToList();
                return move;
            });
            if (outcome.End is TrashEnd.Moved)
            {
                _sawItems = true;
                if (SearchBox.FocusState == FocusState.Unfocused) // a file in use takes a while: the viewer may type by now
                    FocusNeighbourOf(row.Path, before);
            }
            if (HistoryTrash.Say(outcome, name) is { } message)
            {
                if (HistoryTrash.ToastTime(outcome) is { } time)
                    LongToastRequested?.Invoke(message, time);
                else
                    ToastRequested?.Invoke(this, message);
            }
            _history.CheckFiles(); // an entry that stayed may have lost its file
        }
        catch (Exception ex)
        {
            Log.Exception("history: move to Trash", ex);
            ToastRequested?.Invoke(this, $"Something went wrong with “{name}”. Look for it in its folder and in the Recycle Bin");
        }
        finally { _dialogOpen = false; }
    }

    private async Task<bool> ConfirmTrashAsync(string path)
    {
        if (Visibility != Visibility.Visible || XamlRoot is null)
            return false; // History was left while the disk was looked at
        var (title, body) = HistoryTrash.Question(path);
        var dialog = new ContentDialog
        {
            Title = title,
            Content = new TextBlock { Text = body, TextWrapping = TextWrapping.Wrap },
            PrimaryButtonText = "Move to Trash",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
            RequestedTheme = ActualTheme,
        };
        return await dialog.ShowAsync() == ContentDialogResult.Primary;
    }

    private void OnRowFindClick(object sender, RoutedEventArgs e)
    {
        if (RowOf(sender) is { } row)
            _ = FindAsync(row);
    }

    /// <summary>Ask where a missing file is now and move its entry there. The dialog opens in the closest
    /// folder that still exists.</summary>
    private async Task FindAsync(HistoryRow row)
    {
        if (_dialogOpen)
            return;
        _dialogOpen = true;
        try
        {
            string? folder = await Task.Run(() => FileCheck.ClosestFolder(row.Path));
            if (Visibility != Visibility.Visible || XamlRoot is null)
                return; // History was left meanwhile
            IntPtr hwnd = Microsoft.UI.Win32Interop.GetWindowFromWindowId(XamlRoot.ContentIslandEnvironment.AppWindowId);
            string? chosen = Win32OpenDialog.PickFile(hwnd, $"Where is “{Path.GetFileName(row.Path)}” now?", folder,
                                                      "Video and audio", MediaFormats.Extensions);
            if (chosen is null)
                return;
            string still = $"“{row.Title}” still points to the old place: ";
            ToastRequested?.Invoke(this, await _history.RelocateAsync(row.Path, chosen) switch
            {
                HistoryEditResult.Done => $"Found “{Path.GetFileName(chosen)}”",
                HistoryEditResult.NotThere => still + "the chosen file is not there",
                HistoryEditResult.NotMedia => still + "the chosen file is not a video or audio file",
                HistoryEditResult.NotSaved => still + "the history could not be saved",
                _ => "Nothing changed: the file is back", // the chosen place is the old one
            });
            _history.CheckFiles();
        }
        catch (Exception ex) { Log.Exception("history: find a missing file", ex); }
        finally { _dialogOpen = false; }
    }

    /// <summary>Ask, then forget the missing files. Exactly what was asked about goes, and only if it is
    /// still missing.</summary>
    private async void OnRemoveMissingClick(object sender, RoutedEventArgs e)
    {
        var asked = _allRows.Where(x => x.Row.IsMissing).Select(x => x.Row.Path).ToList();
        if (_dialogOpen || asked.Count == 0)
            return;
        _dialogOpen = true;
        try
        {
            var dialog = new ContentDialog
            {
                Title = asked.Count == 1 ? "Remove 1 missing file from history?" : $"Remove {asked.Count} missing files from history?",
                Content = new TextBlock
                {
                    Text = "Their saved positions and bookmarks are removed too. This can’t be undone.\n\n"
                        + "Nothing on your disk is deleted. Files on drives that aren’t connected stay in history.",
                    TextWrapping = TextWrapping.Wrap,
                },
                PrimaryButtonText = "Remove",
                CloseButtonText = "Cancel",
                DefaultButton = ContentDialogButton.Close,
                XamlRoot = XamlRoot,
                RequestedTheme = ActualTheme,
            };
            if (await dialog.ShowAsync() != ContentDialogResult.Primary)
                return;
            _sawItems = true;
            ToastRequested?.Invoke(this, await _history.RemoveMissingAsync(asked) switch
            {
                HistoryEditResult.Done => "Missing files removed from history",
                HistoryEditResult.NoAnswer => "Nothing removed: the disk did not answer in time",
                HistoryEditResult.NotSaved => "Nothing removed: the history could not be saved",
                _ => "Nothing removed: the files are back",
            });
            _history.CheckFiles();
        }
        catch (Exception ex) { Log.Exception("history: remove missing files", ex); } // e.g. another dialog is open
        finally { _dialogOpen = false; }
    }
}
