using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using OkPlayer.Core.Music;
using Windows.Storage.Pickers;

namespace OkPlayer.App;

/// <summary>Browses the local music library beside the player. Looking around changes nothing in the player; only Play,
/// a double click or Enter on a song does, through <see cref="PlayRequested"/>, and the menu of a song, album or artist,
/// through <see cref="QueueRequested"/>.</summary>
public sealed partial class MusicLibraryWindow : Window
{
    private readonly MusicCatalog _music;
    private readonly DispatcherQueueTimer _progress, _typing;
    private readonly AlbumCovers<ImageSource> _covers;
    private IReadOnlyList<MusicSong> _songs = []; // as listed on the right: this is what Play queues
    private QueueOrigin _origin = QueueOrigin.Mixed; // of these songs
    private MusicLibrary? _shown;
    private bool _filling, _closed;

    /// <summary>The user chose something to play.</summary>
    public event Action<MusicQueue>? PlayRequested;

    /// <summary>The user chose songs for the music queue, while what plays goes on.</summary>
    public event Action<IReadOnlyList<MusicSong>, QueueInsertMode>? QueueRequested;

    public MusicLibraryWindow(MusicCatalog music)
    {
        _music = music;
        _covers = new AlbumCovers<ImageSource>(CoverArtService.GetLocalSidecarAsync, CoverArtService.GetEmbeddedAsync,
            path => PosterImage.Load(path, 224), () => _music.Folders.ReadOnly);
        InitializeComponent();
        Title = "Music";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(DragRegion);
        try { AppWindow.SetIcon(System.IO.Path.Combine(AppContext.BaseDirectory, "Assets", "OkPlayer.ico")); }
        catch (Exception ex) { Log.Exception("music window icon", ex); }
        ResizeForDpi();
        ApplyTheme();

        _progress = DispatcherQueue.CreateTimer();
        _progress.Interval = TimeSpan.FromMilliseconds(250);
        _progress.Tick += (_, _) => ShowProgress();
        _typing = DispatcherQueue.CreateTimer();
        _typing.Interval = TimeSpan.FromMilliseconds(150);
        _typing.IsRepeating = false;
        _typing.Tick += (_, _) => Fill();

        App.Settings.Changed += ApplyTheme;
        _music.Changed += OnMusicChanged;
        Closed += (_, _) =>
        {
            _closed = true;
            _covers.Close();
            _progress.Stop();
            _typing.Stop();
            App.Settings.Changed -= ApplyTheme;
            _music.Changed -= OnMusicChanged;
        };
        Sync();
    }

    /// <summary>Say why something could not be done, or that it was.</summary>
    public void Notify(string message, InfoBarSeverity severity = InfoBarSeverity.Warning)
    {
        Notice.IsOpen = false; // a screen reader speaks when it opens
        Notice.Message = message;
        Notice.Severity = severity;
        Notice.IsOpen = true;
    }

    /// <summary>List the album with this file, among all albums. Without one the window stays as it is.</summary>
    public void ShowAlbum(string path)
    {
        if (_music.Library.AlbumOf(path) is not { } album)
            return;
        _typing.Stop();
        ViewBar.SelectedItem = AlbumsItem;
        SearchBox.Text = ""; // the list is filled once more for this, and keeps what is chosen
        Fill(album.Id);
        if (GroupList.IsLoaded)
            RevealChosenGroup();
        else
            GroupList.Loaded += OnGroupListLoaded;
    }

    private void OnGroupListLoaded(object sender, RoutedEventArgs e)
    {
        GroupList.Loaded -= OnGroupListLoaded;
        RevealChosenGroup();
    }

