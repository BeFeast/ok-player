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
    private readonly FolderDrop _folderDrop = new();

    /// <summary>Scan what was dropped (see <see cref="FolderScan"/>: recursive, through linked folders), build the
    /// playlist and start the first file. Until there is something to play, the player and its list stay as they
    /// are.</summary>
    private async Task OpenDroppedAsPlaylist(IReadOnlyList<string> paths)
    {
        // Claim a generation: anything the user opens while the scan runs wins over it. (_openGeneration is
        // UI-thread-only and bumped by OpenMedia/CloseFile; the continuations resume on the UI thread.)
        int gen = ++_openGeneration;
        var cancel = new CancellationTokenSource();
        Task<FolderScanResult?> scan = _folderDrop.ScanAsync(paths, cancel.Token);
        for (int waits = 1; await Task.WhenAny(scan, Task.Delay(250)) != scan; waits++)
        {
            if (gen != _openGeneration)
            {
                cancel.Cancel();
                return;
            }
            if (waits == 4)
                ShowToast("Reading folders…");
        }
        if (await scan is not { } result || gen != _openGeneration)
            return;

        string? left = FolderDrop.Describe(result);
        // Files kept from an earlier scan are listed, but playback starts with one that is there now.
        if (result.Media.FirstOrDefault(item => !item.Kept) is not { } first)
        {
            ShowToast(left ?? "No media in that folder");
            return;
        }
        OpenMedia(first.Path); // builds the immediate-folder playlist and handles a failed open via its own catch
        if (_currentPath != first.Path)
            return; // the file wouldn't open (OpenMedia toasted) — don't show a playlist rooted on it
        if (result.Media.Count > 1) // a single file keeps its own folder as the playlist
        {
            _shuffle = false; // a folder defines a natural order — honor it rather than shuffle it away
            _playlist = new Playlist(result.Media.Select(item => item.Path), first.Path, sort: false) { Repeat = _repeat };
            UpNextSearch.Text = string.Empty; // the search was for the list before
            RebuildUpNext();
        }
        Vm.Play();
        if (left is not null)
            ShowToast(left);
    }

    private bool InUpNextSearch(string path) => _folderDrop.Matches(UpNextSearch.Text, path);

    /// <summary>Show the search when there is a list to search, and how much of it matches.</summary>
    private void RefreshUpNextSearch(int count)
    {
        UpNextSearch.Visibility = count > 1 ? Visibility.Visible : Visibility.Collapsed;
        if (count <= 1)
            UpNextSearch.Text = string.Empty;
        else if (!string.IsNullOrWhiteSpace(UpNextSearch.Text))
            UpNextFolderHeader.Text = $"FOUND · {UpNext.Count} OF {count}";
    }

    private void OnUpNextSearchChanged(object sender, TextChangedEventArgs e) => RebuildUpNext();

    private void OnUpNextSearchKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key != VirtualKey.Escape || UpNextSearch.Text.Length == 0)
            return;
        UpNextSearch.Text = string.Empty;
        e.Handled = true;
    }
}
