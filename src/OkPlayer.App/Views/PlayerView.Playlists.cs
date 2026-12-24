using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.CompilerServices;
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
    private readonly ConditionalWeakTable<Playlist, object> _privateQueues = new(); // seen in a private session
    private string? _privatePath;            // the same for a file without a queue

    private void OnPlaylistsClick(object sender, RoutedEventArgs e)
    {
        if (_viewUnloaded)
            return;
        if (_playlistsWindow is null)
        {
            var playlists = _savedPlaylists = new SavedPlaylists(
                new PlaylistLibrary(AppFolder(Environment.SpecialFolder.ApplicationData)), Jellyfin, // next to history.json
                () => _history.Private, EngineOpensJellyfin,
                (url, cancel) => PlaylistPreview.Read(AppFolder(Environment.SpecialFolder.LocalApplicationData), url, cancel));
            Jellyfin.PlaylistInUse ??= () => new[] { _playlist, _lanes.Parked?.Queue }
                .Any(queue => queue?.Items.Any(JellyfinPlayback.IsStream) == true);
            var window = new PlaylistsWindow(playlists, QueueToSave);
            window.PlayRequested += PlayPlaylist;
            window.Closed += (_, _) =>
            {
                playlists.Dispose();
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
                Private: _privateQueues.TryGetValue(list, out _));
        if (!MediaActive || _currentPath is not { } path)
            return new PlayerQueue([]);
        return new PlayerQueue([new QueuedItem(path, QueueName(path))], 
            Loading: _folderListing is { IsCompleted: false }, Private: path == _privatePath);
    }

    private string? QueueName(string path) =>
        TitleInQueue(path)
        ?? (IsYouTube(path) ? _youTubeVideo?.WatchUrl == path ? _youTubeVideo.Title : _history.Get(path)?.Title
            : UpNext.TitleOf(path));

    /// <summary>The name of an entry whose address does not say it: a title from Jellyfin or a video of a saved
    /// playlist.</summary>
    private string? TitleInQueue(string path) => _jellyfinQueue.TitleOf(path) ?? _playlistTitles.GetValueOrDefault(path);

    /// <summary>Play a saved playlist in its order. What plays now goes on until its files were looked for and the
    /// server has answered; a song or album then waits, as for an .m3u.</summary>
    private async void PlayPlaylist(SavedPlaylist playlist, int? start)
    {
        if (_savedPlaylists is not { } playlists)
            return;
        _queueResume.Cancel();
        int chosen = ++_chosenOpens, switches = _queueResume.PrivateSwitches; // the latest choice wins
        PlaylistToPlay? play = await playlists.PrepareAsync(playlist, start);
        if (play is null || _viewUnloaded || chosen != _chosenOpens || switches != _queueResume.PrivateSwitches)
            return; // the window says why, or something else was chosen meanwhile
        _jellyfinQueue.Remember(play); // before the queue shows them
        foreach (var item in play.Items.Where(item => IsYouTube(item.Path)))
            _playlistTitles[item.Path] = item.Title;
        string first = play.First.Path;
        OpenMedia(first, lane: MediaLane.Video);
        if (_currentPath != first)
            return; // it did not open, and the viewer has been told
        if (play.Jellyfin is { } titles)
            _ = RunJellyfinAsync(jellyfin => jellyfin.ActivatePlaylistAsync(titles));
        if (JellyfinPlayback.IsStream(first))
            Vm.ApplyNfoTitle(play.First.Title);
        _shuffle = false; // a playlist has an order
        _playlist = play.ToPlaylist();
        _playlist.Repeat = _repeat;
        _queueResume.QueueOpened(_history.Private);
        RebuildUpNext();
        Vm.Play();
        if (play.Notice is { } notice)
            _playlistsWindow?.Notify(notice);
    }

    /// <summary>The private session was switched. A queue that was there in one is never saved.</summary>
    private void PlaylistsPrivateChanged()
    {
        if (!_history.Private)
        {
            foreach (var queue in new[] { _playlist, _lanes.Parked?.Queue }.OfType<Playlist>())
                _privateQueues.AddOrUpdate(queue, queue);
            _privatePath = _playlist is null ? _currentPath : null;
            if (_playlist is null && _folderListing is { IsCompleted: false } listing)
                _ = MarkPrivateAsync(listing);
        }
        _playlistsWindow?.PrivateChanged();
    }

    /// <summary>The folder of a file opened in the private session is listed only now.</summary>
    private async Task MarkPrivateAsync(Task listing)
    {
        await listing;
        if (_playlist is { } queue && _currentPath == _privatePath)
            _privateQueues.AddOrUpdate(queue, queue);
    }

    private void ClosePlaylists() => _playlistsWindow?.Close();
}
