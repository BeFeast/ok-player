using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.Versioning;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using System.Threading;

namespace OkPlayer.Core;

/// <summary>The cookies file of one yt-dlp run: readable by this user only, and gone when disposed. The rule is the
/// shared core's (<c>okp_core::youtube_access::CookieFile</c>). The file is the only place where the sign-in is
/// in clear text on disk, and only while yt-dlp runs.</summary>
public sealed class YouTubeCookieFile : IDisposable
{
    internal const string Prefix = "okp-youtube-cookies-";
    private const string Suffix = ".txt";

    // Longer than any lookup may take, so the file of a run in progress is never taken for a leftover.
    internal static readonly TimeSpan AbandonedAfter = TimeSpan.FromHours(1);

    private YouTubeCookieFile(string path) => Path = path;

    public string Path { get; }

    /// <summary>Write the account cookies to a new file in <paramref name="directory"/>.</summary>
    /// <exception cref="IOException">The file could not be made private or written. Nothing is left.</exception>
    public static YouTubeCookieFile Write(string directory, IReadOnlyList<YouTubeCookie> cookies)
    {
        RemoveLeftovers(directory, AbandonedAfter);
        string path = System.IO.Path.Combine(directory, Prefix + Guid.NewGuid().ToString("N") + Suffix);
        try
        {
            if (OperatingSystem.IsWindows())
                Directory.CreateDirectory(directory);
            else
                Directory.CreateDirectory(directory, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
            using (FileStream file = OperatingSystem.IsWindows() ? CreateForThisUser(path) : CreateOwnerOnly(path))
            {
                byte[] text = new UTF8Encoding(false).GetBytes(YouTubeCookies.NetscapeText(cookies));
                file.Write(text);
            }
            return new YouTubeCookieFile(path);
        }
        catch (Exception)
        {
            Remove(path);
            // Fixed wording and no inner exception: nothing of the cookies or of a path may travel in an error.
            throw new IOException("The YouTube cookies file could not be created.");
        }
    }

    [UnsupportedOSPlatform("windows")]
    private static FileStream CreateOwnerOnly(string path) => new(path, new FileStreamOptions
    {
        Mode = FileMode.CreateNew,
        Access = FileAccess.Write,
        Share = FileShare.None,
        UnixCreateMode = UnixFileMode.UserRead | UnixFileMode.UserWrite,
    });

    /// <summary>A file with one access rule: this Windows user. Nothing is inherited from the folder.</summary>
    [SupportedOSPlatform("windows")]
    private static FileStream CreateForThisUser(string path)
    {
        using WindowsIdentity identity = WindowsIdentity.GetCurrent();
        SecurityIdentifier user = identity.User ?? throw new IOException("No Windows user.");
        var security = new FileSecurity();
        security.SetAccessRuleProtection(isProtected: true, preserveInheritance: false);
        security.SetOwner(user);
        security.AddAccessRule(new FileSystemAccessRule(user, FileSystemRights.FullControl, AccessControlType.Allow));
        return new FileInfo(path).Create(
            FileMode.CreateNew, FileSystemRights.Read | FileSystemRights.Write, FileShare.None, 4096, FileOptions.None, security);
    }

    /// <summary>The cookies the file holds now.</summary>
    public IReadOnlyList<YouTubeCookie> ReadBack() => YouTubeCookies.ParseNetscape(File.ReadAllText(Path));

    public void Dispose() => Remove(Path);

    /// <summary>Delete the file. One that is held, by a virus scan for instance, is emptied first, so that what
    /// stays until <see cref="RemoveLeftovers"/> holds nothing.</summary>
    private static void Remove(string path)
    {
        for (int attempt = 0; attempt < 20; attempt++)
        {
            try
            {
                File.Delete(path); // no error when the file is not there
                return;
            }
            catch (DirectoryNotFoundException) { return; }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                try { File.WriteAllBytes(path, Array.Empty<byte>()); }
                catch (Exception inner) when (inner is IOException or UnauthorizedAccessException) { /* still held */ }
                Thread.Sleep(50);
            }
        }
    }

    /// <summary>Delete what a run left when the player itself ended in the middle of it.</summary>
    /// <param name="olderThan">Zero when no run can be in progress, as at the start of the player.</param>
    /// <returns>False when a file that was due is still there.</returns>
    public static bool RemoveLeftovers(string directory, TimeSpan olderThan)
    {
        bool gone = true;
        try
        {
            if (!Directory.Exists(directory))
                return true;
            foreach (string path in Directory.GetFiles(directory, Prefix + "*" + Suffix))
            {
                try
                {
                    if (DateTime.UtcNow - File.GetLastWriteTimeUtc(path) >= olderThan)
                        File.Delete(path);
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException)
                {
                    gone = false; // the next run tries again
                }
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            gone = false;
        }
        return gone;
    }

    /// <summary>Whether a cookies file of any run is on disk.</summary>
    public static bool AnyLeft(string directory)
    {
        try { return Directory.Exists(directory) && Directory.GetFiles(directory, Prefix + "*" + Suffix).Length > 0; }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { return true; }
    }
}
