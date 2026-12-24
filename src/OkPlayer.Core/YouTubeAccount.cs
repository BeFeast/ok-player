using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.Versioning;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Core;

/// <summary>What the resolver needs of the YouTube sign-in. No method throws.</summary>
public interface IYouTubeSignIn
{
    /// <summary>Hand out the live sign-in for one yt-dlp run. Null when the viewer is not signed in or the session
    /// is private.</summary>
    YouTubeSignInRun? Begin();

    /// <summary>Where the cookies file of a run is written.</summary>
    string CookieFolder { get; }
}

/// <summary>The sign-in as it was handed out for one yt-dlp run. It belongs to one version of the saved sign-in:
/// once the viewer signs out, signs in again or begins a private session, the run is stopped and whatever it
/// brings back is dropped. Dispose it when the run and its cookies file are gone.</summary>
public sealed class YouTubeSignInRun : IDisposable
{
    private readonly Func<bool> _allowed;
    private readonly Action<IReadOnlyList<YouTubeCookie>> _rotated;
    private readonly Action? _ended;
    private int _disposed;

    public YouTubeSignInRun(
        IReadOnlyList<YouTubeCookie> cookies, CancellationToken stopped, Func<bool> allowed,
        Action<IReadOnlyList<YouTubeCookie>> rotated, Action? ended = null)
        => (Cookies, Stopped, _allowed, _rotated, _ended) = (cookies, stopped, allowed, rotated, ended);

    public IReadOnlyList<YouTubeCookie> Cookies { get; }

    /// <summary>Cancelled when the sign-in is withdrawn from this run.</summary>
    public CancellationToken Stopped { get; }

    /// <summary>Whether the run may still use the sign-in.</summary>
    public bool Allowed => _allowed();

    /// <summary>YouTube rotated these cookies while yt-dlp used them. Kept only for the same version.</summary>
    public void Rotated(IReadOnlyList<YouTubeCookie> changed) => _rotated(changed);

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) == 0)
            _ended?.Invoke();
    }
}

/// <summary>One try at signing in, in one sign-in window with a browser profile of its own.</summary>
public sealed class YouTubeSignInAttempt
{
    private readonly YouTubeAccount _account;

    internal YouTubeSignInAttempt(YouTubeAccount account, string profileFolder) =>
        (_account, ProfileFolder) = (account, profileFolder);

    /// <summary>The folder of this attempt's browser profile. No other attempt and no browser uses it.</summary>
    public string ProfileFolder { get; }

    /// <summary>Keep the cookies as the viewer's sign-in. False when the attempt was cancelled meanwhile (the window
    /// closed, a private session began, the viewer signed out), when the cookies hold no live sign-in, or when
    /// nothing could be written.</summary>
    public bool Save(IReadOnlyList<YouTubeCookie> cookies) => _account.Commit(this, cookies);

    /// <summary>Whether <see cref="Save"/> can still succeed.</summary>
    public bool Live => _account.IsLive(this);

    /// <summary>The window closes: nothing of this attempt is kept from now on.</summary>
    public void Cancel() => _account.Cancel(this);

    /// <summary>Whether the folder WebView2 says it uses is this attempt's. It can be redirected from outside the
    /// player; then the window must not load anything, and the folder is not the player's to delete.</summary>
    public bool Owns(string? reported)
    {
        if (string.IsNullOrEmpty(reported) || !Path.IsPathFullyQualified(reported))
            return false;
        string ours = Path.TrimEndingDirectorySeparator(Path.GetFullPath(ProfileFolder));
        string theirs = Path.TrimEndingDirectorySeparator(Path.GetFullPath(reported));
        return theirs.Equals(ours, StringComparison.OrdinalIgnoreCase)
            || theirs.StartsWith(ours + Path.DirectorySeparatorChar, StringComparison.OrdinalIgnoreCase);
    }

    /// <summary>Delete this attempt's profile. Its browser lets go of the files a moment after the window closes,
    /// so a refusal is tried again for a while.</summary>
    public bool RemoveProfile(int attempts = 40) => YouTubeAccount.RemoveFolder(ProfileFolder, attempts);
}

/// <summary>What a sign-out removed.</summary>
/// <param name="AccountGone">The saved sign-in is off the disk. Until it is, the viewer is not signed out.</param>
/// <param name="FilesGone">No cookies file of a lookup is left.</param>
/// <param name="ProfilesGone">No profile of a sign-in window is left.</param>
public sealed record YouTubeSignOutResult(bool AccountGone, bool FilesGone, bool ProfilesGone)
{
    public bool Complete => AccountGone && FilesGone && ProfilesGone;
}

/// <summary>The YouTube sign-in the viewer made in the player's own window. Between starts it is one file that only
/// this Windows account can decrypt. Every hand-out belongs to a version of it; signing in and signing out begin a
/// new version, and a private session, a sign-out and the end of the player stop the yt-dlp runs that hold one.
/// Safe to call from any thread.</summary>
public sealed class YouTubeAccount : IYouTubeSignIn
{
    internal const string FileName = "youtube-account.bin";
    private const long MaxBytes = 1024 * 1024;
    private static readonly TimeSpan RunsEndWithin = TimeSpan.FromSeconds(15);

