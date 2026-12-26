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

    /// <summary>The viewer can sign in here at all. False in a second player, whose sign-in window never opens.</summary>
    bool Available { get; }
}

/// <summary>Whether the subscriptions of the viewer can be read.</summary>
public enum YouTubeFeedAccess
{
    Ready,

    /// <summary>There is no sign-in, or one made when the player asked for it only for videos YouTube refuses.</summary>
    SignedOut,

    /// <summary>A sign-in is saved and no longer good.</summary>
    Expired,

    /// <summary>A private session. Whether there is a sign-in was not read.</summary>
    Private,

    /// <inheritdoc cref="YouTubeAccountState.OtherPlayer"/>
    OtherPlayer,

    /// <inheritdoc cref="YouTubeAccountState.StorageUnavailable"/>
    StorageUnavailable,
}

/// <summary>Whose the lists on the disk are.</summary>
public enum YouTubeListsOwner
{
    /// <summary>The sign-in that is saved now read them.</summary>
    Ours,

    /// <summary>Another one did, or may have.</summary>
    Another,

    /// <summary>This player has no sign-in for them and knows of none that had.</summary>
    Unknown,
}

/// <summary>What the list of subscriptions needs of the YouTube sign-in. No method throws. Both may read the
/// disk.</summary>
public interface IYouTubeFeedSignIn
{
    YouTubeFeedAccess FeedAccess();

    /// <summary>Hand out the live sign-in for one request of the subscriptions. Null unless
    /// <see cref="FeedAccess"/> is <see cref="YouTubeFeedAccess.Ready"/>.</summary>
    YouTubeSignInRun? BeginFeed();

    YouTubeListsOwner ListsOwner();

    /// <summary>Nothing of another sign-in is among the lists on the disk any more: from now on they belong to the
    /// one that is saved, or to none.</summary>
    void ListsSettled();
}

/// <summary>The sign-in as it was handed out for one yt-dlp run, or for one request of the subscriptions. It belongs to one version of the saved sign-in:
/// once the viewer signs out, signs in again or begins a private session, the run is stopped and whatever it
/// brings back is dropped. Dispose it when the run and its cookies file are gone.</summary>
public sealed class YouTubeSignInRun : IDisposable
{
    private readonly Func<bool> _allowed;
    private readonly Action<IReadOnlyList<YouTubeCookie>> _rotated;
    private readonly Action? _ended;
    private readonly Action<string>? _learned;
    private int _disposed;

    public YouTubeSignInRun(
        IReadOnlyList<YouTubeCookie> cookies, CancellationToken stopped, Func<bool> allowed,
        Action<IReadOnlyList<YouTubeCookie>> rotated, Action? ended = null, string? channel = null,
        Action<string>? learned = null)
        => (Cookies, Stopped, _allowed, _rotated, _ended, Channel, _learned)
            = (cookies, stopped, allowed, rotated, ended, channel, learned);

    public IReadOnlyList<YouTubeCookie> Cookies { get; }

    /// <summary>Which channel of the account its lists are of, in the words of the core. Null until YouTube said it,
    /// and for a yt-dlp run, which has no use for it.</summary>
    public string? Channel { get; }

    /// <summary>Cancelled when the sign-in is withdrawn from this run.</summary>
    public CancellationToken Stopped { get; }

    /// <summary>Whether the run may still use the sign-in.</summary>
    public bool Allowed => _allowed();

    /// <summary>YouTube rotated these cookies while yt-dlp used them. Kept only for the same version.</summary>
    public void Rotated(IReadOnlyList<YouTubeCookie> changed) => _rotated(changed);

    /// <summary>YouTube said which channel it is. Kept with the cookies, as long as they are, and only for the same
    /// version.</summary>
    public void Learned(string channel) => _learned?.Invoke(channel);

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
    /// so a refusal is tried again for a while. Until it is gone the account says that something is left.</summary>
    public bool RemoveProfile(int attempts = 40)
    {
        bool gone = YouTubeAccount.RemoveFolder(ProfileFolder, attempts);
        if (gone)
            _account.ProfileRemoved();
        return gone;
    }
}

