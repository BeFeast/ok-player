using System.Diagnostics;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>A test of what only a core with <c>live-mpv</c> can do. Without a usable library it runs and
/// fails.</summary>
internal sealed class LiveMpvFactAttribute : FactAttribute
{
    public LiveMpvFactAttribute()
    {
        if (OkpCore.TryLoad(out _) && !OkpCore.HasLiveMpv)
            Skip = "The core was built without live-mpv.";
    }
}

/// <summary>A test of how the bindings refuse a core without <c>live-mpv</c>.</summary>
internal sealed class DefaultCoreFactAttribute : FactAttribute
{
    public DefaultCoreFactAttribute()
    {
        if (OkpCore.TryLoad(out _) && OkpCore.HasLiveMpv)
            Skip = "The core was built with live-mpv.";
    }
}

/// <summary>Tests that start real engines take turns.</summary>
[CollectionDefinition(Name)]
public sealed class RealEngine
{
    public const string Name = "Real engine";
}

internal static class Eventually
{
    /// <summary>Wait for something another thread does. Ends as soon as it holds.</summary>
    public static void True(Func<bool> condition, string what) => True(condition, () => what);

    public static void True(Func<bool> condition, Func<string> what)
    {
        var clock = Stopwatch.StartNew();
        while (!condition())
        {
            if (clock.Elapsed > TimeSpan.FromSeconds(40))
                Assert.Fail($"Timed out: {what()}.");
            Thread.Sleep(10);
        }
    }
}

/// <summary>A directory for one test, with small media files.</summary>
internal sealed class MediaScratch : IDisposable
{
    public string Path { get; } = Directory.CreateTempSubdirectory("okp-media-").FullName;

    public string File(string name) => System.IO.Path.Combine(Path, name);

    public string Write(string name, string text)
    {
        System.IO.File.WriteAllText(File(name), text);
        return File(name);
    }

    /// <summary>Four seconds of raw video, red for the first two and blue after, 320 by 180.</summary>
    public string Film(string name = "film.y4m")
    {
        const int width = 320, height = 180;
        using var file = System.IO.File.Create(File(name));
        file.Write("YUV4MPEG2 W320 H180 F10:1 Ip A1:1 C420mpeg2\n"u8);
        for (var i = 0; i < 40; i++)
        {
            var (y, u, v) = i < 20 ? (81, 90, 240) : (41, 240, 110);
            file.Write("FRAME\n"u8);
            file.Write(Plane(y, width * height));
            file.Write(Plane(u, width * height / 4));
            file.Write(Plane(v, width * height / 4));
        }
        return File(name);

        static byte[] Plane(int value, int size)
        {
            var plane = new byte[size];
            Array.Fill(plane, (byte)value);
            return plane;
        }
    }

    /// <summary>A 440 Hz tone as a WAV file.</summary>
    public static byte[] Tone(double seconds)
    {
        const int rate = 8000;
        var samples = (int)(rate * seconds);
        using var bytes = new MemoryStream();
        using var writer = new BinaryWriter(bytes);
        writer.Write("RIFF"u8);
        writer.Write(36 + samples * 2);
        writer.Write("WAVEfmt "u8);
        writer.Write(16);
        writer.Write((short)1);
        writer.Write((short)1);
        writer.Write(rate);
        writer.Write(rate * 2);
        writer.Write((short)2);
        writer.Write((short)16);
        writer.Write("data"u8);
        writer.Write(samples * 2);
        for (var i = 0; i < samples; i++)
            writer.Write((short)(Math.Sin(i * 440 * Math.Tau / rate) * 4000));
        return bytes.ToArray();
    }

    /// <summary>The pixel in the middle of a B, G, R, unused image.</summary>
    public static (int Blue, int Green, int Red) Centre(byte[]? image, int width, int height)
    {
        Assert.NotNull(image);
        Assert.Equal(width * height * 4, image.Length);
        var at = (height / 2 * width + width / 2) * 4;
        return (image[at], image[at + 1], image[at + 2]);
    }

    public static void AssertRed((int Blue, int Green, int Red) pixel) =>
        Assert.True(pixel is { Red: > 200, Green: < 60, Blue: < 60 }, $"Not red: {pixel}.");

    public static void AssertBlue((int Blue, int Green, int Red) pixel) =>
        Assert.True(pixel is { Blue: > 200, Green: < 60, Red: < 60 }, $"Not blue: {pixel}.");

    public void Dispose() => Directory.Delete(Path, recursive: true);
}
