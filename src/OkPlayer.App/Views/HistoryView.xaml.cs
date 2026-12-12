using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using Windows.ApplicationModel.DataTransfer;
using Windows.Foundation;
using Windows.System;

namespace OkPlayer.App.Views;

/// <summary>History grid and list share one query, day grouping and command surface.</summary>
public sealed partial class HistoryView : UserControl
{
    /// <summary>A request to play a history row: resume from the saved position, or restart from 0.</summary>
    public readonly record struct OpenRequest(string Path, bool FromStart);

    public event EventHandler<OpenRequest>? OpenRequested;
    public event EventHandler? CloseRequested;
    public event EventHandler? SettingsRequested;
    public event EventHandler? PrivacySettingsRequested;
    public event EventHandler<string>? ToastRequested;

    private readonly HistoryService _history = App.History;
    private readonly List<(HistoryRow Row, HistoryBucket Bucket)> _allRows = new();
    private string _query = string.Empty;
    private bool _suppressSearch;   // guards programmatic SearchBox.Text changes
    private bool _sawItems;         // distinguishes "first run" (never had history) from "cleared"
    private bool _reloading;        // guards against our own Remove re-triggering a full reload via Changed

    public HistoryView()
    {
        InitializeComponent();
        KeyDown += OnViewKeyDown;
        SizeChanged += (_, _) => UpdateLayoutMode();
        App.Settings.Changed += UpdateRetention;
        // Reflect out-of-band history changes (Settings "Clear history" / retention prune) while open.
        _history.Changed += OnHistoryChanged;
        Unloaded += (_, _) =>
        {
            _history.Changed -= OnHistoryChanged;
            App.Settings.Changed -= UpdateRetention;
        };
    }

    private void OnHistoryChanged()
    {
        if (_reloading)
            return; // our own Remove already updated the list in place
        DispatcherQueue.TryEnqueue(() => { if (Visibility == Visibility.Visible) Load(); });
    }

    /// <summary>(Re)populate from history. Call each time the surface is shown.</summary>
    public void Load()
    {
        _suppressSearch = true;
        SearchBox.Text = string.Empty;
        _suppressSearch = false;
        _query = string.Empty;
        UpdateRetention();

        _allRows.Clear();
        DateTime now = DateTime.Now;
        foreach (var (path, rec) in _history.All())
        {
            DateTime opened = ParseLocal(rec.LastOpenedUtc, now);
            var state = HistoryFormat.DeriveState(rec.Position, rec.Duration, rec.Finished);
            var row = new HistoryRow
            {
                Path = path,
                Title = string.IsNullOrEmpty(rec.Title) ? Path.GetFileNameWithoutExtension(path) : rec.Title!,
                Folder = HistoryFormat.FolderLabel(path),
                When = HistoryFormat.WhenLabel(opened, now),
                StateKind = state.Kind,
                StateLabel = state.Label,
                Percent = state.Percent,
                PlaceholderGradient = PosterGradient(_allRows.Count),
            };
            if (!string.IsNullOrEmpty(rec.PosterPath) && File.Exists(rec.PosterPath))
            {
                // Limit memory even when a large history uses the grid layout.
                try { row.Poster = PosterImage.Load(rec.PosterPath!, decodePixelWidth: 320); }
                catch { /* unreadable poster -> gradient */ }
            }
            _allRows.Add((row, HistoryFormat.BucketFor(opened, now)));
        }

        if (_allRows.Count > 0)
            _sawItems = true;
        UpdateLayoutMode();
        Rebuild();
        Scroll.ChangeView(null, 0, null, disableAnimation: true);
    }

    private void UpdateRetention()
    {
        int days = App.Settings.Current.HistoryRetentionDays;
        RetentionText.Text = days switch
        {
            0 => "Keep history forever",
            365 => "Keep history for one year",
            _ => $"Keep history for {days} days",
        };
    }

    private WeakReference<FrameworkElement>? _lastItem;