/// <summary>What a sign-out removed.</summary>
/// <param name="AccountGone">The saved sign-in is off the disk. Until it is, the viewer is not signed out.</param>
/// <param name="FilesGone">No cookies file of a lookup is left.</param>
/// <param name="ProfilesGone">No profile of a sign-in window is left.</param>
/// <param name="ListsGone">The saved lists of the account's subscriptions are gone.</param>
public sealed record YouTubeSignOutResult(bool AccountGone, bool FilesGone, bool ProfilesGone, bool ListsGone = true)
{
    public bool Complete => AccountGone && FilesGone && ProfilesGone && ListsGone;
}

/// <summary>What Settings shows about the sign-in.</summary>
public enum YouTubeAccountState
{
    NotSignedIn,
    SignedIn,

    /// <summary>No live sign-in, and files of an earlier one are still on disk.</summary>
    LeftoverFiles,

    /// <summary>A private session, with something saved. What it is was not read.</summary>
    PrivateSaved,

    /// <summary>A private session, with nothing saved.</summary>
    PrivateNothing,

    /// <summary>Another OK Player that runs already holds the sign-in. This one neither uses nor changes it.</summary>
    OtherPlayer,

    /// <summary>The player cannot write to its own folder, so it cannot keep a sign-in.</summary>
    StorageUnavailable,
}

/// <summary>The YouTube sign-in the viewer made in the player's own window. Between starts it is one file that only
/// this Windows account can decrypt. Every hand-out belongs to a version of it; signing in and signing out begin a
/// new version, and a private session, a sign-out and the end of the player stop the yt-dlp runs that hold one.
/// Safe to call from any thread.</summary>
public sealed class YouTubeAccount : IYouTubeSignIn, IYouTubeFeedSignIn, IDisposable
{
    internal const string FileName = "youtube-account.bin";
    internal const string LockName = "youtube-account.lock";

    /// <summary>A line of the saved sign-in: the viewer was told that it also reads the subscriptions. A sign-in
    /// without it was made for refused videos only and serves nothing else. A random name of the sign-in follows, new
    /// for every one, so that the lists it read can be told from those of another.</summary>
    internal const string ForFeeds = "# OK Player: subscriptions ";

    /// <summary>A line of the saved sign-in: <see cref="YouTubeSignInRun.Channel"/>. Not there in one of an earlier
    /// version, and until YouTube was asked.</summary>
    internal const string OfChannel = "# OK Player: channel ";
    private const int MaxChannel = 256;

    /// <summary>Holds the name of the sign-in that read the saved lists. It says nothing about the account.</summary>
    internal const string ListsName = "youtube-lists-owner";
    private const long MaxBytes = 1024 * 1024;
    private static readonly TimeSpan RunsEndWithin = TimeSpan.FromSeconds(15);

    private sealed class ActiveRun(IReadOnlyList<YouTubeCookie> cookies)
    {
        /// <summary>The cookies as the run knows them: those it was given, with those it has brought back.</summary>
        public IReadOnlyList<YouTubeCookie> Known { get; set; } = cookies;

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
    private FileStream? _owner; // held for as long as this player runs; null while another player has it
    private readonly CancellationTokenSource _ended = new();
    private bool _disposed;
    private bool _storageBroken; // the last try at taking the sign-in failed on the folder itself, not on another player
    private long _committed = -1; // the version the last sign-in made
    private YouTubeSignInAttempt? _attempt;
    private long _version;
    private bool _hidden; // a sign-out could not delete the saved sign-in yet: until it ends there is none

    /// <param name="directory">The player's own folder of this Windows user.</param>
    /// <param name="isPrivate">Whether the session is private now. Asked every time the sign-in is touched.</param>
    [SupportedOSPlatform("windows")]
    public YouTubeAccount(string directory, Func<bool> isPrivate)
        : this(directory, new WindowsDataProtector(), () => DateTimeOffset.UtcNow.ToUnixTimeSeconds(), isPrivate) { }

    internal YouTubeAccount(string directory, IDataProtector protector, Func<long> now, Func<bool>? isPrivate = null)
    {
        (_directory, _protector, _now, _isPrivate) = (directory, protector, now, isPrivate ?? (() => false));
        _owner = TakeOwnership();
        if (_owner is not null)
            ClearLeftovers(); // otherwise the files belong to the player that runs already
    }

