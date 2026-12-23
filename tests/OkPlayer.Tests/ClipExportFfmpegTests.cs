using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>Runs where the app's own lookup finds an <c>ffmpeg.exe</c>, and is reported as skipped elsewhere.</summary>
public sealed class FfmpegFactAttribute : FactAttribute
{
    public FfmpegFactAttribute()
    {
        if (!FfmpegRunner.IsAvailable)
            Skip = "Needs ffmpeg.exe next to the tests or on PATH.";
    }
}

/// <summary>Whole exports through the app's ffmpeg wrapper and a real ffmpeg.</summary>
public sealed class ClipExportFfmpegTests : IDisposable
{
    private readonly string _dir = Directory.CreateTempSubdirectory("okp clip ").FullName;

    public void Dispose() => Directory.Delete(_dir, recursive: true);

    private string At(string name) => Path.Combine(_dir, name);

    private static Task Ffmpeg(params string[] args)
        => FfmpegRunner.RunAsync(["-nostdin", "-loglevel", "error", "-y", .. args], _ => { }, CancellationToken.None);

    private static Task<ClipResult> Export(string source, double duration, ClipRange range, string destination,
        ClipFormat format = ClipFormat.Video, bool audio = true, IProgress<ClipProgress>? progress = null, CancellationToken ct = default)
        => ClipExportJob.RunAsync(new ClipRequest(source, duration, range, format, audio, destination), FfmpegRunner.RunAsync, progress, ct);

    /// <summary>Six seconds, red and then blue from 0:03, with one keyframe, so only a decoding cut is exact.</summary>
    private async Task<string> RedThenBlue(string name)
    {
        string film = At(name);
        await Ffmpeg("-f", "lavfi", "-i", "color=red:s=320x240:r=25:d=3", "-f", "lavfi", "-i", "color=blue:s=320x240:r=25:d=3",
            "-f", "lavfi", "-i", "sine=d=6", "-filter_complex", "[0][1]concat=n=2:v=1[v]", "-map", "[v]", "-map", "2",
            "-c:v", "libx264", "-g", "1000", "-sc_threshold", "0", "-c:a", "aac", "-metadata", "title=SecretTitle", film);
        return film;
    }

    private async Task<byte[]> FirstPixel(string clip)
    {
        string raw = At("pixel.rgb");
        await Ffmpeg("-i", clip, "-frames:v", "1", "-vf", "scale=1:1", "-pix_fmt", "rgb24", "-f", "rawvideo", raw);
        byte[] pixel = await File.ReadAllBytesAsync(raw);
        File.Delete(raw);
        return pixel;
    }

    private static Task ReadStream(string clip, string stream) => Ffmpeg("-i", clip, "-map", stream, "-f", "null", "-");

    [FfmpegFact]
    public async Task Cuts_exactly_and_drops_the_title()
    {
        string film = await RedThenBlue("Мой фильм & 100% 'co' %03d.mkv");
        string clip = At("Клип & 'co' %03d.mp4");
        ClipResult result = await Export(film, 6, new ClipRange(3, 5.5), clip);

        Assert.InRange(result.Duration, 2.4, 2.6);
        byte[] pixel = await FirstPixel(clip);
        Assert.True(pixel[2] > 200 && pixel[0] < 50, $"the first frame is not blue: {string.Join(',', pixel)}");
        await ReadStream(clip, "0:a:0");
        Assert.DoesNotContain("SecretTitle", System.Text.Encoding.Latin1.GetString(await File.ReadAllBytesAsync(clip)));
        Assert.Equal(2, Directory.GetFiles(_dir).Length);
    }

    [FfmpegFact]
    public async Task Leaves_the_sound_out_on_request()
    {
        string film = await RedThenBlue("film.mkv"), clip = At("clip.mp4");
        await Export(film, 6, new ClipRange(1, 3), clip, audio: false);
        await ReadStream(clip, "0:v:0");
        await Assert.ThrowsAsync<FfmpegException>(() => ReadStream(clip, "0:a:0"));
    }