    private sealed class ActiveRun
    {
        public CancellationTokenSource Stop { get; } = new();

        /// <summary>Set under the lock: from then on the run may not use the sign-in.</summary>
        public bool Withdrawn { get; set; }
        public TaskCompletionSource Ended { get; } = new(TaskCreationOptions.RunContinuationsAsynchronously);
    }

    private readonly object _gate = new();
    private readonly string _directory;
    private readonly IDataProtector _protector;
    private readonly Func<long> _now;
    private readonly Func<bool> _isPrivate;
    private readonly List<ActiveRun> _runs = new();
    private YouTubeSignInAttempt? _attempt;
    private long _version;

    /// <param name="directory">The player's own folder of this Windows user.</param>
    /// <param name="isPrivate">Whether the session is private now. Asked every time the sign-in is touched.</param>
    [SupportedOSPlatform("windows")]
    public YouTubeAccount(string directory, Func<bool> isPrivate)
        : this(directory, new WindowsDataProtector(), () => DateTimeOffset.UtcNow.ToUnixTimeSeconds(), isPrivate) { }

    internal YouTubeAccount(string directory, IDataProtector protector, Func<long> now, Func<bool>? isPrivate = null)
    {
        (_directory, _protector, _now, _isPrivate) = (directory, protector, now, isPrivate ?? (() => false));
        // Nothing runs yet and no sign-in window is open, so whatever is there was left by a player that ended in
        // the middle of a lookup, or before the browser of its sign-in window had let go of the profile.
        YouTubeCookieFile.RemoveLeftovers(CookieFolder, TimeSpan.Zero);
        RemoveFolder(ProfilesFolder, attempts: 1);
    }

    /// <summary>The sign-in was made, changed or removed. Raised on the thread that did it.</summary>
    public event Action? Changed;

    private string FilePath => Path.Combine(_directory, FileName);

    /// <summary>Holds one folder per sign-in window, each gone when its window is.</summary>
    public string ProfilesFolder => Path.Combine(_directory, "youtube-signin-profiles");

    public string CookieFolder => Path.Combine(_directory, "youtube-cookies");

    /// <summary>A live sign-in is saved. Says nothing about whether it may be used now.</summary>
    public bool SignedIn
    {
        get
        {
            lock (_gate)
                return Load() is not null;
        }
    }

    /// <summary>Something of a sign-in is on disk, live or not: there is something for a sign-out to remove.</summary>
    public bool HasData
    {
        get
        {
            try
            {
                return Path.Exists(FilePath) || YouTubeCookieFile.AnyLeft(CookieFolder)
                    || (Directory.Exists(ProfilesFolder) && Directory.EnumerateFileSystemEntries(ProfilesFolder).Any());
            }
            catch (Exception e) when (IsStorageFailure(e))
            {
                return true;
            }
        }
    }

