using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.Versioning;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Core;

/// <summary>What the resolver needs of the YouTube sign-in. No method throws.</summary>
public interface IYouTubeSignIn
{
    /// <summary>The cookies of the live sign-in, or null when the viewer is not signed in.</summary>
    IReadOnlyList<YouTubeCookie>? Cookies();

    /// <summary>YouTube rotated these cookies while yt-dlp used them.</summary>
    void Rotated(IReadOnlyList<YouTubeCookie> changed);

    /// <summary>Where the cookies file of a run is written.</summary>
    string CookieFolder { get; }
}

/// <summary>The YouTube sign-in the viewer made in the player's own window. Between starts it is one file that only
/// this Windows account can decrypt. The profile of the sign-in window lives beside it and goes when the window
/// closes; <see cref="SignOut"/> removes both. Safe to call from any thread.</summary>
public sealed class YouTubeAccount : IYouTubeSignIn
{
    internal const string FileName = "youtube-account.bin";
    private const long MaxBytes = 1024 * 1024;

    private readonly object _gate = new();
    private readonly string _directory;
    private readonly IDataProtector _protector;
    private readonly Func<long> _now;

    /// <param name="directory">The player's own folder of this Windows user.</param>
    [SupportedOSPlatform("windows")]
    public YouTubeAccount(string directory)
        : this(directory, new WindowsDataProtector(), () => DateTimeOffset.UtcNow.ToUnixTimeSeconds()) { }

    internal YouTubeAccount(string directory, IDataProtector protector, Func<long> now)
    {
        (_directory, _protector, _now) = (directory, protector, now);
        // Nothing runs yet and no sign-in window is open, so whatever is there was left by a player that ended in
        // the middle of a lookup, or before the browser of its sign-in window had let go of the profile.
        YouTubeCookieFile.RemoveLeftovers(CookieFolder, TimeSpan.Zero);
        RemoveProfile(attempts: 1);
    }

    /// <summary>The sign-in was made, changed or removed. Raised on the thread that did it.</summary>
    public event Action? Changed;

    private string FilePath => Path.Combine(_directory, FileName);

    /// <summary>The folder of the sign-in window's own browser profile. No other browser uses it.</summary>
    public string ProfileFolder => Path.Combine(_directory, "youtube-signin-profile");

    public string CookieFolder => Path.Combine(_directory, "youtube-cookies");

    public bool SignedIn => Cookies() is not null;

    public IReadOnlyList<YouTubeCookie>? Cookies()
    {
        lock (_gate)
            return Load();
    }

    private IReadOnlyList<YouTubeCookie>? Load()
    {
        byte[]? plain = null;
        try
        {
            var file = new FileInfo(FilePath);
            if (!file.Exists || file.LinkTarget is not null || file.Length > MaxBytes)
                return null;
            plain = _protector.Unprotect(ReadFile());
            var cookies = YouTubeCookies.ParseNetscape(Encoding.UTF8.GetString(plain))
                .Where(YouTubeCookies.IsAccountCookie).ToList();
            return YouTubeCookies.HasSignIn(cookies, _now()) ? cookies : null;
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            return null;
        }
        finally
        {
            if (plain is not null)
                CryptographicOperations.ZeroMemory(plain);
        }
    }

    // A virus scanner may hold the file for a moment. That must not look like being signed out.
    private byte[] ReadFile()
    {
        for (int attempt = 0; ; attempt++)
        {
            try { return File.ReadAllBytes(FilePath); }
            catch (Exception e) when (attempt < ViewerFile.Retries && e is IOException or UnauthorizedAccessException)
            {
                Thread.Sleep(30);
            }
        }
    }

    /// <summary>Keep the cookies of a sign-in just made. Only the account cookies are kept.</summary>
    /// <returns>False when they hold no live YouTube sign-in, or nothing could be written.</returns>
    public bool Save(IReadOnlyList<YouTubeCookie> cookies)
    {
        bool saved;
        lock (_gate)
            saved = Store(cookies);
        if (saved)
            Changed?.Invoke();
        return saved;
    }

    private bool Store(IReadOnlyList<YouTubeCookie> cookies)
    {
        var account = cookies.Where(YouTubeCookies.IsAccountCookie).ToList();
        if (!YouTubeCookies.HasSignIn(account, _now()))
            return false;
        byte[]? plain = null;
        string staged = $"{FilePath}.{Guid.NewGuid():N}.tmp";
        try
        {
            plain = Encoding.UTF8.GetBytes(YouTubeCookies.NetscapeText(account));
            Directory.CreateDirectory(_directory);
            File.WriteAllBytes(staged, _protector.Protect(plain)); // never the clear text
            File.Move(staged, FilePath, overwrite: true);
            return true;
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            Delete(staged);
            return false;
        }
        finally
        {
            if (plain is not null)
                CryptographicOperations.ZeroMemory(plain);
        }
    }

    public void Rotated(IReadOnlyList<YouTubeCookie> changed)
    {
        if (changed.Count == 0)
            return;
        lock (_gate)
        {
            // Only a sign-in that is still there: a sign-out during the lookup stays a sign-out.
            if (Load() is { } saved)
                Store(YouTubeCookies.Merge(saved, changed));
        }
    }

    /// <summary>Remove the sign-in: the saved cookies, the profile of the sign-in window and whatever a lookup
    /// left. The sign-in window must be closed first, or its browser still holds the profile.</summary>
    /// <returns>False when something is still on disk. Calling again tries again.</returns>
    public bool SignOut()
    {
        bool gone;
        lock (_gate)
        {
            gone = Delete(FilePath);
            YouTubeCookieFile.RemoveLeftovers(CookieFolder, TimeSpan.Zero);
            gone &= RemoveProfile();
        }
        Changed?.Invoke();
        return gone;
    }

    /// <summary>Delete the profile of the sign-in window. Its browser lets go of the files a moment after the
    /// window closes, so a refusal is tried again for a while.</summary>
    /// <returns>False when it is still there.</returns>
    public bool RemoveProfile(int attempts = 40)
    {
        for (int attempt = 0; ; attempt++)
        {
            try
            {
                var folder = new DirectoryInfo(ProfileFolder);
                if (!folder.Exists)
                    return true;
                if (folder.LinkTarget is not null)
                    folder.Delete(); // the link itself, never what it points at
                else
                    folder.Delete(recursive: true);
                return true;
            }
            catch (DirectoryNotFoundException) { return true; }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                if (attempt + 1 >= attempts)
                    return false;
                Thread.Sleep(250);
            }
        }
    }

    private static bool Delete(string path)
    {
        try
        {
            File.Delete(path); // no error when the file is not there
            return true;
        }
        catch (DirectoryNotFoundException) { return true; }
        catch (Exception e) when (IsStorageFailure(e)) { return false; }
    }

    private static bool IsStorageFailure(Exception e) =>
        e is IOException or UnauthorizedAccessException or CryptographicException or NotSupportedException
            or System.Security.SecurityException or ArgumentException;
}
