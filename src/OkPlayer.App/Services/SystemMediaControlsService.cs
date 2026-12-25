using System;
using System.ComponentModel;
using System.IO;
using System.Threading;
using System.Threading.Tasks;
using OkPlayer.App.ViewModels;
using OkPlayer.App.Views;
using OkPlayer.Core;
using Windows.Media;
using Windows.Storage;
using Windows.Storage.Streams;

namespace OkPlayer.App.Services;

/// <summary>
/// Thin WinUI/SMTC projection over the existing player command and observed-state surfaces. Native callbacks
/// are marshalled to the XAML dispatcher; metadata and artwork reads stay asynchronous.
/// </summary>
internal sealed class SystemMediaControlsService : IDisposable, IMediaControlSurface<RandomAccessStreamReference>
{
    private readonly PlayerView _player;
    private readonly SystemMediaTransportControls _controls;
    private readonly Microsoft.UI.Dispatching.DispatcherQueue _dispatcher;
    private readonly MediaControlDisplay<RandomAccessStreamReference> _display;
    private bool _disposed;

    private SystemMediaControlsService(PlayerView player, SystemMediaTransportControls controls)
    {
        _player = player;
        _controls = controls;
        _dispatcher = player.DispatcherQueue;
        _display = new MediaControlDisplay<RandomAccessStreamReference>(this);

        _controls.IsEnabled = false;
        _controls.ButtonPressed += OnButtonPressed;
        _controls.PlaybackPositionChangeRequested += OnPlaybackPositionChangeRequested;
        _controls.PlaybackRateChangeRequested += OnPlaybackRateChangeRequested;
        _player.Vm.PropertyChanged += OnPlayerPropertyChanged;
        _player.MediaControlPlaylistChanged += OnPlaylistChanged;
        _player.MediaControlMetadataChanged += OnMetadataChanged;

        UpdateState();
        RefreshMetadataAndArtwork();
    }

    public static SystemMediaControlsService? TryCreate(IntPtr windowHandle, PlayerView player)
    {
        try
        {
            var controls = SystemMediaTransportControlsInterop.GetForWindow(windowHandle);
            return new SystemMediaControlsService(player, controls);
        }
        catch (Exception ex)
        {
            Log.Warn("SMTC unavailable: " + ex.Message);
            return null;
        }
    }

    private void OnButtonPressed(
        SystemMediaTransportControls sender,
        SystemMediaTransportControlsButtonPressedEventArgs args)
    {
        MediaControlCommand? command = MediaControls.CommandFromButtonName(args.Button.ToString());
        if (command is { } supported)
            _dispatcher.TryEnqueue(() =>
            {
                if (!_disposed)
                    _player.ExecuteMediaControlCommand(supported);
            });
    }

    private void OnPlaybackPositionChangeRequested(
        SystemMediaTransportControls sender,
        PlaybackPositionChangeRequestedEventArgs args)
    {
        double requested = args.RequestedPlaybackPosition.TotalSeconds;
        _dispatcher.TryEnqueue(() =>
        {
            if (_disposed || !_player.Vm.HasMedia)
                return;
            double seconds = MediaControls.NormalizePosition(requested, _player.Vm.Duration);
            _player.Vm.SeekToSeconds(seconds);
        });
    }

    private void OnPlaybackRateChangeRequested(
        SystemMediaTransportControls sender,
        PlaybackRateChangeRequestedEventArgs args)
    {
        double? requested = MediaControls.NormalizePlaybackRate(args.RequestedPlaybackRate);
        if (requested is not { } rate)
            return;
        _dispatcher.TryEnqueue(() =>
        {
            if (!_disposed && _player.Vm.HasMedia)
                _player.Vm.SetSpeed(rate);
        });
    }

    private void OnPlayerPropertyChanged(object? sender, PropertyChangedEventArgs args)
    {
        switch (args.PropertyName)
        {
            case nameof(PlayerViewModel.HasMedia):
                UpdateState();
                RefreshMetadataAndArtwork();
                break;
            case nameof(PlayerViewModel.IsPaused):
            case nameof(PlayerViewModel.Position):
            case nameof(PlayerViewModel.Duration):
            case nameof(PlayerViewModel.Speed):
                UpdateState();
                break;
            case nameof(PlayerViewModel.MediaTitle):
                RefreshMetadataAndArtwork();
                break;
        }
    }

    private void OnPlaylistChanged(object? sender, EventArgs args)
    {
        UpdateState();
        if (!_player.Vm.HasMedia)
            RefreshMetadataAndArtwork(); // something may wait for Play now, or no more
    }

    private void OnMetadataChanged(object? sender, EventArgs args)
    {
        RefreshMetadataAndArtwork();
        UpdateState(); // what waits is not there in a private session
    }

