using System.Collections.Concurrent;
using OkPlayer.App.Services;
using OkPlayer.Mpv;

namespace OkPlayer.Tests.Render;

/// <summary>The window asks for the pictures above the seek bar, and never waits for the engine that makes them.</summary>
[Collection("engine probe")]
public sealed class ThumbnailServiceTests : IDisposable
{
    private static readonly TimeSpan Soon = TimeSpan.FromSeconds(10);

    private readonly string _folder = Directory.CreateTempSubdirectory("okplayer-thumbs-").FullName;
    private readonly ConcurrentQueue<(string Call, Thread Thread)> _calls = new();
    private readonly ThumbnailService _thumbs;

    public ThumbnailServiceTests()
    {
        MpvContext.OnCall = call => _calls.Enqueue((call, Thread.CurrentThread));
        // The disk answers at once, so nothing but the service itself takes the work off the thread of the window.
        _thumbs = new ThumbnailService(_folder, Task.FromResult);
    }

    public void Dispose()
    {
        _thumbs.Dispose();
        MpvContext.OnCall = null;
        Microsoft.UI.Xaml.Media.CompositionTarget.Trace.Clear();
        Directory.Delete(_folder, recursive: true);
    }

    /// <summary>Ask from a thread that is not of the pool, as the one of the window.</summary>
    /// <returns>The answer, and what the engine was asked for on that thread.</returns>
    private async Task<(T Answer, string[] InTheWindow)> FromTheWindowAsync<T>(Func<Task<T>> ask)
    {
        Task<T>? answer = null;
        var window = new Thread(() => answer = ask()) { IsBackground = true };
        window.Start();
        Assert.True(window.Join(Soon));
        T result = await answer!.WaitAsync(Soon);
        return (result, [.. _calls.Where(call => call.Thread == window).Select(call => call.Call)]);
    }

    [Fact]
    public async Task The_window_does_not_wait_for_the_engine_to_open_a_file()
    {
        var (ready, inTheWindow) = await FromTheWindowAsync(() => _thumbs.OpenAsync("film"));
        Assert.True(ready);
        Assert.Equal(["create", "loadfile"], _calls.Select(call => call.Call));
        Assert.Empty(inTheWindow);
    }

    [Fact]
    public async Task The_window_does_not_wait_for_the_engine_to_make_a_picture()
    {
        Assert.True(await _thumbs.OpenAsync("film"));
        _calls.Clear();
        var (picture, inTheWindow) = await FromTheWindowAsync(() => _thumbs.GetThumbnailAsync(12));
        Assert.True(File.Exists(picture));
        Assert.Equal(["duration", "seek", "screenshot-to-file"], _calls.Select(call => call.Call));
        Assert.Empty(inTheWindow);
    }

    [Fact]
    public async Task A_picture_that_is_there_already_is_given_at_once_and_without_the_engine()
    {
        Assert.True(await _thumbs.OpenAsync("film"));
        string? made = await _thumbs.GetThumbnailAsync(12);
        _calls.Clear();
        Task<string?> again = _thumbs.GetThumbnailAsync(12.5);
        Assert.True(again.IsCompleted);
        Assert.Equal(made, await again);
        Assert.Empty(_calls);
    }

    [Fact]
    public async Task A_picture_nobody_wants_any_more_is_not_made()
    {
        Assert.True(await _thumbs.OpenAsync("film"));
        _calls.Clear();
        Assert.Null(await _thumbs.GetThumbnailAsync(12, () => true));
        Assert.Empty(_calls);
    }
}
