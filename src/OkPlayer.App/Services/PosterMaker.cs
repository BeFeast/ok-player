using System;
using System.Globalization;
using System.IO;
using System.Threading;
using System.Threading.Tasks;
using OkPlayer.Core;
using OkPlayer.Mpv;

namespace OkPlayer.App.Services;

/// <summary>Decodes the pictures that <see cref="PosterQueue"/> asks for. Every frame has a libmpv of its own that is
/// closed right after it, so no film stays open between two frames.</summary>
/// <param name="loadedFrame">A frame of the film in the player, from the engine of its seek previews.</param>
/// <param name="player">The engine of the player, or null.</param>
internal sealed class PosterMaker(
    Func<string, double, CancellationToken, Task<string?>> loadedFrame, Func<MpvContext?> player) : IPosterMaker
{
    private static readonly TimeSpan FrameLimit = TimeSpan.FromSeconds(10);
    private const ulong FirstReply = 1UL << 40; // far from the replies the video panel waits for

    private static long _replies;

    public async Task<PosterShot?> FrameAsync(string film, double? seconds, string file, bool loaded, CancellationToken cancel)
    {
        double duration = 0;
        if (loaded)
        {
            if (await loadedFrame(film, seconds ?? 0, cancel).ConfigureAwait(false) is not { } cached)
                return null;
            File.Copy(cached, file, overwrite: true); // that one stays with the seek previews
        }
        else if (await Task.Run(() => DecodeAsync(film, seconds, file, cancel), cancel).ConfigureAwait(false) is { } length)
            duration = length;
        else
            return null;
        return await LumaAsync(file).ConfigureAwait(false) is { } luma ? new PosterShot(luma, duration) : null;
    }

    /// <returns>The length of the film (0 when unknown), or null when there is no frame.</returns>
    private static async Task<double?> DecodeAsync(string film, double? seconds, string file, CancellationToken cancel)
    {
        using var mpv = new MpvContext();
        mpv.SetOption("vo", "null");          // decode only, no window
        mpv.SetOption("audio", "no");
        mpv.SetOption("sid", "no");
        mpv.SetOption("audio-display", "no");
        mpv.SetOption("hwdec", "no");         // reliable, and the GPU stays free
        mpv.SetOption("pause", "yes");
        mpv.SetOption("keep-open", "yes");    // a start beyond the end shows the last frame
        mpv.SetOption("hr-seek", "no");       // a keyframe near the place will do, and is much faster
        mpv.SetOption("vf", "scale=320:-2");
        mpv.SetOption("osc", "no");
        mpv.SetOption("input-default-bindings", "no");
        if (seconds is { } at)
            mpv.SetOption("start", at.ToString("0.###", CultureInfo.InvariantCulture));

        var shown = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        mpv.PlaybackRestart += (_, _) => shown.TrySetResult(true);
        mpv.EndFile += (_, _) => shown.TrySetResult(false);
        mpv.Initialize();
        mpv.Command("loadfile", film, "replace");
        try
        {
            if (!await shown.Task.WaitAsync(FrameLimit, cancel).ConfigureAwait(false))
                return null;
        }
        catch (TimeoutException) { return null; }
        double length = mpv.GetPropertyDouble("duration") ?? 0;
        mpv.Command("screenshot-to-file", file, "video"); // returns when the file is written
        return File.Exists(file) ? length : null;
    }

    public async Task<PosterCover> CoverAsync(string song, string file, bool lookInside, CancellationToken cancel)
    {
        string? cover = await CoverArtService.GetLocalSidecarAsync(song).ConfigureAwait(false);
        bool none = true;
        if (cover is null && lookInside && !cancel.IsCancellationRequested)
            (cover, none) = await CoverArtService.GetEmbeddedWithStatusAsync(song).ConfigureAwait(false);
        if (cover is null)
            return none ? PosterCover.None : PosterCover.Unknown;
        await Task.Run(() => File.Copy(cover, file, overwrite: true), cancel).ConfigureAwait(false);
        return PosterCover.Found;
    }

    public async Task<bool> CaptureAsync(string file, CancellationToken cancel)
    {
        if (player() is not { } engine)
            return false;
        ulong id = FirstReply + (ulong)Interlocked.Increment(ref _replies);
        var written = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        void OnReply(ulong reply, bool ok)
        {
            if (reply == id)
                written.TrySetResult(ok);
        }
        engine.CommandReply += OnReply;
        try
        {
            engine.CommandAsync(id, "screenshot-to-file", file, "video");
            return await written.Task.WaitAsync(FrameLimit, cancel).ConfigureAwait(false);
        }
        catch (Exception ex) when (ex is TimeoutException or MpvException) { return false; }
        finally { engine.CommandReply -= OnReply; }
    }

    /// <summary>Measured by <see cref="ImageLuma"/>. A file that is broken or cut off has no brightness, rather than
    /// that of a black picture.</summary>
    public async Task<double?> LumaAsync(string picture)
    {
        try
        {
            var file = await Windows.Storage.StorageFile.GetFileFromPathAsync(picture).AsTask().ConfigureAwait(false);
            using var stream = await file.OpenAsync(Windows.Storage.FileAccessMode.Read).AsTask().ConfigureAwait(false);
            var decoder = await Windows.Graphics.Imaging.BitmapDecoder.CreateAsync(stream).AsTask().ConfigureAwait(false);
            var pixels = await decoder.GetPixelDataAsync(
                Windows.Graphics.Imaging.BitmapPixelFormat.Bgra8,
                Windows.Graphics.Imaging.BitmapAlphaMode.Ignore,
                new Windows.Graphics.Imaging.BitmapTransform(),
                Windows.Graphics.Imaging.ExifOrientationMode.IgnoreExifOrientation,
                Windows.Graphics.Imaging.ColorManagementMode.DoNotColorManage).AsTask().ConfigureAwait(false);
            return ImageLuma.MeanBgra(pixels.DetachPixelData());
        }
        catch { return null; } // WinRT reports a bad picture with many kinds of exceptions
    }
}