    public YouTubeSignInRun? Begin()
    {
        lock (_gate)
        {
            if (_isPrivate() || Load() is not { } cookies)
                return null;
            long version = _version;
            var active = new ActiveRun();
            _runs.Add(active);
            return new YouTubeSignInRun(
                cookies, active.Stop.Token,
                allowed: () =>
                {
                    lock (_gate)
                        return version == _version && !active.Withdrawn && !_isPrivate();
                },
                rotated: changed => Rotated(version, changed),
                ended: () =>
                {
                    lock (_gate)
                        _runs.Remove(active);
                    active.Ended.TrySetResult();
                });
        }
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

    /// <summary>Begin a try at signing in. An earlier one that is still open is cancelled.</summary>
    /// <returns>Null in a private session, which makes no sign-in.</returns>
    public YouTubeSignInAttempt? BeginSignIn()
    {
        lock (_gate)
        {
            _attempt = null;
            if (_isPrivate())
                return null;
            return _attempt = new YouTubeSignInAttempt(this, Path.Combine(ProfilesFolder, Guid.NewGuid().ToString("N")));
        }
    }

    internal bool IsLive(YouTubeSignInAttempt attempt)
    {
        lock (_gate)
            return ReferenceEquals(_attempt, attempt) && !_isPrivate();
    }

    internal void Cancel(YouTubeSignInAttempt attempt)
    {
        lock (_gate)
        {
            if (ReferenceEquals(_attempt, attempt))
                _attempt = null;
        }
    }

    /// <summary>The permission is checked under the lock that publishes the file, so a window that closed, a
    /// private session that began or a sign-out cannot be overtaken by a save that was already on its way.</summary>
    internal bool Commit(YouTubeSignInAttempt attempt, IReadOnlyList<YouTubeCookie> cookies)
    {
        ActiveRun[] runs;
        lock (_gate)
        {
            if (!ReferenceEquals(_attempt, attempt) || _isPrivate() || !Store(cookies))
                return false;
            _attempt = null;
            _version++; // another sign-in: what earlier runs bring back is not for it
            runs = Withdraw();
        }
        Stop(runs);
        Changed?.Invoke();
        return true;
    }

    /// <summary>Keep the cookies of a sign-in just made, as an attempt of its own.</summary>
    public bool Save(IReadOnlyList<YouTubeCookie> cookies) => BeginSignIn()?.Save(cookies) ?? false;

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

    private void Rotated(long version, IReadOnlyList<YouTubeCookie> changed)
    {
        if (changed.Count == 0)
            return;
        lock (_gate)
        {
            // Only for the sign-in they were handed out from, and never in a private session.
            if (version != _version || _isPrivate())
                return;
            if (Load() is { } saved)
                Store(YouTubeCookies.Merge(saved, changed));
        }
    }

    /// <summary>Under the lock: the runs lose the sign-in at once.</summary>
    private ActiveRun[] Withdraw()
    {
        ActiveRun[] runs = _runs.ToArray();
        foreach (ActiveRun run in runs)
            run.Withdrawn = true;
        return runs;
    }

    /// <summary>After the lock: tell the runs to stop. What a run does when it is told (kill yt-dlp, delete its
    /// cookies file, give itself back) may take a moment and may need the lock, so nothing waits for it here.</summary>
    /// <returns>Done when every run has ended.</returns>
    private static Task Stop(ActiveRun[] runs)
    {
        foreach (ActiveRun run in runs)
        {
            try { run.Stop.Cancel(); }
            catch (AggregateException) { /* a callback of the run failed; it is stopped all the same */ }
        }
        return Task.WhenAll(runs.Select(run => run.Ended.Task));
    }

    /// <summary>A private session began: an open sign-in window keeps nothing, and the yt-dlp runs that hold the
    /// sign-in stop. Runs without it are not touched. The saved sign-in stays for later.</summary>
    public void PrivateBegan()
    {
        ActiveRun[] runs;
        lock (_gate)
        {
            _attempt = null;
            runs = Withdraw();
        }
        Stop(runs);
    }

    /// <summary>The player closes: stop the runs that hold the sign-in, wait for their cookies files to go, and
    /// remove what is left of them.</summary>
    public bool Shutdown(TimeSpan? wait = null)
    {
        ActiveRun[] runs;
        lock (_gate)
        {
            _attempt = null;
            runs = Withdraw();
        }
        bool inTime = Wait(Stop(runs), wait ?? TimeSpan.FromSeconds(5));
        return YouTubeCookieFile.RemoveLeftovers(CookieFolder, TimeSpan.Zero) && inTime;
    }

    /// <summary>Remove the sign-in. First it is withdrawn from everything that holds it, then the yt-dlp runs
    /// with it are stopped and waited for, and only then the files go: the saved cookies, the cookies files of
    /// lookups and the profiles of sign-in windows. The sign-in window must be closed first. The profiles are
    /// deleted outside the lock, because their browser may hold them for seconds, and only those that were there
    /// when the sign-in was removed: a sign-in window opened meanwhile keeps its own.</summary>
    /// <returns>What is off the disk. Calling again tries again.</returns>
    public YouTubeSignOutResult SignOut(TimeSpan? wait = null)
    {
        ActiveRun[] runs;
        string[] profiles;
        lock (_gate)
        {
            _version++; // from here on no run may use or bring back the sign-in
            _attempt = null;
            runs = Withdraw();
            // Listed in the same breath: a sign-in window opened from now on is not this sign-out's to clear.
            profiles = ListProfiles();
        }
        Wait(Stop(runs), wait ?? RunsEndWithin);
        bool account, files;
        lock (_gate)
        {
            account = Delete(FilePath) && !Path.Exists(FilePath);
            files = YouTubeCookieFile.RemoveLeftovers(CookieFolder, TimeSpan.Zero) && !YouTubeCookieFile.AnyLeft(CookieFolder);
        }
        bool profilesGone = RemoveProfiles(profiles);
        Changed?.Invoke();
        return new YouTubeSignOutResult(account, files, profilesGone);
    }

    private string[] ListProfiles()
    {
        try
        {
            return Directory.Exists(ProfilesFolder) ? Directory.GetFileSystemEntries(ProfilesFolder) : [];
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            return [ProfilesFolder]; // unreadable: say that something is left
        }
    }

    /// <summary>Delete these profiles and nothing else, then their folder if it is empty.</summary>
    private bool RemoveProfiles(string[] profiles)
    {
        bool gone = true;
        foreach (string profile in profiles)
            gone &= File.Exists(profile) ? Delete(profile) : RemoveFolder(profile, attempts: 40);
        try
        {
            if (Directory.Exists(ProfilesFolder))
                Directory.Delete(ProfilesFolder); // only when nothing is in it
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { /* a newer window's profile is there */ }
        return gone;
    }

    private static bool Wait(Task ended, TimeSpan limit)
    {
        try { return ended.Wait(limit); }
        catch (AggregateException) { return true; }
    }

    /// <summary>Delete a folder of the player's own, trying again while something holds it.</summary>
    /// <returns>False when it is still there.</returns>
    internal static bool RemoveFolder(string path, int attempts)
    {
        for (int attempt = 0; ; attempt++)
        {
            try
            {
                var folder = new DirectoryInfo(path);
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
