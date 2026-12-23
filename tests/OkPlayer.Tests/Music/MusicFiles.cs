using System.Buffers.Binary;
using System.Text;
using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

/// <summary>A folder of its own for each test, and tiny audio files with real tags.</summary>
public abstract class MusicFiles : IDisposable
{
    protected string Root { get; } = Path.Combine(Path.GetTempPath(), $"okplayer-music-{Guid.NewGuid():N}");

    protected MusicFiles() => Directory.CreateDirectory(Root);

    public void Dispose()
    {
        GC.SuppressFinalize(this);
        try { Directory.Delete(Root, recursive: true); } catch (IOException) { }
    }

    protected string At(string relative) => Path.Combine([Root, .. relative.Split('/')]);

    /// <summary>Write a file; without content it has none that a tag reader would understand.</summary>
    protected string Write(string relative, byte[]? content = null)
    {
        string path = At(relative);
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllBytes(path, content ?? [1, 2, 3]);
        return path;
    }

    protected static byte[] Join(params byte[][] parts) => parts.SelectMany(part => part).ToArray();

    protected static byte[] Little(int value)
    {
        var data = new byte[4];
        BinaryPrimitives.WriteInt32LittleEndian(data, value);
        return data;
    }

    protected static byte[] Big(int value)
    {
        var data = new byte[4];
        BinaryPrimitives.WriteInt32BigEndian(data, value);
        return data;
    }

    protected static byte[] VorbisComments(params string[] fields) => Join(
        Little(4), "test"u8.ToArray(), Little(fields.Length),
        Join(fields.Select(Encoding.UTF8.GetBytes).Select(text => Join(Little(text.Length), text)).ToArray()));

    /// <summary>Two seconds of FLAC with comments, as a header without sound.</summary>
    protected static byte[] Flac(params string[] fields)
    {
        var info = new byte[34];
        BinaryPrimitives.WriteUInt64BigEndian(info.AsSpan(10), 44100UL << 44 | 15UL << 36 | 88200);
        byte[] comments = VorbisComments(fields);
        return Join("fLaC"u8.ToArray(), Big(34), info, Big(unchecked((int)0x84000000) | comments.Length), comments);
    }

    protected static MusicScan Scan(params string[] roots) => new MusicScanner().Scan(roots);

    protected static MusicLibrary Library(params string[] roots) => new(Scan(roots).Tracks);
}
