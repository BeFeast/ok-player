using System;
using System.IO;
using System.Security;
using System.Threading;

namespace OkPlayer.Core;

/// <summary>A file with something of the viewer's, which is read once and then always replaced as a whole. What could
/// not be read is never lost to such a replacement: while the file is in use nothing is written, and a damaged one is
/// copied beside it first. Not for use from several threads at a time.</summary>
public sealed class ViewerFile(string path)
{
    /// <summary>How often a file in use is tried again. Defender and the search indexer lock a file under
    /// <c>%APPDATA%</c> for a moment, mostly right after it was written.</summary>
    public const int Retries = 8;
    private const int Pause = 30; // milliseconds

    /// <summary>The file is there, and what is in it is not known. <see cref="Write"/> refuses until
    /// <see cref="Read"/> succeeds.</summary>
    public bool Unread { get; private set; }

    /// <summary>The last text read made no sense.</summary>
    public bool Damaged { get; private set; }

    /// <summary>Read the file. A missing one counts as read.</summary>
    /// <param name="parse">Takes the text. Whatever it throws means that the file is damaged.</param>
    /// <returns>False when the file is in use or may not be read.</returns>
    public bool Read(Action<string> parse, int retries = Retries)
    {
        string text;
        for (int attempt = 0; ; attempt++)
        {
            try
            {
                text = File.ReadAllText(path);
                break;
            }
            catch (Exception ex) when (ex is FileNotFoundException or DirectoryNotFoundException)
            {
                return !(Unread = Damaged = false);
            }
            catch (Exception ex) when (IsRefusal(ex))
            {
                if (attempt >= retries)
                    return !(Unread = true);
                Thread.Sleep(Pause);
            }
        }
        Unread = Damaged = false;
        try { parse(text); }
        catch (Exception) { Damaged = true; }
        return true;
    }

    /// <summary>Replace the file in one step, so that a crash cannot leave half of it.</summary>
    /// <returns>False when nothing was written.</returns>
    public bool Write(string text)
    {
        if (Unread)
            return false;
        for (int attempt = 0; ; attempt++)
        {
            try
            {
                if (Damaged)
                    KeepCopy(path, DateTimeOffset.UtcNow.ToUnixTimeSeconds());
                Damaged = false;
                File.WriteAllText(path + ".tmp", text);
                File.Move(path + ".tmp", path, overwrite: true);
                return true;
            }
            catch (Exception ex) when (IsRefusal(ex))
            {
                if (attempt >= Retries)
                    return false;
                Thread.Sleep(Pause);
            }
        }
    }

    /// <summary>Copy a damaged file to <c>name.unreadable-seconds</c>, the name the shared core uses. An earlier copy
    /// is never replaced.</summary>
    internal static void KeepCopy(string path, long unixSeconds)
    {
        string kept = $"{path}.unreadable-{unixSeconds}", free = kept;
        for (int number = 1; Path.Exists(free); number++)
            free = $"{kept}-{number}";
        if (File.Exists(path))
            File.Copy(path, free, overwrite: false);
    }

    private static bool IsRefusal(Exception ex) => ex is IOException or UnauthorizedAccessException or SecurityException;
}