    [FfmpegFact]
    public async Task Makes_a_gif()
    {
        string film = await RedThenBlue("film.mkv"), clip = At("clip.gif");
        ClipResult result = await Export(film, 6, new ClipRange(1, 3), clip, ClipFormat.Gif);
        Assert.InRange(result.Duration, 1.8, 2.2);
        Assert.Equal("GIF89a"u8.ToArray(), (await File.ReadAllBytesAsync(clip))[..6]);
    }

    [FfmpegFact]
    public async Task Takes_a_picture_with_odd_sides()
    {
        string film = At("odd.mkv");
        await Ffmpeg("-f", "lavfi", "-i", "testsrc=s=321x241:d=3", "-c:v", "ffv1", "-pix_fmt", "yuv420p", film);
        await Export(film, 3, new ClipRange(0, 2), At("clip.mp4"));
    }

    [FfmpegFact]
    public async Task Takes_the_sound_of_a_song_without_its_cover()
    {
        string cover = At("cover.png"), song = At("song.mp3"), clip = At("clip.mp4");
        await Ffmpeg("-f", "lavfi", "-i", "color=lime:s=64x64", "-frames:v", "1", cover);
        await Ffmpeg("-f", "lavfi", "-i", "sine=d=4", "-i", cover, "-map", "0", "-map", "1", "-c:v", "copy",
            "-disposition:v", "attached_pic", song);
        await ReadStream(song, "0:v:0"); // the cover is there
        Assert.InRange((await Export(song, 4, new ClipRange(1, 3), clip)).Duration, 1.9, 2.1);
        await Assert.ThrowsAsync<FfmpegException>(() => ReadStream(clip, "0:v:0"));
    }

    [FfmpegFact]
    public async Task A_file_that_is_not_media_fails_and_leaves_nothing()
    {
        await File.WriteAllTextAsync(At("film.mkv"), "not a film");
        var error = await Assert.ThrowsAsync<ClipExportException>(() => Export(At("film.mkv"), 6, new ClipRange(1, 3), At("clip.mp4")));
        Assert.IsType<FfmpegException>(error.InnerException);
        Assert.Equal([At("film.mkv")], Directory.GetFiles(_dir));
    }

    [FfmpegFact]
    public async Task A_playlist_posing_as_media_cannot_reach_the_network()
    {
        using var server = new System.Net.Sockets.TcpListener(System.Net.IPAddress.Loopback, 0);
        server.Start();
        int port = ((System.Net.IPEndPoint)server.LocalEndpoint).Port;
        string list = At("film.m3u8");
        await File.WriteAllTextAsync(list,
            $"#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nhttp://127.0.0.1:{port}/a.ts\n#EXT-X-ENDLIST\n");

        using var limit = new CancellationTokenSource(TimeSpan.FromSeconds(20)); // a connection would wait forever
        await Assert.ThrowsAsync<ClipExportException>(
            () => Export(list, 6, new ClipRange(1, 3), At("clip.mp4"), ct: limit.Token));
        Assert.False(server.Pending());
        Assert.Equal([list], Directory.GetFiles(_dir));
    }

    [FfmpegFact]
    public async Task Cancelling_stops_ffmpeg_and_deletes_the_partial_file()
    {
        string film = At("long.mkv");
        await Ffmpeg("-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30:d=120", "-c:v", "libx264", "-preset", "ultrafast", film);
        using var cancel = new CancellationTokenSource();
        long partial = -1;
        var progress = new OnProgress(() =>
        {
            partial = Directory.GetFiles(_dir, "*.partial.mp4").Length;
            cancel.Cancel();
        });

        await Assert.ThrowsAnyAsync<OperationCanceledException>(
            () => Export(film, 120, new ClipRange(0, 120), At("clip.mp4"), progress: progress, ct: cancel.Token));
        Assert.Equal(1, partial); // it was cancelled in the middle of the work
        Assert.Equal([film], Directory.GetFiles(_dir));
    }

    private sealed class OnProgress(Action action) : IProgress<ClipProgress>
    {
        public void Report(ClipProgress value) => action();
    }
}