    private void OnRowFocus(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement item) _lastItem = new(item);
    }

    private void OnLayoutClick(object sender, RoutedEventArgs e)
    {
        UpdateLayoutMode();
        if (_lastItem is { } weak && weak.TryGetTarget(out var last))
            DispatcherQueue.TryEnqueue(() => { if (last.IsLoaded) last.StartBringIntoView(); });
    }

    private void UpdateLayoutMode()
    {
        var (columns, width) = PlayerLayout.HistoryGrid(ActualWidth);
        bool narrow = columns == 1;
        GridMode.Visibility = Vis(!narrow && _allRows.Count > 0);
        Grid.SetRow(SearchWrap, narrow ? 1 : 0);
        Grid.SetColumn(SearchWrap, narrow ? 0 : 2);
        Grid.SetColumnSpan(SearchWrap, narrow ? 4 : 1);
        SearchWrap.Width = narrow ? double.NaN : 236;
        bool tiles = !narrow && GridMode.IsChecked == true;
        foreach (var item in _allRows)
        {
            item.Row.IsGrid = tiles;
            item.Row.ItemWidth = tiles ? width : Math.Max(0, Math.Min(1008, ActualWidth) - 80);
        }
    }

    private static Visibility Vis(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;

    /// <summary>Rebuild the visible groups/state for the current query without re-reading history.</summary>
    private void Rebuild()
    {
        bool isPrivate = _history.Private;
        string q = _query.Trim();

        if (_allRows.Count == 0)
        {
            SearchWrap.Visibility = GridMode.Visibility = Visibility.Collapsed;
            PrivateBanner.Visibility = Visibility.Collapsed;
            if (_sawItems)
                ShowState("", "History cleared", "Nothing left to show. New files you open will start a fresh history.", clearButton: false);
            else
                ShowState("", "Nothing here yet", "Files you open will show up here — in progress, finished, and everything in between.", clearButton: false);
            RefreshFooter(isPrivate);
            return;
        }

        SearchWrap.Visibility = Visibility.Visible;
        PrivateBanner.Visibility = isPrivate ? Visibility.Visible : Visibility.Collapsed;

        if (q.Length > 0)
        {
            var matches = _allRows.Where(x => Match(x.Row, q)).Select(x => x.Row).ToList();
            if (matches.Count == 0)
            {
                ShowState("", "No matches", $"Nothing in your history matches “{_query.Trim()}”.", clearButton: true);
                RefreshFooter(isPrivate);
                return;
            }
            ResultsCaption.Text = $"{matches.Count} result{(matches.Count == 1 ? "" : "s")}";
            ResultsCaption.Visibility = Visibility.Visible;
            GroupsList.ItemsSource = new[] { new HistoryGroup { Header = string.Empty, ShowHeader = false, Rows = matches } };
        }
        else
        {
            ResultsCaption.Visibility = Visibility.Collapsed;
            var groups = new List<HistoryGroup>();
            foreach (HistoryBucket bucket in new[] { HistoryBucket.Today, HistoryBucket.Yesterday, HistoryBucket.EarlierThisWeek, HistoryBucket.Earlier })
            {
                var rows = _allRows.Where(x => x.Bucket == bucket).Select(x => x.Row).ToList();
                if (rows.Count > 0)
                    groups.Add(new HistoryGroup { Header = HistoryFormat.BucketHeader(bucket), ShowHeader = true, Rows = rows });
            }
            GroupsList.ItemsSource = groups;
        }

        ListPanel.Visibility = Visibility.Visible;
        StateCard.Visibility = Visibility.Collapsed;
        RefreshFooter(isPrivate);
    }

    private static bool Match(HistoryRow row, string q)
        => (row.Title + " " + row.Folder).Contains(q, StringComparison.OrdinalIgnoreCase);

    private void ShowState(string glyph, string title, string body, bool clearButton)
    {
        StateIcon.Glyph = glyph;
        StateTitle.Text = title;
        StateBody.Text = body;
        StateButton.Visibility = clearButton ? Visibility.Visible : Visibility.Collapsed;
        StateCard.Visibility = Visibility.Visible;
        ListPanel.Visibility = Visibility.Collapsed;
    }

    private void RefreshFooter(bool isPrivate)
    {
        FooterPill.Text = isPrivate ? "Private mode" : "Recording history";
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
        _query = SearchBox.Text;
        Rebuild();
    }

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
    private void OnSettingsClick(object sender, RoutedEventArgs e) => SettingsRequested?.Invoke(this, EventArgs.Empty);
    private void OnRetentionClick(Microsoft.UI.Xaml.Documents.Hyperlink sender, Microsoft.UI.Xaml.Documents.HyperlinkClickEventArgs args)
        => PrivacySettingsRequested?.Invoke(this, EventArgs.Empty);

    // ---- row interaction ----

    private void OnRowClick(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { DataContext: HistoryRow row })
            Open(row, fromStart: false);
    }

    private void OnRowContextRequested(UIElement sender, ContextRequestedEventArgs e)
    {
        if ((sender as FrameworkElement)?.DataContext is not HistoryRow row)
            return;
        Point pt = e.TryGetPosition(sender, out var p) ? p : new Point(0, 0);
        ShowRowMenu(row, (FrameworkElement)sender, pt);
        e.Handled = true;
    }

    private void OnRowMenuClick(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement fe && fe.DataContext is HistoryRow row)
            ShowRowMenu(row, fe, null);
    }

    /// <summary>Swallow the surface-level right-click so the player's context menu never shows over
    /// History; rows that want a menu handle ContextRequested themselves (and mark it handled first).</summary>
    private void OnSurfaceContextRequested(UIElement sender, ContextRequestedEventArgs e) => e.Handled = true;

    private void ShowRowMenu(HistoryRow row, FrameworkElement target, Point? at)
    {
        var menu = new MenuFlyout();
        if (Application.Current.Resources.TryGetValue("OkMenuFlyoutPresenterStyle", out var style) && style is Style s)
            menu.MenuFlyoutPresenterStyle = s;

        // "Resume" only when there is somewhere to resume to (matches the design: not finished, started).
        bool resumable = row.StateKind != HistoryStateKind.Finished && row.Percent > 0;
        if (resumable)
            menu.Items.Add(MenuItem("Resume", (_, _) => Open(row, fromStart: false)));
        menu.Items.Add(MenuItem("Play from start", (_, _) => Open(row, fromStart: true)));

        menu.Items.Add(new MenuFlyoutSeparator());
        menu.Items.Add(MenuItem("Reveal in Explorer", (_, _) => Reveal(row)));
        menu.Items.Add(MenuItem("Copy path", (_, _) => CopyPath(row)));
        menu.Items.Add(new MenuFlyoutSeparator());
        menu.Items.Add(MenuItem("Remove from history", (_, _) => Remove(row)));

        if (at is { } pt)
            menu.ShowAt(target, new FlyoutShowOptions { Position = pt });
        else
            menu.ShowAt(target);
    }

    private static MenuFlyoutItem MenuItem(string text, RoutedEventHandler onClick)
    {
        var item = new MenuFlyoutItem { Text = text };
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
        ToastRequested?.Invoke(this, "Path copied");
    }

    private void Remove(HistoryRow row)
    {
        _allRows.RemoveAll(x => ReferenceEquals(x.Row, row));
        _reloading = true;
        _history.Remove(row.Path); // persists + fires Changed so the welcome recents refresh too
        _reloading = false;        // ...but our own Changed shouldn't trigger a full reload (we updated in place)
        _sawItems = true;          // a removal that empties the list reads as "cleared", not "first run"
        Rebuild();
        ToastRequested?.Invoke(this, "Removed from history");
    }

    // Soft light placeholder gradients (same band-04 palette as the welcome shelf) so a row without a
    // poster still reads as a clean card on the light Mica shell rather than a black block.
    private static readonly (string A, string B)[] PosterPalette =
    {
        ("#FFE7EEF4", "#FFCFDCE8"), ("#FFE6EEEB", "#FFCEDED7"), ("#FFEFE9E2", "#FFDBD0C4"),
        ("#FFEAEAF2", "#FFD3D3E4"), ("#FFEDEAE6", "#FFD8D0C6"),
    };

    private static Brush PosterGradient(int index)
    {
        var (a, b) = PosterPalette[index % PosterPalette.Length];
        return new LinearGradientBrush
        {
            StartPoint = new Point(0.1, 0),
            EndPoint = new Point(0.9, 1),
            GradientStops =
            {
                new GradientStop { Color = Hex(a), Offset = 0 },
                new GradientStop { Color = Hex(b), Offset = 1 },
            },
        };
    }

    private static Windows.UI.Color Hex(string s)
        => Windows.UI.Color.FromArgb(0xFF,
            Convert.ToByte(s.Substring(3, 2), 16),
            Convert.ToByte(s.Substring(5, 2), 16),
            Convert.ToByte(s.Substring(7, 2), 16));
}
