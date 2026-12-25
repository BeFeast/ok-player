using OkPlayer.App.Services;

namespace OkPlayer.Core;

/// <summary>What <see cref="MediaControlDisplay{TImage}"/> needs of the player and of the system's media panel. Everything
/// is called where <see cref="MediaControlDisplay{TImage}.Refresh"/> is.</summary>
/// <typeparam name="TImage">A picture as the system takes it.</typeparam>
public interface IMediaControlSurface<TImage> where TImage : class
{
    /// <summary>The path or address of what is loaded, or null when nothing is.</summary>
    string? Loaded { get; }

    /// <summary>What opens when the viewer presses Play while nothing is loaded, and its name. Null when nothing waits.</summary>
    (string Path, string Title)? Waiting { get; }

    /// <summary><see cref="HistoryService.IsPrivate"/>.</summary>
    bool IsPrivate(string path);

    Task<MediaControlMetadata> ReadAsync(string path, CancellationToken cancellation);

    /// <summary>The picture of the media, or null when it has none. It may take seconds.</summary>
    Task<TImage?> PictureAsync(string path, CancellationToken cancellation);

    /// <summary>The icon of the player.</summary>
    Task<TImage?> IconAsync(CancellationToken cancellation);

    /// <summary>Replaces everything that is shown.</summary>
    void Show(MediaControlMetadata metadata, bool isAudio, TImage? picture);

    void ShowPicture(TImage picture);

    void Clear();
}

/// <summary>
/// Which name and picture the system's media panel and the lock screen get. Anybody near the screen can read them there, so
/// what is private is called "OK Player" and has no picture, as on Linux: everything during a private session, and what was
/// open in one also after it. Call it from the UI thread.
/// </summary>
public sealed class MediaControlDisplay<TImage>(IMediaControlSurface<TImage> surface) : IDisposable where TImage : class
{
    private static readonly MediaControlMetadata Unnamed = new("OK Player", null, null);

    private CancellationTokenSource? _reading;

    /// <summary>The panel is there for what waits for Play. Not for what is private: it would stand there without a name.</summary>
    public bool ShowsWaiting => surface.Loaded is null && surface.Waiting is { } waiting && !surface.IsPrivate(waiting.Path);

    /// <summary>Something else is loaded or waits, its name has changed, or the private session was switched. What is private loses its
    /// name before this returns.</summary>
    public async Task Refresh()
    {
        Dispose();
        if (surface.Loaded is not { Length: > 0 } path)
        {
            if (ShowsWaiting && surface.Waiting is { } waiting)
                surface.Show(new MediaControlMetadata(waiting.Title, null, null), MediaFormats.IsAudio(waiting.Path), null);
            else
                surface.Clear();
            return;
        }
        bool isAudio = MediaFormats.IsAudio(path);
        if (surface.IsPrivate(path))
        {
            surface.Show(Unnamed, isAudio, null);
            return;
        }
        var reading = _reading = new CancellationTokenSource();
        CancellationToken cancellation = reading.Token;
        try
        {
            // The name comes first, with the icon of the player: a cover or a frame of the film can take seconds.
            MediaControlMetadata metadata = await surface.ReadAsync(path, cancellation);
            TImage? icon = await surface.IconAsync(cancellation);
            if (!MayName())
                return;
            surface.Show(metadata, isAudio, icon);
            if (await surface.PictureAsync(path, cancellation) is { } picture && MayName())
                surface.ShowPicture(picture);
        }
        catch (OperationCanceledException) when (cancellation.IsCancellationRequested)
        {
            // Something newer is shown.
        }

        // Asked again after every wait, whether or not anybody called Refresh meanwhile.
        bool MayName() => _reading == reading && surface.Loaded == path && !surface.IsPrivate(path);
    }

    /// <summary>What is still being read is not shown any more.</summary>
    public void Dispose()
    {
        _reading?.Cancel();
        _reading?.Dispose();
        _reading = null;
    }
}
