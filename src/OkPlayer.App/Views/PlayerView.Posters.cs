using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

// The pictures of History entries, for Home and History. What is made and when is up to PosterQueue.
public sealed partial class PlayerView
{
    private readonly PosterQueue _posters;

    private PosterQueue NewPosters() => new(
        _history,
        Path.Combine(AppFolder(System.Environment.SpecialFolder.ApplicationData), "posters"),
        new PosterMaker(LoadedFrameAsync, () => Video.Engine),
        new OkPlayer.Core.Ffi.PosterRules(),
        new YouTubePosters(),
        Log.Exception);

    private void WirePosters()
    {
        HistorySurface.Posters = _posters;
        _posters.Changed += OnPosterChanged;
    }

    /// <summary>Tell the queue what the player does now: no decoder of posters gets in its way.</summary>
    private void TellPosters() => _posters.Playing(MediaActive, Vm.HasMedia ? _currentPath : null);

    private void OnPosterChanged(string path, string? poster) => DispatcherQueue.TryEnqueue(() =>
    {
        if (_viewUnloaded || Recents.FirstOrDefault(shown => HomeLead.IsSameMedia(shown.Path, path)) is not { } entry)
            return;
        if (poster is null)
            entry.Poster = null;
        else if (_history.Get(path)?.PosterPath == poster) // else it went meanwhile
            entry.Poster = PosterImage.Load(poster);
    });

    /// <summary>A frame of the loaded film from the engine that makes its seek previews. Null when that engine can't
    /// open it, or when another file took its place.</summary>
    private async Task<string?> LoadedFrameAsync(string path, double seconds, CancellationToken cancel)
    {
        bool StillLoaded() => !cancel.IsCancellationRequested && Vm.HasMedia && HomeLead.IsSameMedia(path, _currentPath);
        if (!StillLoaded() || _thumbReady is not { } ready
            || !await ready.WaitAsync(cancel).ConfigureAwait(false) || !StillLoaded())
            return null;
        string? frame = await _thumbs.GetThumbnailAsync(seconds, () => !StillLoaded()).ConfigureAwait(false);
        return StillLoaded() ? frame : null;
    }
}