    // Nothing of this player runs and it has no sign-in window open, so whatever is there was left by a player
    // that ended in the middle of a lookup, of a save, or before the browser of its sign-in window had let go of
    // the profile.
    private void ClearLeftovers()
    {
        YouTubeCookieFile.RemoveLeftovers(CookieFolder, TimeSpan.Zero);
        RemoveStaged();
        try
        {
            if (new DirectoryInfo(ProfilesFolder).LinkTarget is not null)
            {
                RemoveFolder(ProfilesFolder, attempts: 1); // the link alone: what is behind it is not the player's
                return;
            }
        }
        catch (Exception e) when (IsStorageFailure(e)) { return; } // nobody knows what it is, so nothing goes
        string[] held = Remove(ListProfiles() ?? []);
        RemoveProfilesFolder();
        if (held.Length > 0)
            Clearing = RemoveHeld(held);
    }

    /// <summary>The browser of the player before this one may let go of its profile only seconds after that player has
    /// ended. Neither the start nor the lock waits for it. Only these profiles go: a sign-in window that opens meanwhile
    /// has one of its own.</summary>
    private async Task RemoveHeld(string[] held)
    {
        int all = held.Length;
        try
        {
            for (int attempt = 0; attempt < 120 && held.Length > 0; attempt++)
            {
                await Task.Delay(250, _ended.Token).ConfigureAwait(false);
                held = Remove(held);
            }
        }
        catch (OperationCanceledException) { return; } // the next start goes on with them
        RemoveProfilesFolder();
        if (held.Length < all)
            Changed?.Invoke();
    }

    /// <summary>The removal of what the start could not remove at once.</summary>
    internal Task Clearing { get; private set; } = Task.CompletedTask;

    /// <summary>Under the lock. A player that started while the one before it was still closing has no sign-in at
    /// first; it asks again each time, and once the other has let go it does what its start could not.</summary>
    private bool Owns()
    {
        if (_owner is not null)
            return true;
        if (_disposed)
            return false;
        if ((_owner = TakeOwnership()) is null)
            return false;
        if (_attempt is null && _runs.Count == 0)
            ClearLeftovers();
        return true;
    }

