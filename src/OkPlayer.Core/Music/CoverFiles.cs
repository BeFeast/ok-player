using System;
using System.Collections.Generic;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Threading.Tasks;

namespace OkPlayer.Core.Music;

/// <summary>What came of taking the picture out of a song.</summary>
public enum CoverTaken
{
    Written,
    /// <summary>The song certainly has none.</summary>
    None,
    /// <summary>It may work another time: the song was locked or slow.</summary>
    Failed,
}

/// <summary>The pictures that were taken out of songs, as PNG files in a folder of the player. A picture has its name only
/// once it is whole, and a song is opened for it once, however many ask at the same time.</summary>
/// <param name="take">Take the picture out of a song and write it to a file. Runs on a shared thread.</param>
public sealed class CoverFiles(string folder, Func<string, string, CoverTaken> take)
{
    private static ReadOnlySpan<byte> Begin => [0x89, (byte)'P', (byte)'N', (byte)'G', 0x0D, 0x0A, 0x1A, 0x0A];
    private static ReadOnlySpan<byte> End => [0, 0, 0, 0, (byte)'I', (byte)'E', (byte)'N', (byte)'D', 0xAE, 0x42, 0x60, 0x82];

    private readonly Dictionary<string, Task<(string?, bool)>> _running = new(StringComparer.Ordinal);

    /// <summary>The picture of a song, taken out of it unless that was done before. Never throws.</summary>
    /// <returns>The file, or null, and then whether the song certainly has no picture.</returns>
    public Task<(string? Path, bool DefinitelyNone)> GetAsync(string song) => Find(song, anew: false);

    /// <summary>Take it out once more: Windows could not read the file.</summary>
    public Task<(string? Path, bool DefinitelyNone)> RenewAsync(string song) => Find(song, anew: true);

    private Task<(string?, bool)> Find(string song, bool anew)
    {
        lock (_running)
        {
            if (_running.TryGetValue(song, out Task<(string?, bool)>? running))
                return running;
            Task<(string?, bool)> task = Task.Run(() =>
            {
                try { return Take(song, anew); }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException or NotSupportedException)
                {
                    return (null, false);
                }
                finally
                {
                    lock (_running)
                        _running.Remove(song);
                }
            });
            return _running[song] = task;
        }
    }

    private (string?, bool) Take(string song, bool anew)
    {
        var info = new FileInfo(song);
        byte[] name = SHA1.HashData(Encoding.UTF8.GetBytes($"{song}|{info.LastWriteTimeUtc.Ticks}|{info.Length}"));
        string file = Path.Combine(folder, Convert.ToHexString(name)[..16].ToLowerInvariant() + ".png");
        if (!anew && IsWhole(file))
            return (file, false);
        Directory.CreateDirectory(folder);
        string part = Path.ChangeExtension(file, ".part.png"); // the next try writes over what a player that was ended has left
        CoverTaken taken = take(song, part);
        if (taken != CoverTaken.Written || !IsWhole(part))
            return (null, taken == CoverTaken.None);
        try { File.Move(part, file, overwrite: true); }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            if (!IsWhole(file)) // else it is being read
                throw;
        }
        return (file, false);
    }

    /// <summary>It begins and ends as a PNG does. Earlier versions gave a picture its name before it was written, and one that
    /// was cut off then would stay for good.</summary>
    private static bool IsWhole(string file)
    {
        if (!File.Exists(file))
            return false;
        using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        if (stream.Length < Begin.Length + End.Length)
            return false;
        Span<byte> bytes = stackalloc byte[End.Length];
        stream.ReadExactly(bytes[..Begin.Length]);
        if (!bytes[..Begin.Length].SequenceEqual(Begin))
            return false;
        stream.Seek(-End.Length, SeekOrigin.End);
        stream.ReadExactly(bytes);
        return bytes.SequenceEqual(End);
    }
}
