using System;
using System.IO;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Input;
using OkPlayer.Core;
using OkPlayer.Core.Music;

namespace OkPlayer.App.Views;

/// <summary>The local music library: its window, and playing what the user picks there. Whatever plays goes on until
/// then.</summary>
public sealed partial class PlayerView
{
    // Outlives its window, so opening it again does not start from nothing.
    private MusicCatalog? _music;
    private MusicLibraryWindow? _musicWindow;
    private int _musicPick; // the latest choice wins while an earlier one still waits for its disk

    private void OnMusicLibraryClick(object sender, RoutedEventArgs e) => OpenMusicLibrary();

    /// <summary>Ctrl+M, unless a user binding claimed it.</summary>
    private void OnMusicKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Handled || _subtitleFlyoutOpen || IsEditableInputFocused()
            || WindowsShortcutKeys.CanonicalName(e.Key) != "m"
            || WindowsShortcutKeys.CurrentModifiers() != new ShortcutModifiers(Ctrl: true))
            return;
        e.Handled = true;
        OpenMusicLibrary();
    }

    private void OpenMusicLibrary()
    {
        if (_viewUnloaded)
            return;
        if (_musicWindow is null)
        {
            _music ??= new MusicCatalog(
                new MusicFolderStore(MusicFolderStore.DefaultPath, () => _history.Private), new MusicScanner());
            var window = new MusicLibraryWindow(_music);
            RoutedEventHandler privateChanged = (_, _) => window.RefreshFolders(); // runs after OnPrivateModeClick
            PrivateModeToggle.Click += privateChanged;
            window.PlayRequested += PlayMusic;
            window.Closed += (_, _) =>
            {
                PrivateModeToggle.Click -= privateChanged;
                _musicWindow = null;
            };
            _musicWindow = window;
            if (!_music.Scanning)
                _ = _music.ScanAsync(); // files may have changed since the last time
        }
        _musicWindow.Activate();
    }

    /// <summary>Play the songs in the order they were listed in. What plays now stops only when the chosen file is
    /// there.</summary>
    private async void PlayMusic(MusicQueue queue)
    {
        _queueResume.Cancel();
        int pick = ++_musicPick, open = _openGeneration, switches = _queueResume.PrivateSwitches;
        bool there = await Task.Run(() => File.Exists(queue.First)); // a drive or server that is away takes its time
        if (_viewUnloaded || pick != _musicPick || open != _openGeneration)
            return; // something else was opened meanwhile
        if (!there)
        {
            _musicWindow?.Notify("This song cannot be opened. Its folder may be away, or the file was moved.");
            return;
        }
        OpenMedia(queue.First, fromStart: queue.FromStart, MediaLane.Music); // a film waits with its queue
        if (_currentPath != queue.First)
            return; // it did not open, and the user has been told
        // In place of the list of the file's folder that OpenMedia made. An album has an order, so it is not shuffled.
        _shuffle = false;
        _playlist = queue.ToPlaylist();
        _playlist.Repeat = _repeat;
        _queueResume.QueueOpened(_history.Private);
        _queueResume.OpenedSince(switches);
        RebuildUpNext();
        Vm.Play();
    }

    private void CloseMusicLibrary()
    {
        _music?.Stop();
        _musicWindow?.Close();
    }
}
