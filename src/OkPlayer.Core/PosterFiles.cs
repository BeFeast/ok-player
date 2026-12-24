using System;
using System.Collections.Generic;
using System.IO;
using System.Security.Cryptography;
using System.Text;

namespace OkPlayer.Core;

/// <summary>The pictures the player makes for Home and History, all in one folder of its own.</summary>
public static class PosterFiles
{
    /// <summary>What an entry names instead of a picture when its file has none to show, so that it is not looked for
    /// again on every visit.</summary>
    public const string None = "(none)";

    private const int NameLength = 2 * SHA1.HashSizeInBytes;

    /// <summary>The name, without an extension, of the picture for a history entry.</summary>
    public static string NameFor(string path) => Convert.ToHexString(SHA1.HashData(Encoding.UTF8.GetBytes(path)));

    /// <summary>Delete the pictures no entry has any more. Only files in <paramref name="folder"/> that are named as
    /// the player names them: a cover beside a film is never touched, whatever an entry says.</summary>
    /// <param name="entries">The path of every entry, and the picture it names.</param>
    internal static void DeleteUnused(string folder, IEnumerable<(string Path, string? Poster)> entries)
    {
        var used = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var (path, poster) in entries)
        {
            used.Add(NameFor(path)); // also when the entry does not name it, as after a private session
            if (poster is not null)
                used.Add(StemOf(poster)); // an entry that was moved keeps its picture under the old name
        }
        try
        {
            foreach (string file in Directory.EnumerateFiles(folder))
                if (IsOurs(Path.GetFileName(file)) && !used.Contains(StemOf(file)))
                    TryDelete(file);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { /* the next removal tries again */ }
    }

    private static string StemOf(string file)
    {
        string name = file[(file.LastIndexOfAny(['/', '\\']) + 1)..];
        int dot = name.IndexOf('.');
        return dot < 0 ? name : name[..dot];
    }

    /// <summary>A picture, or one whose download was cut off.</summary>
    private static bool IsOurs(string name) =>
        name.Length > NameLength && name.AsSpan(0, NameLength).IndexOfAnyExcept("0123456789ABCDEF") < 0
        && name[NameLength..] is var rest
        && (rest is ".png" or ".jpg"
            || (rest.StartsWith(".jpg.", StringComparison.Ordinal) && rest.EndsWith(".tmp", StringComparison.Ordinal)));

    private static void TryDelete(string file)
    {
        try { File.Delete(file); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { /* the next removal tries again */ }
    }
}