    private void UpdateState()
    {
        if (_disposed)
            return;
        try
        {
            var projected = MediaControls.Project(new MediaControlSnapshot(
                _player.Vm.HasMedia,
                _player.Vm.IsPaused,
                _player.Vm.Position,
                _player.Vm.Duration,
                _player.Vm.Speed,
                _player.CanPlayNext,
                _player.CanPlayPrevious,
                _display.ShowsWaiting));

            _controls.IsPlayEnabled = projected.CanPlay;
            _controls.IsPauseEnabled = projected.CanPause;
            _controls.IsStopEnabled = projected.CanStop;
            _controls.IsNextEnabled = projected.CanGoNext;
            _controls.IsPreviousEnabled = projected.CanGoPrevious;
            _controls.PlaybackStatus = projected.PlaybackStatus switch
            {
                MediaControlPlaybackStatus.Playing => MediaPlaybackStatus.Playing,
                MediaControlPlaybackStatus.Paused => MediaPlaybackStatus.Paused,
                _ => MediaPlaybackStatus.Closed,
            };
            _controls.PlaybackRate = projected.PlaybackRate;
            _controls.UpdateTimelineProperties(new SystemMediaTransportControlsTimelineProperties
            {
                StartTime = TimeSpan.Zero,
                MinSeekTime = TimeSpan.Zero,
                Position = projected.Position,
                MaxSeekTime = projected.Duration,
                EndTime = projected.Duration,
            });
            _controls.IsEnabled = _player.Vm.HasMedia || _display.ShowsWaiting;
        }
        catch (Exception ex)
        {
            Log.Warn("SMTC state update failed: " + ex.Message);
        }
    }

    private async void RefreshMetadataAndArtwork()
    {
        if (_disposed)
            return;
        try
        {
            await _display.Refresh();
        }
        catch (Exception ex)
        {
            Log.Warn("SMTC metadata update failed: " + ex.GetType().Name); // the message may name the file
        }
    }

    // What is shown, and when, is decided by MediaControlDisplay.

    string? IMediaControlSurface<RandomAccessStreamReference>.Loaded => _player.Vm.HasMedia ? _player.CurrentMediaPath : null;

    (string Path, string Title)? IMediaControlSurface<RandomAccessStreamReference>.Waiting => _player.WaitingForPlay;

    bool IMediaControlSurface<RandomAccessStreamReference>.IsPrivate(string path) => App.History.IsPrivate(path);

    Task<MediaControlMetadata> IMediaControlSurface<RandomAccessStreamReference>.ReadAsync(
        string path, CancellationToken cancellation) => _player.ReadMediaControlMetadataAsync(path, cancellation);

    async Task<RandomAccessStreamReference?> IMediaControlSurface<RandomAccessStreamReference>.PictureAsync(
        string path, CancellationToken cancellation) =>
        await _player.ResolveMediaControlArtworkAsync(path, cancellation) is { } artwork
            ? await CreateThumbnailAsync(artwork, cancellation) : null;

    Task<RandomAccessStreamReference?> IMediaControlSurface<RandomAccessStreamReference>.IconAsync(
        CancellationToken cancellation) => CreateThumbnailAsync(null, cancellation);

    void IMediaControlSurface<RandomAccessStreamReference>.Show(
        MediaControlMetadata metadata, bool isAudio, RandomAccessStreamReference? picture)
    {
        var updater = _controls.DisplayUpdater;
        updater.ClearAll();
        updater.Type = isAudio ? MediaPlaybackType.Music : MediaPlaybackType.Video;
        if (isAudio)
        {
            updater.MusicProperties.Title = metadata.Title;
            updater.MusicProperties.Artist = metadata.Artist ?? string.Empty;
            updater.MusicProperties.AlbumArtist = metadata.Artist ?? string.Empty;
            updater.MusicProperties.AlbumTitle = metadata.Album ?? string.Empty;
        }
        else
        {
            updater.VideoProperties.Title = metadata.Title;
            updater.VideoProperties.Subtitle = metadata.SecondaryText;
        }
        updater.Thumbnail = picture;
        updater.Update();
    }

    void IMediaControlSurface<RandomAccessStreamReference>.ShowPicture(RandomAccessStreamReference picture)
    {
        _controls.DisplayUpdater.Thumbnail = picture;
        _controls.DisplayUpdater.Update();
    }

    void IMediaControlSurface<RandomAccessStreamReference>.Clear() => ClearMetadata();

    private static async Task<RandomAccessStreamReference?> CreateThumbnailAsync(
        string? artworkPath,
        CancellationToken cancellationToken)
    {
        string fallback = Path.Combine(AppContext.BaseDirectory, "Assets", "OkPlayer.ico");
        foreach (string path in new[] { artworkPath ?? string.Empty, fallback })
        {
            cancellationToken.ThrowIfCancellationRequested();
            if (string.IsNullOrEmpty(path) || !File.Exists(path))
                continue;
            try
            {
                StorageFile file = await StorageFile.GetFileFromPathAsync(path);
                return RandomAccessStreamReference.CreateFromFile(file);
            }
            catch
            {
                // Try the app icon when media artwork is unreadable; otherwise leave the thumbnail empty.
            }
        }
        return null;
    }

    private void ClearMetadata()
    {
        try
        {
            _controls.DisplayUpdater.ClearAll();
            _controls.DisplayUpdater.Update();
        }
        catch { }
    }

    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;
        _display.Dispose();

        _controls.ButtonPressed -= OnButtonPressed;
        _controls.PlaybackPositionChangeRequested -= OnPlaybackPositionChangeRequested;
        _controls.PlaybackRateChangeRequested -= OnPlaybackRateChangeRequested;
        _player.Vm.PropertyChanged -= OnPlayerPropertyChanged;
        _player.MediaControlPlaylistChanged -= OnPlaylistChanged;
        _player.MediaControlMetadataChanged -= OnMetadataChanged;
        try
        {
            _controls.IsEnabled = false;
            _controls.PlaybackStatus = MediaPlaybackStatus.Closed;
            _controls.DisplayUpdater.ClearAll();
            _controls.DisplayUpdater.Update();
        }
        catch { }
    }
}
