using System.Diagnostics;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Playlist lookup. A script stands in for yt-dlp, so nothing leaves this computer.</summary>
public sealed class PlaylistPreviewTests : IDisposable
{
    private const string Page = "https://www.youtube.com/playlist?list=PL1234567890";

    private readonly string _data = Directory.CreateTempSubdirectory("okp-preview-").FullName;

    public void Dispose() => Directory.Delete(_data, recursive: true);

    [Fact]
    public void Another_address_is_refused_before_any_lookup() =>
        Assert.Equal(PlaylistPreviewError.InvalidInput,
            Assert.Throws<PlaylistPreviewException>(() => PlaylistPreview.Read(_data, "https://example.com/")).Error);

    [Fact]
    public void Text_that_would_change_on_the_way_is_refused()
    {
        Assert.Throws<ArgumentException>("url", () => PlaylistPreview.Read(_data, Page + "\0x"));
        Assert.Throws<ArgumentException>("url", () => PlaylistPreview.Read(_data, "\ud800"));
        Assert.Throws<ArgumentException>("dataDirectory", () => PlaylistPreview.Read("relative", Page));
    }

    [Fact]
    public void A_lookup_cancelled_before_it_starts_does_not_run()
    {
        using var cancel = new CancellationTokenSource();
        cancel.Cancel();

        Assert.Throws<OperationCanceledException>(() => PlaylistPreview.Read(_data, Page, cancel.Token));
    }

    [UnixFact]
    public void Entries_come_back_in_order_with_plain_labels()
    {
        Extractor("""
            echo '{"entries":[{"id":"dQw4w9WgXcQ","title":"Песня 🎵"},{"id":"aaaaaaaaaaa","title":"token=secret"}]}'
            """);

        Assert.Equal(
            [
                new("Песня 🎵", new PlaylistSource.YouTube("https://www.youtube.com/watch?v=dQw4w9WgXcQ")),
                new("Video 2", new PlaylistSource.YouTube("https://www.youtube.com/watch?v=aaaaaaaaaaa")),
            ],
            PlaylistPreview.Read(_data, Page));
    }

    [UnixFact]
    public void Failures_of_the_lookup_are_told_apart()
    {
        Extractor("exit 1");
        Assert.Equal(PlaylistPreviewError.PlaylistUnavailable,
            Assert.Throws<PlaylistPreviewException>(() => PlaylistPreview.Read(_data, Page)).Error);

        Extractor("""echo '{"playlist_count":1000000,"entries":[{"id":"dQw4w9WgXcQ","title":"a"}]}'""");
        Assert.Equal(PlaylistPreviewError.PlaylistTooLong,
            Assert.Throws<PlaylistPreviewException>(() => PlaylistPreview.Read(_data, Page)).Error);
    }

    [UnixFact]
    public void A_running_lookup_can_be_cancelled()
    {
        var started = Path.Combine(_data, "started");
        Extractor($"touch '{started}'\nexec sleep 60");
        using var cancel = new CancellationTokenSource();
        var clock = Stopwatch.StartNew();
        var watcher = Task.Run(async () =>
        {
            while (!File.Exists(started) && clock.Elapsed < TimeSpan.FromSeconds(20))
                await Task.Delay(10);
            clock.Restart();
            cancel.Cancel();
        });

        Assert.Throws<OperationCanceledException>(() => PlaylistPreview.Read(_data, Page, cancel.Token));
        Assert.True(watcher.IsCompleted || watcher.Wait(TimeSpan.FromSeconds(5)));
        Assert.True(File.Exists(started));
        // Well before the core's own time limit, which would end the lookup too.
        Assert.True(clock.Elapsed < TimeSpan.FromSeconds(8), $"Took {clock.Elapsed} after the cancellation.");
    }

    [Fact]
    public unsafe void The_library_itself_refuses_null_and_bad_utf8()
    {
        OkpCore.EnsureLoaded();
        using var none = new PlaylistPreviewHandle();
        using var preview = NativeMethods.okp_playlist_preview_new();
        NativeMethods.okp_playlist_preview_cancel(none);
        fixed (byte* data = Utf8Text.Encode(_data, "data"), url = Utf8Text.Encode(Page, "url"), bad = new byte[] { 0xFF, 0 })
        {
            OwnedUtf8Handle[] replies =
            [
                NativeMethods.okp_playlist_preview_request(none, data, url),
                NativeMethods.okp_playlist_preview_request(preview, null, url),
                NativeMethods.okp_playlist_preview_request(preview, data, null),
                NativeMethods.okp_playlist_preview_request(preview, data, bad),
            ];
            foreach (var reply in replies)
                using (reply)
                    Assert.True(reply.IsInvalid);
        }
    }

    /// <summary>Put a script where the core looks for its own copy of yt-dlp.</summary>
    private void Extractor(string script)
    {
        var file = Path.Combine(Directory.CreateDirectory(Path.Combine(_data, "tools", "yt-dlp")).FullName, "yt-dlp");
        File.WriteAllText(file, "#!/bin/sh\n" + script + "\n");
        if (!OperatingSystem.IsWindows())
            File.SetUnixFileMode(file, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
    }
}

/// <summary>A test that needs a shell script as a program.</summary>
internal sealed class UnixFactAttribute : FactAttribute
{
    public const string Reason = "Windows cannot start a shell script as a program.";

    public UnixFactAttribute()
    {
        if (OperatingSystem.IsWindows())
            Skip = Reason;
    }
}

internal sealed class UnixTheoryAttribute : TheoryAttribute
{
    public UnixTheoryAttribute()
    {
        if (OperatingSystem.IsWindows())
            Skip = UnixFactAttribute.Reason;
    }
}
