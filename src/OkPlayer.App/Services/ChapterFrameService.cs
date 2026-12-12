using System.Runtime.InteropServices;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml.Media.Imaging;
using OkPlayer.App.ViewModels;
using OkPlayer.Mpv;
using Windows.Storage.Streams;

namespace OkPlayer.App.Services;

/// <summary>
/// The open Chapters panel borrows the playback engine's yt-dlp result. Rust
/// selects and crops the sheets. Only the individual JPEGs reach WinUI, and
/// none of the remote frames enter the local thumbnail service's disk cache.
/// </summary>
internal sealed class ChapterFrameService : IDisposable
{
    private const string HookResult = "user-data/mpv/ytdl/json-subprocess-result/stdout";
    private readonly Dictionary<long, BitmapImage> _images = new();
    private ChapterInfo[] _rows = [];
    private CancellationTokenSource? _request;
    private string? _page;
    private bool _disposed;

    // The view calls Show and Reset on the UI thread. Consecutive notifications
    // during a collection rebuild only replace the bindings for this request.
    public void Show(string url, MpvContext mpv, IEnumerable<ChapterInfo> chapters)
    {
        if (_disposed)
            return;
        if (_page != url)
            Reset();

        _rows = chapters.Where(row => !row.IsUserDefined).ToArray();
        foreach (var row in _rows)
            if (_images.TryGetValue(Milliseconds(row.Time), out var image))
                row.Thumbnail = image;
        if (_rows.Length == 0 || _request is not null)
            return;

        _page = url;
        _request = new CancellationTokenSource();
        var token = _request.Token;
        var ui = DispatcherQueue.GetForCurrentThread();
        _ = Task.Run(() =>
        {
            try
            {
                // Synchronous libmpv reads must stay off the render thread.
                if (token.IsCancellationRequested || !File.Exists(Path.Combine(AppContext.BaseDirectory, "okp_ffi.dll")))
                    return;
                string? metadata = mpv.GetPropertyString(HookResult);
                if (string.IsNullOrEmpty(metadata) || token.IsCancellationRequested)
                    return;
                ReadFrames(url, metadata,
                    () => token.IsCancellationRequested ? (byte)0 : (byte)1,
                    (time, pointer, length) =>
                    {
                        // A reverse P/Invoke must never propagate an exception.
                        try
                        {
                            if (token.IsCancellationRequested)
                                return;
                            var bytes = new byte[checked((int)length)];
                            Marshal.Copy(pointer, bytes, 0, bytes.Length);
                            ui.TryEnqueue(() => _ = PublishAsync(time, bytes, token));
                        }
                        catch (Exception) { /* an unavailable frame leaves its title and time */ }
                    });
            }
            catch (Exception) { /* older libmpv or a missing optional bridge */ }
        }, token);
    }

    private async Task PublishAsync(double time, byte[] bytes, CancellationToken token)
    {
        if (token.IsCancellationRequested)
            return;
        try
        {
            using var stream = new InMemoryRandomAccessStream();
            using (var writer = new DataWriter(stream))
            {
                writer.WriteBytes(bytes);
                await writer.StoreAsync();
                writer.DetachStream();
            }
            stream.Seek(0);
            var image = new BitmapImage();
            await image.SetSourceAsync(stream);
            if (token.IsCancellationRequested)
                return;

            long key = Milliseconds(time);
            _images[key] = image;
            foreach (var row in _rows)
                if (Milliseconds(row.Time) == key)
                    row.Thumbnail = image;
        }
        catch (Exception) { /* invalid JPEG or a closing window */ }
    }

    private static long Milliseconds(double seconds) =>
        (long)Math.Round(seconds * 1000, MidpointRounding.AwayFromZero);

    public void Reset()
    {
        _request?.Cancel();
        _request?.Dispose();
        _request = null;
        foreach (var row in _rows)
            row.Thumbnail = null;
        _rows = [];
        _images.Clear();
        _page = null;
    }

    public void Dispose()
    {
        _disposed = true;
        Reset();
    }

    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    private delegate byte Active();

    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    private delegate void Publish(double time, IntPtr bytes, nuint length);

    [DefaultDllImportSearchPaths(DllImportSearchPath.AssemblyDirectory | DllImportSearchPath.System32)]
    [DllImport("okp_ffi.dll", CallingConvention = CallingConvention.Cdecl, EntryPoint = "okp_chapter_frames_read")]
    private static extern void ReadFrames(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string url,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string metadata,
        Active active, Publish publish);
}