    /// <summary>One player at a time has the sign-in: the one that holds this file open. A second one, after a
    /// failed hand-over to the first or from another installed copy, would clear the first one's cookies file
    /// and mix up what the two write.</summary>
    private FileStream? TakeOwnership()
    {
        _storageBroken = true;
        try
        {
            Directory.CreateDirectory(_directory);
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            return null; // no folder to keep anything in
        }
        try
        {
            var owner = new FileStream(
                Path.Combine(_directory, LockName), FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
            _storageBroken = false;
            return owner;
        }
        catch (IOException e) when (!IsDiskFull(e))
        {
            _storageBroken = false; // the file is there and somebody has it open: another player
            return null;
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            return null; // no access, or no room
        }
    }

    private static bool IsDiskFull(IOException e) => (e.HResult & 0xFFFF) is 0x70 or 0x27; // disk full, handle disk full

    /// <summary>This player has the sign-in. False while another OK Player that runs holds it.</summary>
    public bool Available
    {
        get
        {
            lock (_gate)
                return Owns();
        }
    }

    public void Dispose()
    {
        lock (_gate)
        {
            _disposed = true;
            _ended.Cancel();
            _owner?.Dispose();
            _owner = null;
        }
    }

    /// <returns>Null when the folder cannot be listed: then one may be there.</returns>
    private string[]? Staged()
    {
        try
        {
            return Directory.Exists(_directory) ? Directory.GetFiles(_directory, FileName + ".*.tmp") : [];
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            return null;
        }
    }

    // What a save left when the player ended in the middle of it. Encrypted, and still nobody's to keep.
    private bool RemoveStaged()
    {
        if (Staged() is not { } left)
            return false; // not known to be gone
        bool gone = true;
        foreach (string staged in left)
            gone &= Delete(staged);
        return gone;
    }

    /// <summary>What to show in Settings. A private session reads and decrypts nothing for it.</summary>
    public YouTubeAccountState State()
    {
        if (!Available)
            return _storageBroken ? YouTubeAccountState.StorageUnavailable : YouTubeAccountState.OtherPlayer;
        if (_isPrivate())
            return HasData ? YouTubeAccountState.PrivateSaved : YouTubeAccountState.PrivateNothing;
        if (SignedIn)
            return YouTubeAccountState.SignedIn;
        return HasData ? YouTubeAccountState.LeftoverFiles : YouTubeAccountState.NotSignedIn;
    }

    /// <summary>The sign-in was made, changed or removed. Raised on the thread that did it.</summary>
    public event Action? Changed;

    /// <summary>The viewer signed out, or signed in and perhaps to another account: what the account showed goes from
    /// the screen. A sign-out raises it at once and does not wait for its runs and files first, as
    /// <see cref="Changed"/> does. Raised on the thread that did it.</summary>
    public event Action? Replaced;

    /// <summary>Drops the lists of the account that are saved on the disk. Called at a sign-out, and before another
    /// sign-in is there to be used, whether a YouTube window is open or not. It must not throw, and says whether they
    /// are gone.</summary>
    public Func<bool>? ForgetFeed { get; init; }

    /// <summary>The folder the lists are saved in. The name of their owner stays next to them, so that lists which come
    /// from another computer or a backup do not come without it. Null for the folder of the sign-in.</summary>
    public string? ListsFolder { get; init; }

    internal void ProfileRemoved() => Changed?.Invoke();

    private string FilePath => Path.Combine(_directory, FileName);

    private string ListsPath => Path.Combine(ListsFolder ?? _directory, ListsName);

    /// <summary>Holds one folder per sign-in window, each gone when its window is.</summary>
    public string ProfilesFolder => Path.Combine(_directory, "youtube-signin-profiles");

    public string CookieFolder => Path.Combine(_directory, "youtube-cookies");

    /// <summary>A live sign-in is saved and may be read: always false in a private session, which reads none.</summary>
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
            string? open = _attempt?.ProfileFolder; // in use by the sign-in window that is open, so nothing left
            try
            {
                return Path.Exists(FilePath) || Path.Exists(ListsPath) || Staged() is not { Length: 0 } || YouTubeCookieFile.AnyLeft(CookieFolder)
                    || (Directory.Exists(ProfilesFolder)
                        && Directory.EnumerateFileSystemEntries(ProfilesFolder).Any(entry => entry != open));
            }
            catch (Exception e) when (IsStorageFailure(e))
            {
                return true;
            }
        }
    }

    public YouTubeFeedAccess FeedAccess()
    {
        lock (_gate)
        {
            if (_isPrivate())
                return YouTubeFeedAccess.Private;
            if (!Owns())
                return _storageBroken ? YouTubeFeedAccess.StorageUnavailable : YouTubeFeedAccess.OtherPlayer;
            if (Load(out string? feeds) is not null)
                return feeds is not null ? YouTubeFeedAccess.Ready : YouTubeFeedAccess.SignedOut;
            return !_hidden && Path.Exists(FilePath) ? YouTubeFeedAccess.Expired : YouTubeFeedAccess.SignedOut;
        }
    }

    public YouTubeListsOwner ListsOwner()
    {
        lock (_gate)
        {
            if (!Owns() || _isPrivate())
                return YouTubeListsOwner.Unknown;
            Load(out string? feeds);
            try
            {
                if (feeds is null)
                    return Path.Exists(ListsPath) ? YouTubeListsOwner.Another : YouTubeListsOwner.Unknown;
                return File.Exists(ListsPath) && File.ReadAllText(ListsPath) == feeds
                    ? YouTubeListsOwner.Ours : YouTubeListsOwner.Another;
            }
            catch (Exception e) when (IsStorageFailure(e))
            {
                return YouTubeListsOwner.Another;
            }
        }
    }

