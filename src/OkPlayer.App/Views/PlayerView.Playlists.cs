using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Linq;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Core.Playlists;

namespace OkPlayer.App.Views;

/// <summary>Saved playlists: their window, the queue it saves, and playing one.</summary>
public sealed partial class PlayerView
{
    private SavedPlaylists? _savedPlaylists; // lives as long as its window
    private PlaylistsWindow? _playlistsWindow;
    private Task? _folderListing;            // of the folder the open file is in
    private readonly ConcurrentDictionary<string, string> _playlistTitles = new(); // of videos, by address
    private readonly PrivateQueues _privateQueues = new();

    private void OnPlaylistsClick(object sender, RoutedEventArgs e)
    {
        if (_viewUnloaded)
            return;
        if (_playlistsWindow is null)
        {
            var playlists = _savedPlaylists = new SavedPlaylists(
                new PlaylistLibrary(AppFolder(Environment.SpecialFolder.ApplicationData)), Jellyfin, // next to history.json
                () => _history.Private, EngineOpensJellyfin,
                (url, cancel) => PlaylistPreview.Read(AppFolder(Environment.SpecialFolder.LocalApplicationData), url, cancel),
                whyNoJellyfin: JellyfinNotOpenedNotice);
            var window = new PlaylistsWindow(playlists, QueueToSave);
            window.PlayRequested += PlayPlaylist;
            window.Closed += (_, _) =>
            {
                playlists.Dispose(); // what is about to play goes on
                (_savedPlaylists, _playlistsWindow) = (null, null);
            };
            _playlistsWindow = window;
        }
        _playlistsWindow.Activate();
    }

    /// <summary>The queue in front with the names Up Next has for it.</summary>
    private PlayerQueue QueueToSave()
    {
        if (_playlist is { } list)
            return new PlayerQueue([.. list.Items.Select(path => new QueuedItem(path, QueueName(path)))],
                Private: _privateQueues.Holds(list));
        if (!MediaActive || _currentPath is not { } path)
            return new PlayerQueue([]);
        return new PlayerQueue([new QueuedItem(path, QueueName(path))],
            Loading: _folderListing is { IsCompleted: false }, Private: _privateQueues.Holds(null));
    }

    private string? QueueName(string path) =>
        TitleOf(path)
        ?? (IsYouTube(path) ? _youTubeVideo?.WatchUrl == path ? _youTubeVideo.Title : _history.Get(path)?.Title
            : UpNext.TitleOf(path));

    /// <summary>Play a saved playlist in its order. What plays now goes on until its files were looked for and the
    /// server has answered; a song or album then waits, as for an .m3u.</summary>
    private async void PlayPlaylist(SavedPlaylist playlist, int? start)
    {
        if (_savedPlaylists is not { } playlists)
            return;
        _queueReturn.Choosing();
        int chosen = Choose(), switches = _queueResume.PrivateSwitches; // the latest choice wins
        PlaylistToPlay? play = await playlists.PrepareAsync(playlist, start);
        if (_viewUnloaded || chosen != _opens.Choice || switches != _queueResume.PrivateSwitches)
            return; // something else was chosen meanwhile
        bool windowClosed = _savedPlaylists != playlists;
        if (play is null)
        {
            if (windowClosed && playlists.Problem is { } problem) // else the window says why
                ShowToast(problem, TimeSpan.FromSeconds(7));
            return;
        }
        _jellyfinQueue.Remember(play); // before the queue shows them
        foreach (var item in play.Items.Where(item => IsYouTube(item.Path)))
            _playlistTitles[item.Path] = item.Title;
        string first = play.First.Path;
        OpenMedia(first, lane: MediaLane.Video);
        if (_currentPath != first)
        {
            _playlistsWindow?.Notify(NotOpenedNotice);
            return;
        }
        if (play.Jellyfin is { } titles)
            _ = RunJellyfinAsync(jellyfin => jellyfin.ActivatePlaylistAsync(titles));
        if (_jellyfinQueue.Find(first) is { } title)
        {
            Vm.ApplyNfoTitle(title.Title);
            _jellyfin?.Watch(title);
        }
        _shuffle = false; // a playlist has an order
        _playlist = play.ToPlaylist();
        _playlist.Repeat = _repeat;
        _playlist.Origin = QueueOrigin.Of(playlist.Label);
        _queueReturn.QueueOpened(_lanes.Active);
        RebuildUpNext();
        Vm.Play();
        if (play.Notice is { } notice && windowClosed)
            ShowToast(notice, TimeSpan.FromSeconds(7)); // more to read than usual
        else if (play.Notice is { } shown)
            _playlistsWindow?.Notify(shown);
    }

    /// <summary>The private session was switched. A queue that was there in one is never saved.</summary>
    private void PlaylistsPrivateChanged()
    {
        _privateQueues.PrivateChanged(_history.Private, _playlist, _queueResume.Guest, _lanes.Parked);
        _playlistsWindow?.PrivateChanged();
    }

    /// <summary>The queue in front had to be read first. When the private session was switched meanwhile, it stays
    /// private: the next start does not bring it back, and it cannot be saved.</summary>
    /// <param name="switches"><see cref="QueueResume.PrivateSwitches"/> when it was chosen.</param>
    private void OpenedSince(int switches)
    {
        _queueResume.OpenedSince(switches);
        _privateQueues.OpenedSince(switches, _queueResume.PrivateSwitches, _playlist);
        _queueReturn.Settle(); // a song has parked the queue that waits, which stays as it was
    }

    private void ClosePlaylists()
    {
        _savedPlaylists?.CancelOpening();
        _playlistsWindow?.Close();
    }
}
