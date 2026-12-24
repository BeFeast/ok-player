using System;
using System.IO;
using System.Linq;
using System.Security;
using System.Threading;

namespace OkPlayer.Core;

/// <summary>Thrown by a reader when a newer version of the player wrote the file.</summary>
public sealed class NewerFileException() : Exception("The file was written by a newer version of the player.");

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

    /// <summary>A newer version of the player wrote the file. It is <see cref="Unread"/> too, and so never
    /// replaced.</summary>
    public bool Newer { get; private set; }

    /// <summary>The last text read made no sense.</summary>
    public bool Damaged { get; private set; }

    /// <summary>Read the file. A missing one counts as read.</summary>
    /// <param name="parse">Takes the text. A <see cref="NewerFileException"/> means that the file has to stay as it is;
    /// whatever else it throws, that the file is damaged.</param>
    /// <returns>False when the file is in use, may not be read or is of a newer player.</returns>
    public bool Read(Action<string> parse, int retries = Retries)
    {
        string text;
        Newer = false;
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
        catch (NewerFileException) { return !(Unread = Newer = true); }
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
                File.WriteAllText(Staged(path), text);
                File.Move(Staged(path), path, overwrite: true);
                return true;
            }
            catch (Exception ex) when (IsRefusal(ex))
            {
                if (attempt < Retries)
                {
                    Thread.Sleep(Pause);
                    continue;
                }
                try { File.Delete(Staged(path)); }
                catch (Exception left) when (IsRefusal(left)) { /* the next write replaces it */ }
                return false;
            }
        }
    }

    /// <summary>Where a new text is written before it takes the place of the old one. Another running copy of the
    /// player has a place of its own.</summary>
    internal static string Staged(string path) => $"{path}.{Environment.ProcessId}.tmp";

    /// <summary>Copy a damaged file to <c>name.unreadable-seconds</c>, the name the shared core uses. An earlier copy
    /// is never replaced. Throws when a file that is there cannot be copied, and it must not be replaced then.</summary>
    internal static void KeepCopy(string path, long unixSeconds)
    {
        string kept = $"{path}.unreadable-{unixSeconds}", free = kept;
        for (int number = 1; Path.Exists(free); number++)
            free = $"{kept}-{number}";
        // Not asked first whether the file is there: File.Exists also says no when it may not look.
        try { File.Copy(path, free, overwrite: false); }
        catch (Exception ex) when (ex is FileNotFoundException or DirectoryNotFoundException) { return; /* nothing to keep */ }
        DropOldCopies(path, free);
    }

    /// <summary>How many copies stay beside one file, as in the shared core: the largest and the latest. A file that is
    /// damaged at every start leaves small copies, and the first one had all of the viewer's.</summary>
    internal const int Copies = 10;

    /// <param name="made">The new copy. It stays: the clock may have been ahead when the others were made.</param>
    private static void DropOldCopies(string path, string made)
    {
        string prefix = Path.GetFileName(path) + ".unreadable-";
        try
        {
            string folder = Path.GetDirectoryName(Path.GetFullPath(path))!;
            var copies = Directory.GetFiles(folder, prefix + "*")
                .Where(copy => Path.GetFileName(copy) != Path.GetFileName(made))
                .Select(copy => (copy, age: Path.GetFileName(copy)[prefix.Length..].Split('-')))
                .Where(copy => copy.age.Length <= 2 && copy.age.All(part => ulong.TryParse(part, out _)))
                .OrderByDescending(copy => ulong.Parse(copy.age[0]))
                .ThenByDescending(copy => copy.age.Length == 2 ? ulong.Parse(copy.age[1]) : 0);
            var old = copies.ToList();
            // Of several of one size, the first that was made: it is the last here.
            string? largest = old.Select(copy => copy.copy).Reverse().MaxBy(copy => new FileInfo(copy).Length);
            foreach (var (copy, _) in old.Where(copy => copy.copy != largest).Skip(Copies - 2))
                File.Delete(copy);
        }
        catch (Exception ex) when (IsRefusal(ex)) { /* the next copy tries again */ }
    }

    private static bool IsRefusal(Exception ex) => ex is IOException or UnauthorizedAccessException or SecurityException;
}