    public void ListsSettled()
    {
        lock (_gate)
        {
            if (!Owns() || _isPrivate())
                return;
            Load(out string? feeds);
            try
            {
                if (feeds is null)
                    Delete(ListsPath);
                else
                    File.WriteAllText(ListsPath, feeds);
            }
            catch (Exception e) when (IsStorageFailure(e))
            {
                Delete(ListsPath); // then they are read once more
            }
        }
    }

    public YouTubeSignInRun? Begin() => Begin(feed: false);

    public YouTubeSignInRun? BeginFeed() => Begin(feed: true);

    private YouTubeSignInRun? Begin(bool feed)
    {
        lock (_gate)
        {
            if (!Owns() || _isPrivate() || Load(out string? feeds, out string? channel) is not { } cookies
                || (feed && feeds is null))
                return null;
            long version = _version;
            var active = new ActiveRun(cookies);
            _runs.Add(active);
            return new YouTubeSignInRun(
                cookies, active.Stop.Token,
                allowed: () =>
                {
                    lock (_gate)
                        return version == _version && !active.Withdrawn && !_isPrivate();
                },
                rotated: changed => Rotated(active, version, changed),
                ended: () =>
                {
                    lock (_gate)
                        _runs.Remove(active);
                    active.Ended.TrySetResult();
                },
                channel: feed ? channel : null,
                learned: feed ? found => Learned(active, version, found) : null);
        }
    }

    // Under the lock. A private session, and a sign-out that is under way, read nothing.
    private IReadOnlyList<YouTubeCookie>? Load() => Load(out _, out _);

    private IReadOnlyList<YouTubeCookie>? Load(out string? feeds) => Load(out feeds, out _);

