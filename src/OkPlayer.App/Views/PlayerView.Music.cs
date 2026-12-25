using System;
using System.Collections.Generic;
using System.IO;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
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

    private MusicCatalog Music()
    {
        if (_music is not null)
            return _music;
        _music = new MusicCatalog(
            new MusicFolderStore(MusicFolderStore.DefaultPath, () => _history.Private), new MusicScanner());
        _music.Changed += () => DispatcherQueue.TryEnqueue(ShowAlbumCommand); // raised on any thread
        return _music;
    }

    private void OpenMusicLibrary()
    {
        if (_viewUnloaded)
            return;
        if (_musicWindow is null)
        {
            MusicCatalog music = Music();
            var window = new MusicLibraryWindow(music);
            RoutedEventHandler privateChanged = (_, _) => window.RefreshFolders(); // runs after OnPrivateModeClick
            PrivateModeToggle.Click += privateChanged;
            window.PlayRequested += PlayMusic;
            window.QueueRequested += QueueMusic;
            window.Closed += (_, _) =>
            {
                PrivateModeToggle.Click -= privateChanged;
                _musicWindow = null;
            };
            _musicWindow = window;
            if (!music.Scanning)
                _ = music.ScanAsync(); // files may have changed since the last time
        }
        _musicWindow.Activate();
    }

    /// <summary>Play the songs in the order they were listed in. What plays now stops only when the chosen file is
    /// there.</summary>
    private async void PlayMusic(MusicQueue queue)
    {
        _queueReturn.Choosing();
        int chosen = Choose(), switches = _queueResume.PrivateSwitches; // the latest choice wins
        bool there = await Task.Run(() => File.Exists(queue.First)); // a drive or server that is away takes its time
        if (_viewUnloaded || chosen != _opens.Choice)
            return; // something else was chosen meanwhile
        if (!there)
        {
            _musicWindow?.Notify("This song cannot be opened. Its folder may be away, or the file was moved.");
            return;
        }
        _queueReturn.OpensAcross(switches);
        OpenMedia(queue.First, fromStart: queue.FromStart, MediaLane.Music); // a film waits with its queue
        if (_currentPath != queue.First)
        {
            _musicWindow?.Notify(NotOpenedNotice);
            return;
        }
        // In place of the list of the file's folder that OpenMedia made. An album has an order, so it is not shuffled.
        _shuffle = false;
        _playlist = queue.ToPlaylist();
        _playlist.Repeat = _repeat;
        _queueReturn.QueueOpened(_lanes.Active);
        OpenedSince(switches);
        RebuildUpNext();
        Vm.Play();
    }

    /// <summary>"Play Next" and "Add to Queue" of the library: what plays goes on, film or song.</summary>
    private void QueueMusic(IReadOnlyList<MusicSong> songs, QueueInsertMode mode)
    {
        var insertion = MusicInsertion.Insert(_lanes, MediaActive || QueueWaits ? _playlist : null, songs, mode);
        if (insertion is { Outcome: MusicInsertionOutcome.Queued, Waits: false })
            RebuildUpNext();
        _musicWindow?.Notify(insertion.Message, insertion.Outcome switch
        {
            MusicInsertionOutcome.Queued => InfoBarSeverity.Success,
            MusicInsertionOutcome.AlreadyQueued => InfoBarSeverity.Informational,
            _ => InfoBarSeverity.Warning,
        });
    }

    private void CloseMusicLibrary()
    {
        _music?.Stop();
        _musicWindow?.Close();
    }
}
