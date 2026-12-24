using System;
using System.Collections.Generic;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using OkPlayer.Core;
using Windows.System;

namespace OkPlayer.App.Views;

// Dropped folders, shortcuts and groups of files as a playlist, and the search over Up Next.
public sealed partial class PlayerView
{
    private readonly FolderDrop _folderDrop;
    private readonly QueueSearch _upNextSearch;

    /// <summary>Scan what was dropped (see <see cref="FolderScan"/>: recursive, through linked folders), build the
    /// playlist and start the first file. Until there is something to play, the player and its list stay as they
    /// are.</summary>
    private async Task OpenDroppedAsPlaylist(IReadOnlyList<string> paths)
    {
        // Whatever the viewer chooses while the scan runs wins over it, and this wins over what was chosen before and is
        // still on its way: some of that watches the generation, some _chosenOpens. (All on the UI thread.)
        _queueResume.Cancel();
        _opens.NextGeneration();
        int chosen = ++_chosenOpens, switches = _queueResume.PrivateSwitches;
        var cancel = new CancellationTokenSource();
        Task<FolderScanResult?> scan = _folderDrop.ScanAsync(paths, cancel.Token);
        for (int waits = 1; await Task.WhenAny(scan, Task.Delay(250)) != scan; waits++)
        {
            if (_viewUnloaded || chosen != _chosenOpens)
            {
                cancel.Cancel();
                return;
            }
            if (waits == 4)
                ShowToast("Reading folders…");
        }
        if (await scan is not { } result || _viewUnloaded || chosen != _chosenOpens)
            return;

        string? left = FolderDrop.Describe(result);
        if (result.First is not { } first)
        {
            ShowToast(left ?? "No media in that folder");
            return;
        }
        // Files are opened by their real path now; what was saved for the path through a link still counts.
        _history.AlsoKnownAs(result.Media.Select(item => (item.Path, item.ShownPath)));
        // A song in front is parked with its queue, also when that one has this file. One file alone can be a step in it.
        OpenMedia(first.Path, lane: result.Media.Count > 1 ? MediaLane.Video : null); // handles a failed open via its own catch
        if (_currentPath != first.Path)
            return; // the file wouldn't open (OpenMedia toasted) — don't show a playlist rooted on it
        _folderDrop.Use();
        if (result.Media.Count > 1) // a single file keeps its own folder as the playlist
        {
            _shuffle = false; // a folder defines a natural order — honor it rather than shuffle it away
            _playlist = new Playlist(result.Media.Select(item => item.Path), first.Path, sort: false) { Repeat = _repeat };
            if (paths.Count == 1)
                _playlist.Origin = QueueOrigin.Folder; // with the folders in it
            _queueResume.QueueOpened(_history.Private);
            RebuildUpNext();
        }
        _queueResume.OpenedSince(switches);
        Vm.Play();
        if (left is not null)
            ShowToast(left);
    }

    /// <summary>Show the search when there is a list to search, and how much of it matches.</summary>
    private void RefreshUpNextSearch(int count)
    {
        UpNextSearch.Visibility = count > 1 ? Visibility.Visible : Visibility.Collapsed;
        if (!string.IsNullOrWhiteSpace(_upNextSearch.Text))
            ShowUpNextHeader(new QueueHeader("FOUND", $" · {UpNext.Count} OF {count}"));
    }

    private async void OnUpNextSearchChanged(object sender, TextChangedEventArgs e)
    {
        if (await _upNextSearch.Type(UpNextSearch.Text) && !_viewUnloaded)
            RebuildUpNext();
    }

    private void OnUpNextSearchKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key != VirtualKey.Escape || UpNextSearch.Text.Length == 0)
            return;
        UpNextSearch.Text = string.Empty;
        e.Handled = true;
    }
}