    /// <param name="feeds">The name of the sign-in, also of an expired one, when it may read the subscriptions.</param>
    /// <param name="channel">What <see cref="Learned"/> kept.</param>
    private IReadOnlyList<YouTubeCookie>? Load(out string? feeds, out string? channel)
    {
        (feeds, channel) = (null, null);
        if (_hidden || _isPrivate())
            return null;
        byte[]? plain = null;
        try
        {
            var file = new FileInfo(FilePath);
            if (!file.Exists || file.LinkTarget is not null || file.Length > MaxBytes)
                return null;
            plain = _protector.Unprotect(ReadFile());
            string text = Encoding.UTF8.GetString(plain);
            string[] lines = text.Split('\n');
            string? Note(string name) =>
                lines.FirstOrDefault(line => line.StartsWith(name, StringComparison.Ordinal))?[name.Length..];
            (feeds, channel) = (Note(ForFeeds), Note(OfChannel));
            var cookies = YouTubeCookies.ParseNetscape(text).Where(YouTubeCookies.IsAccountCookie).ToList();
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
            if (!Owns() || _isPrivate())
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
        // Before the sign-in is there: a window that opens in between must not find the lists of the one before.
        if (IsLive(attempt))
            ForgetFeed?.Invoke();
        ActiveRun[] runs;
        lock (_gate)
        {
            // The sign-in window says what the sign-in is used for, the subscriptions among it.
            if (!ReferenceEquals(_attempt, attempt) || _isPrivate() || !Store(cookies, feeds: Guid.NewGuid().ToString("N")))
                return false;
            _hidden = false; // a sign-out that is still under way finds a newer sign-in and leaves it alone
            _attempt = null;
            _committed = ++_version; // another sign-in: what earlier runs bring back is not for it
            runs = Withdraw();
        }
        Stop(runs);
        Replaced?.Invoke();
        Changed?.Invoke();
        return true;
    }

    /// <summary>Keep the cookies of a sign-in just made, as an attempt of its own.</summary>
    public bool Save(IReadOnlyList<YouTubeCookie> cookies) => BeginSignIn()?.Save(cookies) ?? false;

    private bool Store(IReadOnlyList<YouTubeCookie> cookies, string? feeds, string? channel = null)
    {
        var account = cookies.Where(YouTubeCookies.IsAccountCookie).ToList();
        if (!YouTubeCookies.HasSignIn(account, _now()))
            return false;
        byte[]? plain = null;
        string staged = $"{FilePath}.{Guid.NewGuid():N}.tmp";
        bool done = false;
        try
        {
            plain = Encoding.UTF8.GetBytes(YouTubeCookies.NetscapeText(account)
                + (feeds is null ? "" : ForFeeds + feeds + "\n") + (channel is null ? "" : OfChannel + channel + "\n"));
            Directory.CreateDirectory(_directory);
            byte[] kept = _protector.Protect(plain); // never the clear text
            if (kept.Length > MaxBytes)
                return false; // Load would refuse it, and the sign-in there is would be lost
            if (_isPrivate())
                return false; // the session became private meanwhile
            File.WriteAllBytes(staged, kept);
            return done = Replace(staged);
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            return false;
        }
        finally
        {
            if (!done)
                Discard(staged);
            if (plain is not null)
                CryptographicOperations.ZeroMemory(plain);
        }
    }

    /// <summary>A file was held when it was to be moved or removed. Waits before the next try.</summary>
    internal Action Held { get; init; } = () => Thread.Sleep(30);

    // A virus scanner may hold the file that was written a moment ago.
    internal bool Discard(string staged)
    {
        for (int attempt = 0; ; attempt++)
        {
            if (Delete(staged))
                return true;
            if (attempt >= ViewerFile.Retries)
                return false; // the next start removes it
            Held();
        }
    }

    // The same, for the file that is replaced. The session may become private while this waits.
    /// <returns>False in a private session, which leaves the file as it is.</returns>
    private bool Replace(string staged)
    {
        for (int attempt = 0; ; attempt++)
        {
            if (_isPrivate())
                return false;
            try
            {
                File.Move(staged, FilePath, overwrite: true);
                return true;
            }
            catch (Exception e) when (attempt < ViewerFile.Retries && (e is IOException or UnauthorizedAccessException))
            {
                Held();
            }
        }
    }

    private void Rotated(ActiveRun run, long version, IReadOnlyList<YouTubeCookie> changed)
    {
        if (changed.Count == 0)
            return;
        lock (_gate)
        {
            // Only from a run that still has the sign-in, only for the sign-in it was handed, and never in a
            // private session. A run that a private session stopped stays stopped when that session ends.
            if (run.Withdrawn || version != _version || _isPrivate())
                return;
            if (Load(out string? feeds, out string? channel) is { } saved
                && Store(YouTubeCookies.Merge(saved, changed, run.Known), feeds, channel))
                run.Known = YouTubeCookies.Merge(run.Known, changed, run.Known);
        }
    }

    // As for rotated cookies: only for the sign-in the run was handed.
    private void Learned(ActiveRun run, long version, string channel)
    {
        if (channel.Length is 0 or > MaxChannel || channel.Any(char.IsControl))
            return;
        lock (_gate)
        {
            if (run.Withdrawn || version != _version || _isPrivate())
                return;
            if (Load(out string? feeds) is { } saved && feeds is not null)
                Store(saved, feeds, channel);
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
    /// <param name="endTools">Ends the programs of those runs from this thread. The runs do that too, each when it gets a
    /// thread, which may be too late.</param>
    public bool Shutdown(TimeSpan? wait = null, Action? endTools = null)
    {
        ActiveRun[] runs;
        lock (_gate)
        {
            // A player without the sign-in has no runs with it, and the cookies files there are another player's.
            // Closing does not take the sign-in either.
            if (_owner is null)
                return true;
            _attempt = null;
            runs = Withdraw();
        }
        Task stopping = Stop(runs);
        if (runs.Length > 0)
            endTools?.Invoke();
        bool inTime = Wait(stopping, wait ?? TimeSpan.FromSeconds(5));
        return YouTubeCookieFile.RemoveLeftovers(CookieFolder, TimeSpan.Zero) && inTime;
    }

    /// <summary>Remove the sign-in. Under the first lock it is withdrawn from everything that holds it and the
    /// saved cookies are deleted, so that nothing can take the old sign-in while the rest goes on. Then the yt-dlp
    /// runs with it are stopped and waited for, and the cookies files of lookups and the profiles of sign-in
    /// windows go. The profiles are deleted outside the lock, because their browser may hold them for seconds, and
    /// only those that were there at the start: a sign-in window opened meanwhile keeps its own, and a sign-in it
    /// saves meanwhile stays.</summary>
    /// <returns>What is off the disk. Calling again tries again.</returns>
    public YouTubeSignOutResult SignOut(TimeSpan? wait = null)
    {
        if (!Available)
            return new YouTubeSignOutResult(false, false, false, false); // the other player's to remove
        ActiveRun[] runs;
        string[]? profiles;
        bool account;
        long mine;
        lock (_gate)
        {
            mine = ++_version; // from here on no run may use or bring back the sign-in
            _attempt = null;
            runs = Withdraw();
            // Listed in the same breath: a sign-in window opened from now on is not this sign-out's to clear.
            profiles = ListProfiles();
            account = Delete(FilePath) && !Path.Exists(FilePath);
            _hidden = !account; // still on disk: until this sign-out ends, nobody is handed it
        }
        Task stopping = Stop(runs);
        Replaced?.Invoke(); // the lists go from the screen now, not when the rest is done
        bool any = Path.Exists(ListsPath); // no list was read with the sign-in otherwise
        bool lists = (ForgetFeed?.Invoke() ?? true) || !any;
        if (lists)
        {
            // While it is there, something is left to remove. A window that has just heard of this deletes it too, and
            // Windows refuses the second of two at once.
            lock (_gate)
                lists = Delete(ListsPath);
        }
        bool ended = Wait(stopping, wait ?? RunsEndWithin);
        bool files;
        lock (_gate)
        {
            if (_version == mine)
            {
                // Nobody signed in meanwhile, so what is there is still what this sign-out removes.
                if (!account)
                    account = Delete(FilePath) && !Path.Exists(FilePath);
                _hidden = false; // gone, or it could not be deleted and the viewer is told they are still signed in
            }
            else
            {
                // Either the viewer signed in again meanwhile, and the file there is that sign-in, which replaced
                // the old one; or a second sign-out overtook this one, and then only the disk can say.
                account = _committed > mine || !Path.Exists(FilePath);
            }
            // What a save left half-done holds an earlier sign-in, encrypted. None is under way under this lock.
            bool staged = RemoveStaged();
            if (_runs.Any(run => !run.Withdrawn))
            {
                // A run of a sign-in made meanwhile is looking up a video: its cookies file is not this sign-out's
                // to clear. The runs it stopped remove their own, so it is enough that they have ended.
                files = ended && staged;
            }
            else
            {
                // A run that has not ended can still write its cookies file again.
                files = ended && staged && YouTubeCookieFile.RemoveLeftovers(CookieFolder, TimeSpan.Zero)
                    && !YouTubeCookieFile.AnyLeft(CookieFolder);
            }
        }
        bool profilesGone = profiles is not null && RemoveProfiles(profiles);
        Changed?.Invoke();
        return new YouTubeSignOutResult(account, files, profilesGone, lists);
    }

    /// <returns>Null when the folder cannot be read: then nothing is deleted, and something may be left.</returns>
    private string[]? ListProfiles()
    {
        try
        {
            return Directory.Exists(ProfilesFolder) ? Directory.GetFileSystemEntries(ProfilesFolder) : [];
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            return null;
        }
    }

    /// <summary>Delete these profiles and nothing else, then their folder if it is empty.</summary>
    private bool RemoveProfiles(string[] profiles)
    {
        bool gone = true;
        foreach (string profile in profiles)
            gone &= RemoveProfile(profile, attempts: 40);
        RemoveProfilesFolder();
        return gone;
    }

    private static bool RemoveProfile(string profile, int attempts) =>
        File.Exists(profile) ? Delete(profile) : RemoveFolder(profile, attempts);

    /// <summary>One try at each.</summary>
    /// <returns>Those that are still there.</returns>
    private static string[] Remove(string[] profiles) =>
        profiles.Where(profile => !RemoveProfile(profile, attempts: 1)).ToArray();

    private void RemoveProfilesFolder()
    {
        lock (_gate)
        {
            if (_attempt is not null)
                return; // a sign-in window is about to make its profile there, or has
            try
            {
                if (Directory.Exists(ProfilesFolder))
                    Directory.Delete(ProfilesFolder); // only when nothing is in it
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException) { /* a profile is there */ }
        }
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