    /// <summary>Bring the chosen group into view, and the keyboard to it.</summary>
    private void RevealChosenGroup() => DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, () =>
    {
        if (_closed || GroupList.SelectedItem is not { } row)
            return;
        GroupList.ScrollIntoView(row);
        GroupList.UpdateLayout(); // or a row far down has no container yet
        (GroupList.ContainerFromItem(row) as Control)?.Focus(FocusState.Programmatic);
    });

    // ---- library ----

    private MusicView CurrentView =>
        ReferenceEquals(ViewBar.SelectedItem, ArtistsItem) ? MusicView.Artists
        : ReferenceEquals(ViewBar.SelectedItem, FoldersItem) ? MusicView.Folders
        : MusicView.Albums;

    private void OnMusicChanged() => DispatcherQueue.TryEnqueue(Sync);

    private void Sync()
    {
        if (_closed)
            return;
        bool scanning = _music.Scanning;
        ScanPanel.Visibility = scanning ? Visibility.Visible : Visibility.Collapsed;
        if (scanning)
        {
            ShowProgress();
            _progress.Start();
        }
        else
        {
            _progress.Stop();
            IReadOnlyList<string> unread = _music.Unread;
            UnreadNotice.IsOpen = unread.Count > 0;
            UnreadNotice.Message = unread.Count switch
            {
                0 => "",
                1 => $"This folder could not be opened: {unread[0]}",
                _ => $"{unread.Count} folders could not be opened, among them {unread[0]}",
            };
        }
        RefreshFolders();
        if (ReferenceEquals(_shown, _music.Library))
            ShowEmpty();
        else
            Fill();
    }

    private void ShowProgress() =>
        ScanText.Text = _music.Found is > 0 and var found ? $"Looking for music\u2026 {found} files" : "Looking for music\u2026";

    /// <summary>List the groups of the view that match the search. The chosen one stays chosen.</summary>
    /// <param name="choose">The group to choose instead.</param>
    private void Fill(string? choose = null)
    {
        if (_closed)
            return;
        _shown = _music.Library;
        MusicView view = CurrentView;
        string? chosen = choose ?? (GroupList.SelectedItem as MusicGroupRow)?.Group.Id;
        string glyph = view switch { MusicView.Artists => "\uE77B", MusicView.Folders => "\uE8B7", _ => "\uE93C" };
        var rows = _shown.Groups(view, SearchBox.Text).Select(group => new MusicGroupRow(group, glyph)
        {
            Cover = view == MusicView.Albums ? _covers.Known(group) : null,
        }).ToList();
        _filling = true;
        GroupList.ItemsSource = rows;
        GroupList.SelectedItem = rows.Find(row => row.Group.Id == chosen);
        _filling = false;
        ShowEmpty();
        ShowSongs();
    }

    private void ShowEmpty()
    {
        bool empty = (GroupList.ItemsSource as List<MusicGroupRow>) is not { Count: > 0 };
        bool folders = _music.Folders.Folders.Count > 0;
        bool searching = !string.IsNullOrWhiteSpace(SearchBox.Text) && _shown is { Songs.Count: > 0 };
        BrowsePanel.Visibility = empty ? Visibility.Collapsed : Visibility.Visible;
        EmptyPanel.Visibility = empty && (searching || !folders || !_music.Scanning) ? Visibility.Visible : Visibility.Collapsed;
        EmptyAddButton.Visibility = searching || folders ? Visibility.Collapsed : Visibility.Visible;
        EmptyText.Text = searching ? "Nothing found"
            : folders ? "There is no music in your folders"
            : "Add a folder to see its albums, artists and songs here.";
    }

    /// <summary>The songs of the chosen group, or without one the songs the search found.</summary>
    private void ShowSongs()
    {
        var row = GroupList.SelectedItem as MusicGroupRow;
        string search = SearchBox.Text;
        _songs = row?.Group.Songs ?? _shown?.Find(CurrentView, search) ?? [];
        bool album = row is not null && CurrentView == MusicView.Albums;
        SongList.ItemsSource = _songs.Select(song => new MusicSongRow(song, album)).ToList();
        SongsPanel.Visibility = _songs.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        CoverFrame.Visibility = album ? Visibility.Visible : Visibility.Collapsed;
        CoverImage.Source = row?.Cover;
        if (_songs.Count == 0)
            return;
        MusicGroup listed = row?.Group ?? new MusicGroup("", $"Songs with \u201C{search.Trim()}\u201D", "", _songs);
        _origin = listed.Origin;
        SongsTitle.Text = listed.Title;
        SongsDetail.Text = listed.Detail;
        SongsDetail.Visibility = listed.Detail.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        SongsSummary.Text = listed.Summary;
        if (album && row!.Cover is null)
            _ = LoadLargeCoverAsync(row);
    }

    private void OnViewChanged(SelectorBar sender, SelectorBarSelectionChangedEventArgs args)
    {
        if (_shown is not null) // not while the window is being built
            Fill();
    }

    private void OnSearchChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        _typing.Stop();
        _typing.Start();
    }

    private void OnGroupChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_filling)
            ShowSongs();
    }

    // ---- covers ----

    private async void OnGroupShown(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (args.InRecycleQueue || args.Item is not MusicGroupRow { CoverAsked: false } row || CurrentView != MusicView.Albums)
            return;
        row.CoverAsked = true;
        // Only a picture beside the songs: taking one out of a file needs an engine, too much for every row.
        try { SetCover(row, await _covers.BesideAsync(row.Group)); }
        catch (Exception ex) { Log.Exception("music cover", ex); }
    }

    /// <summary>The cover of the open album, also from inside its first file. That one is cached on disk, so not in a
    /// private session.</summary>
    private async Task LoadLargeCoverAsync(MusicGroupRow row)
    {
        try { SetCover(row, await _covers.OpenAsync(row.Group, () => IsOpen(row.Group))); }
        catch (Exception ex) { Log.Exception("music cover", ex); }
    }

    private bool IsOpen(MusicGroup album) =>
        !_closed && CurrentView == MusicView.Albums && (GroupList.SelectedItem as MusicGroupRow)?.Group.Id == album.Id;

    private void SetCover(MusicGroupRow row, ImageSource? cover)
    {
        if (cover is null || _closed)
            return;
        row.Cover ??= cover;
        if (ReferenceEquals(GroupList.SelectedItem, row))
            CoverImage.Source = row.Cover;
    }

    // ---- play ----

    private void OnPlayAll(object sender, RoutedEventArgs e) => Play(null);

    private void OnPlaySong(object sender, RoutedEventArgs e) => Play((sender as FrameworkElement)?.Tag as MusicSong);

    private void OnSongDoubleTapped(object sender, DoubleTappedRoutedEventArgs e)
    {
        if ((e.OriginalSource as FrameworkElement)?.DataContext is MusicSongRow row)
            Play(row.Song);
    }

    private void OnSongKeyDown(object sender, KeyRoutedEventArgs e)
    {
        // Enter on the button of a row is a click on that button.
        if (e.Key != Windows.System.VirtualKey.Enter || e.OriginalSource is not ListViewItem { Content: MusicSongRow row })
            return;
        e.Handled = true;
        Play(row.Song);
    }

    private void Play(MusicSong? start)
    {
        Notice.IsOpen = false;
        if (MusicQueue.From(_songs, start, _origin) is { } queue)
            PlayRequested?.Invoke(queue);
    }

    // ---- the menu of a row: right click, a long touch, the Menu key and Shift+F10 ----

    private void OnGroupContextRequested(UIElement sender, ContextRequestedEventArgs args) =>
        ShowQueueMenu(args, row => (row as MusicGroupRow)?.Group.Songs);

    private void OnSongContextRequested(UIElement sender, ContextRequestedEventArgs args) =>
        ShowQueueMenu(args, row => row is MusicSongRow song ? [song.Song] : null);

    private void ShowQueueMenu(ContextRequestedEventArgs args, Func<object?, IReadOnlyList<MusicSong>?> songsOf)
    {
        // Asked for on any part of the row, or by the keyboard on the row or its button.
        var part = args.OriginalSource as DependencyObject;
        while (part is not null and not ListViewItem)
            part = VisualTreeHelper.GetParent(part);
        if (part is not ListViewItem row || songsOf(row.Content) is not { Count: > 0 } songs)
            return;
        args.Handled = true;
        var menu = new MenuFlyout();
        menu.Items.Add(Item("Play Next", QueueInsertMode.PlayNext));
        menu.Items.Add(Item("Add to Queue", QueueInsertMode.Append));
        var options = new FlyoutShowOptions { ShowMode = FlyoutShowMode.Standard };
        if (args.TryGetPosition(row, out Windows.Foundation.Point point)) // not from the keyboard
            options.Position = point;
        menu.ShowAt(row, options);

        MenuFlyoutItem Item(string text, QueueInsertMode mode)
        {
            var item = new MenuFlyoutItem { Text = text };
            item.Click += (_, _) => QueueRequested?.Invoke(songs, mode);
            return item;
        }
    }

    // ---- folders ----

    private void OnFoldersOpening(object? sender, object e) => RefreshFolders();

    /// <summary>Show the list of folders, and whether it can be changed now.</summary>
    public void RefreshFolders()
    {
        if (_closed)
            return;
        bool canEdit = !_music.Folders.ReadOnly;
        IReadOnlyList<string> folders = _music.Folders.Folders;
        PrivateNote.Visibility = canEdit ? Visibility.Collapsed : Visibility.Visible;
        NoFoldersNote.Visibility = folders.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        AddButton.IsEnabled = EmptyAddButton.IsEnabled = canEdit;
        RescanButton.IsEnabled = folders.Count > 0;
        FolderRows.Children.Clear();
        foreach (string folder in folders)
            FolderRows.Children.Add(FolderRow(folder, canEdit));
    }

    private Grid FolderRow(string folder, bool canEdit)
    {
        var name = new TextBlock
        {
            Text = folder, FontSize = 12.5, TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center,
        };
        ToolTipService.SetToolTip(name, folder);
        var remove = new Button { Content = "Remove", FontSize = 12, Padding = new Thickness(8, 4, 8, 4), IsEnabled = canEdit };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(remove, $"Remove {folder} from the library");
        ToolTipService.SetToolTip(remove, "The files stay where they are");
        remove.Click += (_, _) => Report(_music.Remove(folder));
        Grid.SetColumn(remove, 1);
        var row = new Grid { ColumnSpacing = 8 };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        row.Children.Add(name);
        row.Children.Add(remove);
        return row;
    }

    private async void OnAddFolder(object sender, RoutedEventArgs e)
    {
        FoldersFlyout.Hide();
        try
        {
            var picker = new FolderPicker { SuggestedStartLocation = PickerLocationId.MusicLibrary };
            picker.FileTypeFilter.Add("*"); // the picker refuses to open without one
            WinRT.Interop.InitializeWithWindow.Initialize(picker, WinRT.Interop.WindowNative.GetWindowHandle(this));
            if (await picker.PickSingleFolderAsync() is { } folder && !_closed)
                Report(_music.Add(folder.Path));
        }
        catch (Exception ex)
        {
            Log.Exception("music folder picker", ex);
            if (!_closed)
                Notify("The folder could not be added.");
        }
    }

    private void Report(MusicFolderEdit edit)
    {
        RefreshFolders();
        switch (edit)
        {
            case MusicFolderEdit.Done: Notice.IsOpen = false; break;
            case MusicFolderEdit.Unchanged: Notify("This folder is in your library already."); break;
            case MusicFolderEdit.NotAFolder: Notify("This place has no folder path and cannot be added."); break;
            case MusicFolderEdit.Private: Notify("The list of folders cannot be changed in a private session."); break;
            case MusicFolderEdit.NotSaved: Notify("The list of folders could not be saved. Try again."); break;
        }
    }

    private void OnRescan(object sender, RoutedEventArgs e)
    {
        FoldersFlyout.Hide();
        _ = _music.ScanAsync();
    }

    // ---- window ----

    private void ApplyTheme()
        => Root.RequestedTheme = AccentManager.RequestedTheme;

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    private void ResizeForDpi()
    {
        uint dpi = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this));
        double scale = dpi > 0 ? dpi / 96.0 : 1;
        AppWindow.Resize(new Windows.Graphics.SizeInt32((int)Math.Round(980 * scale), (int)Math.Round(680 * scale)));
    }
}
