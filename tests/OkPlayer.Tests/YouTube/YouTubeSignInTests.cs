using OkPlayer.App.Services;
using System.ComponentModel;
using System.Security.Cryptography;
using System.Text;
using OkPlayer.Core;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.YouTube;

internal static class SignInSamples
{
    public const long Now = 1_800_000_000;
    public const long Later = Now + 3600;

    public static YouTubeCookie Cookie(
        string name, string? value = null, string domain = ".youtube.com", bool secure = true, bool httpOnly = false,
        long? expires = Later, string path = "/")
        => new(name, value ?? name + "-secret", domain, path, secure, httpOnly, expires);

    /// <summary>What the window's store holds after a sign-in, with a cookie of another site among it.</summary>
    public static IReadOnlyList<YouTubeCookie> SignedIn() =>
    [
        Cookie("SAPISID"), Cookie("LOGIN_INFO", httpOnly: true), Cookie("SID", domain: ".google.com"),
        Cookie("tracker", domain: ".example.com"),
    ];

    public static string NewFolder() => Directory.CreateTempSubdirectory("okp-youtube-signin-").FullName;
}

public class YouTubeCookiesTests
{
    [Theory]
    [InlineData(".youtube.com", true)]
    [InlineData("www.YouTube.com.", true)]
    [InlineData("accounts.google.com", true)]
    [InlineData("notyoutube.com", false)]
    [InlineData("youtube.com.example.org", false)]
    [InlineData("googleusercontent.com", false)]
    public void Only_youtube_and_google_cookies_belong_to_the_sign_in(string domain, bool expected)
        => Assert.Equal(expected, YouTubeCookies.IsAccountDomain(domain));

    [Fact]
    public void A_sign_in_is_a_live_secure_marker_cookie_of_youtube()
    {
        static bool Has(params YouTubeCookie[] cookies) => YouTubeCookies.HasSignIn(cookies, SignInSamples.Now);

        Assert.True(Has(SignInSamples.Cookie("SAPISID")));
        Assert.True(Has(SignInSamples.Cookie("LOGIN_INFO", expires: null))); // a session cookie
        Assert.True(Has(SignInSamples.Cookie("__Secure-3PAPISID")));
        Assert.False(Has(SignInSamples.Cookie("CONSENT"), SignInSamples.Cookie("PREF")));
        Assert.False(Has(SignInSamples.Cookie("SAPISID", expires: SignInSamples.Now)));
        Assert.False(Has(SignInSamples.Cookie("SAPISID", secure: false)));
        Assert.False(Has(SignInSamples.Cookie("SAPISID", value: "")));
        Assert.False(Has(SignInSamples.Cookie("SAPISID", domain: ".google.com")));
        Assert.False(Has(SignInSamples.Cookie("SAPISID", domain: ".youtube.com.example.org")));
    }

    [Fact]
    public void The_cookies_file_holds_the_account_cookies_only_and_reads_back()
    {
        string text = YouTubeCookies.NetscapeText(
        [
            .. SignInSamples.SignedIn(),
            SignInSamples.Cookie("broken", value: "a\tb"), SignInSamples.Cookie("host", domain: "www.youtube.com", expires: null),
        ]);

        Assert.StartsWith("# Netscape HTTP Cookie File\n", text);
        Assert.Contains(".youtube.com\tTRUE\t/\tTRUE\t" + SignInSamples.Later + "\tSAPISID\tSAPISID-secret\n", text);
        Assert.Contains("#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t" + SignInSamples.Later + "\tLOGIN_INFO\tLOGIN_INFO-secret\n", text);
        Assert.Contains("www.youtube.com\tFALSE\t/\tTRUE\t0\thost\thost-secret\n", text);
        Assert.DoesNotContain("example.com", text);
        Assert.DoesNotContain("broken", text);

        IReadOnlyList<YouTubeCookie> back = YouTubeCookies.ParseNetscape(text);
        Assert.Equal(["SAPISID", "LOGIN_INFO", "SID", "host"], back.Select(c => c.Name));
        Assert.True(back[1].HttpOnly);
        Assert.Null(back[3].Expires);
        Assert.Equal(SignInSamples.Cookie("SAPISID"), back[0]);
    }

    [Fact]
    public void Only_changed_and_new_account_cookies_count_as_rotated()
    {
        IReadOnlyList<YouTubeCookie> before = [SignInSamples.Cookie("SAPISID"), SignInSamples.Cookie("SIDCC", "old")];
        IReadOnlyList<YouTubeCookie> after =
        [
            SignInSamples.Cookie("SAPISID"), SignInSamples.Cookie("SIDCC", "new"), SignInSamples.Cookie("VISITOR"),
            SignInSamples.Cookie("other", domain: ".example.com"),
        ];

        IReadOnlyList<YouTubeCookie> rotated = YouTubeCookies.Rotated(before, after);

        Assert.Equal(["SIDCC", "VISITOR"], rotated.Select(c => c.Name));
        IReadOnlyList<YouTubeCookie> merged = YouTubeCookies.Merge(before, rotated, before);
        Assert.Equal(["SAPISID", "SIDCC", "VISITOR"], merged.Select(c => c.Name));
        Assert.Equal("new", merged[1].Value);
    }

    [Fact]
    public void A_cookie_never_prints_its_value()
    {
        YouTubeCookie cookie = SignInSamples.Cookie("SAPISID");
        Assert.DoesNotContain("SAPISID-secret", cookie.ToString());
        Assert.DoesNotContain("SAPISID-secret", $"{cookie}");
        Assert.Contains("SAPISID", cookie.ToString());
    }

    [Theory]
    // canSignIn, private, ownTool, used
    [InlineData(false, false, true, false, YouTubeSignInOffer.Unavailable)]
    [InlineData(true, true, true, false, YouTubeSignInOffer.PrivateSession)]
    [InlineData(true, true, true, true, YouTubeSignInOffer.PrivateSession)]
    [InlineData(true, false, true, true, YouTubeSignInOffer.AlreadySignedIn)]
    [InlineData(true, false, false, false, YouTubeSignInOffer.Unavailable)]
    [InlineData(true, false, true, false, YouTubeSignInOffer.Offered)]
    public void The_offer_follows_the_rule_of_the_shared_core(
        bool canSignIn, bool isPrivate, bool ownTool, bool used, YouTubeSignInOffer expected)
        => Assert.Equal(expected, YouTubeCookies.Offer(canSignIn, isPrivate, ownTool, used));
}

public class YouTubeCookieFileTests
{
    [Fact]
    public void The_file_is_private_to_the_user_and_gone_when_disposed()
    {
        string folder = Path.Combine(SignInSamples.NewFolder(), "cookies");
        string path;
        using (YouTubeCookieFile file = YouTubeCookieFile.Write(folder, SignInSamples.SignedIn()))
        {
            path = file.Path;
            Assert.Equal(folder, Path.GetDirectoryName(path));
            Assert.Contains("SAPISID-secret", File.ReadAllText(path));
            Assert.DoesNotContain("example.com", File.ReadAllText(path));
            if (!OperatingSystem.IsWindows())
            {
                Assert.Equal(UnixFileMode.UserRead | UnixFileMode.UserWrite, File.GetUnixFileMode(path));
                Assert.Equal(
                    UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute, File.GetUnixFileMode(folder));
            }
            Assert.Equal(["SAPISID", "LOGIN_INFO", "SID"], file.ReadBack().Select(c => c.Name));
        }
        Assert.False(File.Exists(path));
        Assert.Empty(Directory.GetFiles(folder));
    }

    [Fact]
    public void What_a_crashed_player_left_is_removed_and_a_run_in_progress_is_not()
    {
        string folder = SignInSamples.NewFolder();
        string old = Path.Combine(folder, YouTubeCookieFile.Prefix + "old.txt");
        string running = Path.Combine(folder, YouTubeCookieFile.Prefix + "running.txt");
        string foreign = Path.Combine(folder, "notes.txt");
        foreach (string path in new[] { old, running, foreign })
            File.WriteAllText(path, "x");
        File.SetLastWriteTimeUtc(old, DateTime.UtcNow - YouTubeCookieFile.AbandonedAfter - TimeSpan.FromMinutes(1));

        using (YouTubeCookieFile.Write(folder, SignInSamples.SignedIn()))
        {
            Assert.False(File.Exists(old));
            Assert.True(File.Exists(running));
        }
        YouTubeCookieFile.RemoveLeftovers(folder, TimeSpan.Zero);

        Assert.False(File.Exists(running));
        Assert.True(File.Exists(foreign)); // never a file this class did not name
    }

    [Fact]
    public void A_file_that_cannot_be_made_says_nothing_of_the_cookies()
    {
        string blocked = Path.Combine(SignInSamples.NewFolder(), "file");
        File.WriteAllText(blocked, "not a folder");

        var error = Assert.Throws<IOException>(() => YouTubeCookieFile.Write(blocked, SignInSamples.SignedIn()));

        Assert.DoesNotContain("secret", error.ToString());
        Assert.DoesNotContain(blocked, error.ToString());
        Assert.Null(error.InnerException);
    }
}

public class YouTubeAccountTests
{
    /// <summary>Turns every byte around, and like DPAPI refuses what it did not make.</summary>
    private sealed class Flip : IDataProtector
    {
        public int Unprotected;

        public byte[] Protect(byte[] data) => [0xF1, .. data.Select(b => (byte)~b)];

        public byte[] Unprotect(byte[] data)
        {
            Unprotected++;
            return data is [0xF1, .. var rest] ? [.. rest.Select(b => (byte)~b)] : throw new CryptographicException();
        }
    }

    private readonly Flip _flip = new();
    private YouTubeAccount? _opened;

    private readonly string _folder = SignInSamples.NewFolder();
    private long _now = SignInSamples.Now;

    private bool _private;

    // As a player that starts again: the one before it has ended and let go of the sign-in.
    private YouTubeAccount Open()
    {
        _opened?.Dispose();
        return _opened = new YouTubeAccount(_folder, _flip, () => _now, () => _private);
    }

    /// <summary>What a run would be handed now.</summary>
    private static IReadOnlyList<YouTubeCookie>? Held(YouTubeAccount account)
    {
        using YouTubeSignInRun? run = account.Begin();
        return run?.Cookies;
    }

    private static readonly TimeSpan Briefly = TimeSpan.FromMilliseconds(200);

    private static IReadOnlyList<YouTubeCookie> Other() =>
        [SignInSamples.Cookie("SAPISID", "other-account"), SignInSamples.Cookie("LOGIN_INFO", "other-login")];

    private string Saved => Path.Combine(_folder, YouTubeAccount.FileName);

    [Fact]
    public void A_sign_in_is_kept_encrypted_and_only_its_account_cookies()
    {
        YouTubeAccount account = Open();
        int changed = 0;
        account.Changed += () => changed++;
        Assert.False(account.SignedIn);

        Assert.True(account.Save(SignInSamples.SignedIn()));

        Assert.Equal(1, changed);
        string onDisk = Encoding.Latin1.GetString(File.ReadAllBytes(Saved));
        Assert.DoesNotContain("SAPISID", onDisk);
        Assert.DoesNotContain("secret", onDisk);
        Assert.Equal([Saved], Directory.GetFiles(_folder).Where(file => !file.EndsWith(".lock"))); // no staging file stays
        Assert.Equal(["SAPISID", "LOGIN_INFO", "SID"], Held(Open())!.Select(c => c.Name));
        Assert.True(Open().SignedIn);
    }

    [Fact]
    public void Cookies_without_a_sign_in_are_not_kept()
    {
        YouTubeAccount account = Open();
        Assert.False(account.Save([SignInSamples.Cookie("CONSENT"), SignInSamples.Cookie("SID", domain: ".google.com")]));
        Assert.False(File.Exists(Saved));
    }

    [Fact]
    public void An_expired_or_unreadable_sign_in_counts_as_none()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));

        _now = SignInSamples.Later + 1;
        Assert.Null(Held(account));
        _now = SignInSamples.Now;
        Assert.NotNull(Held(account));

        File.WriteAllBytes(Saved, [1, 2, 3]); // not made by this user's protector
        Assert.Null(Held(account));
        Assert.False(account.SignedIn);
    }

    [Fact]
    public void Rotated_cookies_replace_the_saved_ones()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));

        using (YouTubeSignInRun run = account.Begin()!)
            run.Rotated([SignInSamples.Cookie("SAPISID", "rotated"), SignInSamples.Cookie("NEW")]);

        IReadOnlyList<YouTubeCookie> cookies = Held(Open())!;
        Assert.Equal(["SAPISID", "LOGIN_INFO", "SID", "NEW"], cookies.Select(c => c.Name));
        Assert.Equal("rotated", cookies[0].Value);
    }

    [Fact]
    public void Signing_out_removes_the_cookies_the_profiles_and_what_a_lookup_left()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        string profile = account.BeginSignIn()!.ProfileFolder;
        Directory.CreateDirectory(Path.Combine(profile, "EBWebView", "Default"));
        File.WriteAllText(Path.Combine(profile, "EBWebView", "Default", "Cookies"), "profile");
        Directory.CreateDirectory(account.CookieFolder);
        string left = Path.Combine(account.CookieFolder, YouTubeCookieFile.Prefix + "left.txt");
        File.WriteAllText(left, "left");
        int changed = 0;
        account.Changed += () => changed++;
        Assert.True(account.HasData);

        YouTubeSignOutResult result = account.SignOut();

        Assert.Equal(new YouTubeSignOutResult(AccountGone: true, FilesGone: true, ProfilesGone: true), result);
        Assert.True(result.Complete);
        Assert.Equal(1, changed);
        Assert.False(File.Exists(Saved));
        Assert.False(Directory.Exists(account.ProfilesFolder));
        Assert.False(File.Exists(left));
        Assert.False(account.SignedIn);
        Assert.False(account.HasData);
        Assert.True(account.SignOut().Complete); // nothing left is fine
    }

    [Fact]
    public void A_sign_out_that_leaves_something_says_what_and_stays_possible()
    {
        YouTubeAccount account = Open();
        Assert.False(account.HasData);
        // A profile that a sign-in window left: there is no live sign-in, and still something to remove.
        Directory.CreateDirectory(Path.Combine(account.ProfilesFolder, "left"));
        Assert.False(account.SignedIn);
        Assert.True(account.HasData);
        Assert.True(account.SignOut().Complete);
        Assert.False(account.HasData);

        // The saved sign-in cannot be deleted: the viewer is not told that they are signed out.
        Directory.CreateDirectory(Path.Combine(Saved, "held"));
        YouTubeSignOutResult result = account.SignOut();
        Assert.False(result.AccountGone);
        Assert.False(result.Complete);
        Assert.True(account.HasData);
    }

    [Fact]
    public void Leftover_cookies_files_that_cannot_be_removed_are_reported()
    {
        if (OperatingSystem.IsWindows() || Environment.UserName == "root")
            return; // the stand-in for a file in use is a folder that may not be written
        YouTubeAccount account = Open();
        Directory.CreateDirectory(account.CookieFolder);
        File.WriteAllText(Path.Combine(account.CookieFolder, YouTubeCookieFile.Prefix + "held.txt"), "held");
        File.SetUnixFileMode(account.CookieFolder, UnixFileMode.UserRead | UnixFileMode.UserExecute);
        try
        {
            Assert.False(YouTubeCookieFile.RemoveLeftovers(account.CookieFolder, TimeSpan.Zero));
            YouTubeSignOutResult result = account.SignOut();
            Assert.False(result.FilesGone);
            Assert.False(result.Complete);
            Assert.True(account.HasData);
        }
        finally
        {
            File.SetUnixFileMode(
                account.CookieFolder, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
        }
        Assert.True(account.SignOut().Complete);
    }

    [Fact]
    public async Task Signing_out_withdraws_the_sign_in_stops_the_run_and_waits_for_it_before_deleting()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        YouTubeSignInRun run = account.Begin()!;
        Assert.True(run.Allowed);
        using CancellationTokenRegistration stopped = run.Stopped.Register(() => { });

        Task<YouTubeSignOutResult> signOut = Task.Run(() => account.SignOut());
        for (int waited = 0; !run.Stopped.IsCancellationRequested && waited < 200; waited++)
            await Task.Delay(25);

        Assert.True(run.Stopped.IsCancellationRequested); // the run is told to stop
        Assert.False(run.Allowed);                        // and may not use the sign-in any more
        await Task.Delay(150);
        Assert.False(signOut.IsCompleted);                // it is not over while that run still goes
        run.Rotated([SignInSamples.Cookie("SAPISID", "rotated")]); // what it brings back is dropped
        run.Dispose();

        Assert.True((await signOut).Complete);
        Assert.False(File.Exists(Saved));
        Assert.Null(Held(account));
    }

    [Fact]
    public void What_a_run_brings_back_never_reaches_another_sign_in()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        using YouTubeSignInRun first = account.Begin()!;

        Assert.True(account.Save(Other())); // the viewer signs in again, perhaps to another account

        Assert.True(first.Stopped.IsCancellationRequested);
        Assert.False(first.Allowed);
        first.Rotated([SignInSamples.Cookie("SAPISID", "of-the-first"), SignInSamples.Cookie("SID", domain: ".google.com")]);
        IReadOnlyList<YouTubeCookie> held = Held(account)!;
        Assert.Equal(["SAPISID", "LOGIN_INFO"], held.Select(c => c.Name));
        Assert.Equal("other-account", held[0].Value);

        // The same after a sign-out and a new sign-in.
        using YouTubeSignInRun second = account.Begin()!;
        Assert.True(account.SignOut(Briefly).AccountGone);
        Assert.True(account.Save(SignInSamples.SignedIn()));
        second.Rotated([SignInSamples.Cookie("SAPISID", "of-the-second")]);
        Assert.Equal("SAPISID-secret", Held(account)![0].Value);

        // A run of the sign-in that is saved now does bring its cookies back.
        using (YouTubeSignInRun current = account.Begin()!)
            current.Rotated([SignInSamples.Cookie("SAPISID", "rotated")]);
        Assert.Equal("rotated", Held(account)![0].Value);
    }

    [Fact]
    public void A_private_session_gets_no_sign_in_and_stops_the_runs_that_hold_one()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        using YouTubeSignInRun run = account.Begin()!;

        _private = true;
        account.PrivateBegan();

        Assert.True(run.Stopped.IsCancellationRequested);
        Assert.False(run.Allowed);
        run.Rotated([SignInSamples.Cookie("SAPISID", "rotated")]);
        Assert.Null(account.Begin());
        Assert.Null(account.BeginSignIn());
        Assert.False(account.Save(Other()));
        Assert.Equal(YouTubeAccountState.PrivateSaved, account.State()); // it is kept for later, only not used

        _private = false;
        Assert.Equal("SAPISID-secret", Held(account)![0].Value); // nothing was written meanwhile
    }

    [Fact]
    public void A_sign_in_attempt_that_was_cancelled_saves_nothing()
    {
        YouTubeAccount account = Open();

        YouTubeSignInAttempt closed = account.BeginSignIn()!;
        Assert.True(closed.Live);
        closed.Cancel(); // the window closed while the save was on its way
        Assert.False(closed.Live);
        Assert.False(closed.Save(SignInSamples.SignedIn()));

        YouTubeSignInAttempt overtaken = account.BeginSignIn()!;
        YouTubeSignInAttempt newer = account.BeginSignIn()!;
        Assert.False(overtaken.Save(SignInSamples.SignedIn()));

        YouTubeSignInAttempt signedOut = newer;
        account.SignOut(Briefly);
        Assert.False(signedOut.Save(SignInSamples.SignedIn()));

        YouTubeSignInAttempt inPrivate = account.BeginSignIn()!;
        _private = true; // without anyone telling the account
        Assert.False(inPrivate.Live);
        Assert.False(inPrivate.Save(SignInSamples.SignedIn()));
        _private = false;
        YouTubeSignInAttempt afterPrivate = account.BeginSignIn()!;
        account.PrivateBegan();
        Assert.False(afterPrivate.Save(SignInSamples.SignedIn()));

        Assert.False(File.Exists(Saved));
        YouTubeSignInAttempt kept = account.BeginSignIn()!;
        Assert.True(kept.Save(SignInSamples.SignedIn()));
        Assert.False(kept.Save(Other())); // one attempt, one sign-in
        Assert.Equal("SAPISID-secret", Held(account)![0].Value);
    }

    [Fact]
    public void Every_sign_in_window_has_a_profile_folder_of_its_own()
    {
        YouTubeAccount account = Open();
        YouTubeSignInAttempt first = account.BeginSignIn()!, second = account.BeginSignIn()!;

        Assert.NotEqual(first.ProfileFolder, second.ProfileFolder);
        Assert.Equal(account.ProfilesFolder, Path.GetDirectoryName(first.ProfileFolder));
        Assert.True(first.Owns(first.ProfileFolder));
        Assert.True(first.Owns(Path.Combine(first.ProfileFolder, "EBWebView")));
        Assert.True(first.Owns(first.ProfileFolder + Path.DirectorySeparatorChar));
        Assert.False(first.Owns(second.ProfileFolder));
        Assert.False(first.Owns(first.ProfileFolder + "0")); // a folder that only begins alike
        Assert.False(first.Owns(account.ProfilesFolder));
        Assert.False(first.Owns(Path.Combine(Path.GetTempPath(), "elsewhere")));
        Assert.False(first.Owns("EBWebView"));
        Assert.False(first.Owns(null));

        Directory.CreateDirectory(Path.Combine(first.ProfileFolder, "EBWebView"));
        Directory.CreateDirectory(second.ProfileFolder);
        Assert.True(first.RemoveProfile(attempts: 1));
        Assert.False(Directory.Exists(first.ProfileFolder));
        Assert.True(Directory.Exists(second.ProfileFolder));
    }

    [Fact]
    public void A_sign_in_window_that_closed_leaves_nothing_to_remove_once_its_profile_is_gone()
    {
        YouTubeAccount account = Open();
        YouTubeSignInAttempt attempt = account.BeginSignIn()!;
        Directory.CreateDirectory(Path.Combine(attempt.ProfileFolder, "EBWebView"));
        var seen = new List<YouTubeAccountState>();
        account.Changed += () => seen.Add(account.State());

        // The window is open: its profile is in use, not left from an earlier sign-in.
        Assert.False(account.HasData);
        Assert.Equal(YouTubeAccountState.NotSignedIn, account.State());

        attempt.Cancel(); // it closes, and its browser still has the profile
        Assert.Equal(YouTubeAccountState.LeftoverFiles, account.State());
        Assert.Empty(seen);

        Assert.True(attempt.RemoveProfile(attempts: 1));
        Assert.Equal([YouTubeAccountState.NotSignedIn], seen); // whoever shows the state is told
    }

    /// <summary>Keeps a folder from being deleted, as the browser of a sign-in window does for a moment after it
    /// closes: on Windows with a file held open, elsewhere with a folder that may not be written.</summary>
    private sealed class HeldProfile : IDisposable
    {
        private readonly FileStream? _open;
        private readonly string? _locked;

        public HeldProfile(string profile)
        {
            string inside = Path.Combine(profile, "EBWebView");
            Directory.CreateDirectory(inside);
            string file = Path.Combine(inside, "Cookies");
            File.WriteAllText(file, "profile");
            if (OperatingSystem.IsWindows())
                _open = new FileStream(file, FileMode.Open, FileAccess.ReadWrite, FileShare.None);
            else
                File.SetUnixFileMode(_locked = inside, UnixFileMode.UserRead | UnixFileMode.UserExecute);
        }

        public void Dispose()
        {
            _open?.Dispose();
            if (_locked is not null && !OperatingSystem.IsWindows())
                File.SetUnixFileMode(_locked, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
        }
    }

    [Fact]
    public async Task A_profile_that_its_browser_still_holds_does_not_hold_up_the_player_or_a_new_sign_in()
    {
        if (!OperatingSystem.IsWindows() && Environment.UserName == "root")
            return; // root may write where nobody may
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        string held = account.BeginSignIn()!.ProfileFolder;
        YouTubeSignInRun run = account.Begin()!; // a yt-dlp that still runs with the sign-in
        Task<YouTubeSignOutResult> signOut;
        string early, later;
        using (new HeldProfile(held))
        {
            signOut = Task.Run(() => account.SignOut());
            for (int waited = 0; !run.Stopped.IsCancellationRequested && waited < 200; waited++)
                await Task.Delay(25);
            Assert.True(run.Stopped.IsCancellationRequested);

            // A sign-in window opened while the sign-out still waits for that run has a profile of its own.
            early = account.BeginSignIn()!.ProfileFolder;
            Directory.CreateDirectory(Path.Combine(early, "EBWebView"));
            run.Dispose();
            for (int waited = 0; File.Exists(Saved) && waited < 200; waited++)
                await Task.Delay(25);
            Assert.False(File.Exists(Saved)); // the sign-in itself is gone at once
            await Task.Delay(300);            // by now the sign-out is busy with the held profile

            // What the window of the player needs meanwhile answers at once.
            var clock = System.Diagnostics.Stopwatch.StartNew();
            account.PrivateBegan();
            YouTubeSignInAttempt next = account.BeginSignIn()!;
            Assert.True(next.Live);
            Assert.False(account.SignedIn);
            Assert.True(clock.Elapsed < TimeSpan.FromSeconds(2), "the lock was held while the profile was deleted");
            Assert.False(signOut.IsCompleted);

            // So has one opened while the held profile is being deleted.
            later = next.ProfileFolder;
            Directory.CreateDirectory(Path.Combine(later, "EBWebView"));
        }

        YouTubeSignOutResult result = await signOut.WaitAsync(TimeSpan.FromSeconds(30));

        Assert.True(result.Complete);
        Assert.False(Directory.Exists(held));
        Assert.True(Directory.Exists(Path.Combine(early, "EBWebView"))); // not the sign-out's to remove
        Assert.True(Directory.Exists(Path.Combine(later, "EBWebView")));
    }

    // ---- the second review ----

    private async Task<Task<YouTubeSignOutResult>> SignOutThatWaitsFor(YouTubeAccount account, YouTubeSignInRun run)
    {
        Task<YouTubeSignOutResult> signOut = Task.Run(() => account.SignOut());
        for (int waited = 0; !run.Stopped.IsCancellationRequested && waited < 400; waited++)
            await Task.Delay(25);
        Assert.True(run.Stopped.IsCancellationRequested);
        Assert.False(signOut.IsCompleted);
        return signOut;
    }

    [Fact]
    public async Task While_a_sign_out_waits_for_a_run_nobody_is_handed_the_old_sign_in()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        YouTubeSignInRun run = account.Begin()!;

        Task<YouTubeSignOutResult> signOut = await SignOutThatWaitsFor(account, run);

        Assert.False(File.Exists(Saved)); // gone together with the withdrawal, not after the wait
        Assert.Null(account.Begin());     // another video opened meanwhile gets nothing
        Assert.False(account.SignedIn);
        run.Dispose();
        Assert.True((await signOut).Complete);
    }

    /// <summary>Keeps a file from being deleted, as a virus scan does for a moment: on Windows with the file held
    /// open, elsewhere with its folder closed to writing.</summary>
    private sealed class HeldFile : IDisposable
    {
        private readonly FileStream? _open;
        private readonly string? _folder;

        public HeldFile(string path)
        {
            if (OperatingSystem.IsWindows())
                _open = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read);
            else
                File.SetUnixFileMode(_folder = Path.GetDirectoryName(path)!, UnixFileMode.UserRead | UnixFileMode.UserExecute);
        }

        public void Dispose()
        {
            _open?.Dispose();
            if (_folder is not null && !OperatingSystem.IsWindows())
                File.SetUnixFileMode(_folder, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
        }
    }

    private static bool RootIgnoresFolderRights => !OperatingSystem.IsWindows() && Environment.UserName == "root";

    [Fact]
    public async Task A_sign_out_that_could_not_delete_at_first_leaves_a_sign_in_made_meanwhile()
    {
        if (RootIgnoresFolderRights)
            return;
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        YouTubeSignInRun run = account.Begin()!;
        Task<YouTubeSignOutResult> signOut;
        using (new HeldFile(Saved))
        {
            signOut = await SignOutThatWaitsFor(account, run);
            Assert.True(File.Exists(Saved)); // it could not be deleted yet
            Assert.Null(account.Begin());    // and still nobody is handed it
            Assert.False(account.SignedIn);
        }
        Assert.True(account.Save(Other())); // the file is free again, and the viewer signs in anew
        run.Dispose();

        YouTubeSignOutResult result = await signOut;

        Assert.True(result.AccountGone); // the old sign-in is: the new one replaced it
        Assert.Equal("other-account", Held(account)![0].Value);
    }

    [Fact]
    public async Task Of_two_sign_outs_the_first_does_not_take_the_second_for_a_new_sign_in()
    {
        if (RootIgnoresFolderRights)
            return;
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        YouTubeSignInRun run = account.Begin()!;
        YouTubeSignOutResult first, second;
        using (new HeldFile(Saved))
        {
            Task<YouTubeSignOutResult> waiting = await SignOutThatWaitsFor(account, run);
            second = account.SignOut(Briefly); // Settings was closed and opened, and Sign out chosen again
            run.Dispose();
            first = await waiting;
            Assert.True(File.Exists(Saved)); // nobody could delete it
        }

        Assert.False(second.AccountGone);
        Assert.False(first.AccountGone); // so neither says the viewer is signed out
        Assert.True(account.SignOut().Complete);
    }

    [Fact]
    public async Task A_sign_out_leaves_the_cookies_file_of_a_video_opened_with_a_new_sign_in()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        YouTubeSignInRun old = account.Begin()!;

        Task<YouTubeSignOutResult> signOut = await SignOutThatWaitsFor(account, old);
        Assert.True(account.Save(Other()));                       // the viewer signs in again
        using YouTubeSignInRun current = account.Begin()!;       // and a video is looked up with that sign-in
        using YouTubeCookieFile file = YouTubeCookieFile.Write(account.CookieFolder, current.Cookies);
        old.Dispose();
        YouTubeSignOutResult result = await signOut;

        Assert.True(File.Exists(file.Path)); // not the sign-out's to clear
        Assert.True(current.Allowed);
        Assert.True(result.FilesGone);       // what it stopped has ended and removed its own
        Assert.True(result.AccountGone);
    }

    [Fact]
    public void A_folder_that_cannot_be_listed_is_not_taken_for_an_empty_one()
    {
        if (OperatingSystem.IsWindows() || RootIgnoresFolderRights)
            return; // the stand-in for a failing disk is a folder that may not be read
        YouTubeAccount account = Open();
        Assert.False(account.HasData);
        File.SetUnixFileMode(_folder, UnixFileMode.UserWrite | UnixFileMode.UserExecute);
        try
        {
            Assert.True(account.HasData); // a half-done save may be there
            YouTubeSignOutResult result = account.SignOut();
            Assert.False(result.FilesGone);
            Assert.False(result.Complete);
        }
        finally
        {
            File.SetUnixFileMode(_folder, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
        }
        Assert.True(account.SignOut().Complete);
    }

    [Fact]
    public void A_folder_that_cannot_be_made_is_not_called_another_player()
    {
        string file = Path.Combine(_folder, "not-a-folder");
        File.WriteAllText(file, "x");

        using var account = new YouTubeAccount(Path.Combine(file, "OkPlayer"), _flip, () => _now, () => _private);

        Assert.False(account.Available);
        Assert.Equal(YouTubeAccountState.StorageUnavailable, account.State());
        Assert.Null(account.BeginSignIn());

        // A folder that another player holds is something else.
        YouTubeAccount first = Open();
        using var second = new YouTubeAccount(_folder, _flip, () => _now, () => _private);
        Assert.True(first.Available);
        Assert.Equal(YouTubeAccountState.OtherPlayer, second.State());
    }

    [Fact]
    public void A_half_done_save_that_cannot_be_removed_is_not_reported_as_removed()
    {
        if (RootIgnoresFolderRights)
            return;
        YouTubeAccount account = Open();
        string staged = Saved + ".0123456789abcdef.tmp";
        File.WriteAllText(staged, "an earlier sign-in, encrypted");
        YouTubeSignOutResult result;
        using (new HeldFile(staged))
            result = account.SignOut();

        Assert.False(result.FilesGone);
        Assert.False(result.Complete);
        Assert.True(account.HasData); // so the button to remove it stays
        Assert.True(account.SignOut().Complete);
        Assert.False(File.Exists(staged));
    }

    [Fact]
    public async Task A_sign_in_made_while_a_sign_out_waits_for_a_run_stays()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        YouTubeSignInRun run = account.Begin()!;

        Task<YouTubeSignOutResult> signOut = await SignOutThatWaitsFor(account, run);
        Assert.True(account.Save(Other())); // the viewer signs in again at once
        run.Dispose();
        YouTubeSignOutResult result = await signOut;

        Assert.True(result.AccountGone); // the old one is
        Assert.Equal("other-account", Held(account)![0].Value);
    }

    [Fact]
    public void A_run_that_has_not_ended_may_still_write_its_cookies_file()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        using YouTubeSignInRun run = account.Begin()!; // a yt-dlp that does not end in time

        YouTubeSignOutResult result = account.SignOut(Briefly);

        Assert.True(result.AccountGone);
        Assert.False(result.FilesGone);
        Assert.False(result.Complete);
    }

    [Fact]
    public void A_run_that_a_private_session_stopped_writes_nothing_back_after_that_session()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        using YouTubeSignInRun run = account.Begin()!;

        _private = true;
        account.PrivateBegan();
        _private = false; // switched off again before the stopped run comes back

        Assert.False(run.Allowed);
        run.Rotated([SignInSamples.Cookie("SAPISID", "late")]);
        Assert.Equal("SAPISID-secret", Held(account)![0].Value);
    }

    [Fact]
    public void A_private_session_does_not_read_the_saved_sign_in_even_for_settings()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        Assert.Equal(YouTubeAccountState.SignedIn, account.State());
        int before = _flip.Unprotected;
        Assert.True(before > 0);

        _private = true;
        Assert.Equal(YouTubeAccountState.PrivateSaved, account.State());
        Assert.False(account.SignedIn);
        Assert.True(account.HasData);
        Assert.Null(account.Begin());
        Assert.Equal(before, _flip.Unprotected); // nothing was decrypted

        Assert.True(account.SignOut().Complete); // removing it needs no reading either
        Assert.Equal(YouTubeAccountState.PrivateNothing, account.State());
        Assert.Equal(before, _flip.Unprotected);
        _private = false;
        Assert.Equal(YouTubeAccountState.NotSignedIn, account.State());
    }

    [Fact]
    public void A_second_player_neither_uses_nor_clears_the_sign_in_of_the_first()
    {
        YouTubeAccount first = Open();
        Assert.True(first.Save(SignInSamples.SignedIn()));
        Assert.True(first.Available);
        using YouTubeSignInRun run = first.Begin()!;
        using YouTubeCookieFile file = YouTubeCookieFile.Write(first.CookieFolder, run.Cookies); // its yt-dlp runs
        string profile = first.BeginSignIn()!.ProfileFolder;
        Directory.CreateDirectory(profile);

        using var second = new YouTubeAccount(_folder, _flip, () => _now, () => _private);
        Assert.False(second.Available);
        Assert.Equal(YouTubeAccountState.OtherPlayer, second.State());
        Assert.Null(second.Begin());
        Assert.Null(second.BeginSignIn());
        Assert.False(second.Save(Other()));
        Assert.False(second.SignOut().Complete);
        Assert.True(second.Shutdown(Briefly)); // closing it clears nothing either

        Assert.True(File.Exists(file.Path)); // its start cleared nothing, and neither did asking
        Assert.True(Directory.Exists(profile));
        Assert.True(File.Exists(Saved));
        Assert.Equal("SAPISID-secret", Held(first)![0].Value);

        // The first player ends, as when the viewer closes it and opens it again at once: the second, which
        // started while the first was still closing, has the sign-in from then on.
        first.Dispose();
        Assert.Equal(YouTubeAccountState.SignedIn, second.State());
        Assert.True(second.Available);
        Assert.Equal("SAPISID-secret", Held(second)![0].Value);
        Assert.NotNull(second.BeginSignIn());
        Assert.False(File.Exists(file.Path)); // and it cleared what its start could not
        Assert.False(Directory.Exists(profile));

        // A player that has ended does not take it back.
        Assert.False(first.Available);
        second.Dispose();
        Assert.False(second.Available);
        Assert.Null(second.Begin());
        using var third = new YouTubeAccount(_folder, _flip, () => _now, () => _private);
        Assert.True(third.Available);
    }

    [Fact]
    public void A_save_that_a_crash_cut_short_leaves_nothing_behind()
    {
        string staged = Saved + ".0123456789abcdef.tmp";
        Directory.CreateDirectory(_folder);
        File.WriteAllText(staged, "half");
        YouTubeAccount account = Open();
        Assert.False(File.Exists(staged)); // the start of the player clears it

        File.WriteAllText(staged, "half");
        Assert.True(account.HasData);
        Assert.Equal(YouTubeAccountState.LeftoverFiles, account.State());
        Assert.True(account.SignOut().Complete);
        Assert.False(File.Exists(staged));
        Assert.False(account.HasData);
    }

    [Fact]
    public void Closing_the_player_stops_the_runs_with_the_sign_in()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        YouTubeSignInRun run = account.Begin()!;
        using CancellationTokenRegistration ends = run.Stopped.Register(run.Dispose); // as a killed yt-dlp does

        Assert.True(account.Shutdown(Briefly));

        Assert.True(run.Stopped.IsCancellationRequested);
        Assert.True(account.SignedIn); // closing is not signing out
    }

    /// <summary>#1688: their own end needs a thread of the pool, which may come too late.</summary>
    [Fact]
    public void Closing_the_player_ends_the_programs_of_those_runs_itself_once_they_are_called_off()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        int ended = 0;
        Assert.True(account.Shutdown(Briefly, () => ended++));
        Assert.Equal(0, ended); // no run has the sign-in, and the others are not this one's
        YouTubeSignInRun run = account.Begin()!;

        Assert.True(account.Shutdown(Briefly, () =>
        {
            ended++;
            Assert.True(run.Stopped.IsCancellationRequested); // or it would start the next program
            run.Dispose();
        }));

        Assert.Equal(1, ended);
    }

    [Fact]
    public void Starting_removes_what_a_player_that_ended_too_early_left()
    {
        string cookies = Path.Combine(_folder, "youtube-cookies");
        Directory.CreateDirectory(cookies);
        string left = Path.Combine(cookies, YouTubeCookieFile.Prefix + "left.txt");
        File.WriteAllText(left, "left");
        string profile = Path.Combine(_folder, "youtube-signin-profiles", "left");
        Directory.CreateDirectory(Path.Combine(profile, "EBWebView"));
        File.WriteAllText(Path.Combine(profile, "EBWebView", "Cookies"), "profile");

        YouTubeAccount account = Open();

        Assert.Equal(cookies, account.CookieFolder);
        Assert.False(File.Exists(left)); // it ended in the middle of a lookup
        Assert.Equal(Path.GetDirectoryName(profile), account.ProfilesFolder);
        Assert.False(Directory.Exists(account.ProfilesFolder)); // it ended before the sign-in window's browser let go
    }

    private string LeftProfile => Path.Combine(_folder, "youtube-signin-profiles", "left");

    /// <summary>Root may write where nobody may, so there a profile cannot be held.</summary>
    private static bool CannotHold => !OperatingSystem.IsWindows() && Environment.UserName == "root";

    [Fact]
    public async Task A_profile_that_is_still_held_at_the_start_goes_when_its_browser_lets_go()
    {
        if (CannotHold)
            return;
        YouTubeAccount account;
        string mine;
        var seen = new List<YouTubeAccountState>();
        using (new HeldProfile(LeftProfile))
        {
            var start = System.Diagnostics.Stopwatch.StartNew();
            account = Open();
            Assert.True(start.ElapsedMilliseconds < 900, $"The start took {start.ElapsedMilliseconds} ms.");
            account.Changed += () => seen.Add(account.State());
            Assert.Equal(YouTubeAccountState.LeftoverFiles, account.State());

            // A sign-in that begins meanwhile. Its window has not made the folder yet.
            mine = account.BeginSignIn()!.ProfileFolder;
            await Task.Delay(1000);
            Assert.True(Directory.Exists(LeftProfile));
            Assert.False(account.Clearing.IsCompleted);
            Directory.CreateDirectory(Path.Combine(mine, "EBWebView"));
        }

        await account.Clearing.WaitAsync(TimeSpan.FromSeconds(10));

        Assert.False(Directory.Exists(LeftProfile));
        Assert.True(Directory.Exists(Path.Combine(mine, "EBWebView")));
        Assert.Equal([YouTubeAccountState.NotSignedIn], seen); // whoever shows the state is told
    }

    [Fact]
    public async Task The_folder_of_the_profiles_stays_for_a_sign_in_window_that_has_just_opened()
    {
        if (CannotHold)
            return;
        YouTubeAccount account;
        using (new HeldProfile(LeftProfile))
        {
            account = Open();
            Assert.NotNull(account.BeginSignIn());
        }

        await account.Clearing.WaitAsync(TimeSpan.FromSeconds(10));

        Assert.False(Directory.Exists(LeftProfile));
        Assert.True(Directory.Exists(account.ProfilesFolder));
    }

    [Fact]
    public async Task A_player_that_gets_the_sign_in_later_does_not_wait_for_a_held_profile()
    {
        if (CannotHold)
            return;
        var first = new YouTubeAccount(_folder, _flip, () => _now, () => _private);
        using var second = new YouTubeAccount(_folder, _flip, () => _now, () => _private);
        Assert.False(second.Available);
        using (new HeldProfile(LeftProfile))
        {
            first.Dispose();
            var ask = System.Diagnostics.Stopwatch.StartNew();
            Assert.True(second.Available); // under the lock
            Assert.True(ask.ElapsedMilliseconds < 900, $"It took {ask.ElapsedMilliseconds} ms.");
            Assert.True(Directory.Exists(LeftProfile));
        }

        await second.Clearing.WaitAsync(TimeSpan.FromSeconds(10));

        Assert.False(Directory.Exists(second.ProfilesFolder));
    }

    [Fact]
    public async Task Signing_out_while_a_held_profile_is_tried_again_removes_it_too()
    {
        if (CannotHold)
            return;
        YouTubeAccount account;
        Task<YouTubeSignOutResult> signOut;
        using (new HeldProfile(LeftProfile))
        {
            account = Open();
            signOut = Task.Run(() => account.SignOut());
            await Task.Delay(600);
            Assert.False(signOut.IsCompleted);
        }

        Assert.True((await signOut.WaitAsync(TimeSpan.FromSeconds(15))).Complete);
        await account.Clearing.WaitAsync(TimeSpan.FromSeconds(10));
        Assert.False(account.HasData);
    }

    [Fact]
    public async Task A_player_that_closes_leaves_a_held_profile_to_the_next_start()
    {
        if (CannotHold)
            return;
        using (new HeldProfile(LeftProfile))
        {
            var first = new YouTubeAccount(_folder, _flip, () => _now, () => _private);
            var close = System.Diagnostics.Stopwatch.StartNew();
            Assert.True(first.Shutdown());
            first.Dispose();
            Assert.True(close.ElapsedMilliseconds < 900, $"The close took {close.ElapsedMilliseconds} ms.");
            await first.Clearing.WaitAsync(TimeSpan.FromSeconds(5));
        }
        await Task.Delay(600);
        Assert.True(Directory.Exists(LeftProfile)); // it does not go on behind the back of the next player

        using var next = new YouTubeAccount(_folder, _flip, () => _now, () => _private);
        Assert.False(Directory.Exists(next.ProfilesFolder));
    }

    [Fact]
    public void What_a_link_in_place_of_the_profiles_points_at_is_left_alone()
    {
        if (OperatingSystem.IsWindows())
            return; // making a link needs a right that the account of the tests may not have
        string elsewhere = Path.Combine(_folder, "elsewhere");
        Directory.CreateDirectory(Path.Combine(elsewhere, "not-ours"));
        Directory.CreateSymbolicLink(Path.Combine(_folder, "youtube-signin-profiles"), elsewhere);

        YouTubeAccount account = Open();

        Assert.False(Path.Exists(account.ProfilesFolder));
        Assert.True(Directory.Exists(Path.Combine(elsewhere, "not-ours")));
    }
}

public class YouTubeSignInPolicyTests
{
    [Theory]
    [InlineData(YouTubeSignInPolicy.Start, YouTubeSignInRoute.Window)]
    [InlineData("https://accounts.google.com/v3/signin/challenge/pwd?x=1", YouTubeSignInRoute.Window)]
    [InlineData("https://accounts.youtube.com/accounts/SetSID?ssdc=1", YouTubeSignInRoute.Window)]
    [InlineData("https://www.youtube.com/", YouTubeSignInRoute.Window)]
    [InlineData("https://consent.youtube.com/m?continue=x", YouTubeSignInRoute.Window)]
    [InlineData("about:blank", YouTubeSignInRoute.Window)]
    [InlineData("https://support.google.com/accounts", YouTubeSignInRoute.Browser)]
    [InlineData("https://policies.google.com/privacy", YouTubeSignInRoute.Browser)]
    [InlineData("https://example.com/", YouTubeSignInRoute.Browser)]
    [InlineData("http://accounts.google.com/", YouTubeSignInRoute.Refused)] // not secure: neither the sign-in nor handed on
    [InlineData("http://example.com/", YouTubeSignInRoute.Refused)]
    [InlineData("https://accounts.google.com.example.org/", YouTubeSignInRoute.Browser)]
    [InlineData("https://accounts.google.com:8443/", YouTubeSignInRoute.Browser)]
    [InlineData("https://accounts.google.com@example.org/", YouTubeSignInRoute.Refused)]
    [InlineData("https://user@accounts.google.com/", YouTubeSignInRoute.Refused)]
    [InlineData("file:///C:/Windows/win.ini", YouTubeSignInRoute.Refused)]
    [InlineData("javascript:alert(1)", YouTubeSignInRoute.Refused)]
    [InlineData("ms-settings:privacy", YouTubeSignInRoute.Refused)]
    [InlineData("data:text/html,x", YouTubeSignInRoute.Refused)]
    [InlineData("", YouTubeSignInRoute.Refused)]
    [InlineData(null, YouTubeSignInRoute.Refused)]
    public void The_window_shows_only_the_pages_of_a_sign_in(string? address, YouTubeSignInRoute expected)
        => Assert.Equal(expected, YouTubeSignInPolicy.Page(address));

    [Theory]
    [InlineData("https://www.google.com/recaptcha/api2/anchor?k=1", true)]
    [InlineData("https://accounts.youtube.com/accounts/CheckConnection", true)]
    [InlineData("about:blank", true)]
    [InlineData("https://example.com/frame", false)]
    [InlineData("http://www.google.com/", false)]
    [InlineData("https://google.com.example.org/", false)]
    public void Frames_come_from_google_and_youtube_only(string address, bool expected)
        => Assert.Equal(expected, YouTubeSignInPolicy.Frame(address));

    [Theory]
    [InlineData("https://ssl.gstatic.com/accounts/ui/logo.svg", true)]
    [InlineData("https://lh3.googleusercontent.com/a/photo", true)]
    [InlineData("https://fonts.googleapis.com/css", true)]
    [InlineData("https://i.ytimg.com/vi/x/default.jpg", true)]
    [InlineData("data:image/png;base64,AAAA", true)]
    [InlineData("https://example.com/collect", false)]
    [InlineData("https://gstatic.com.example.org/x.js", false)]
    [InlineData("http://ssl.gstatic.com/x.js", false)]
    [InlineData("wss://example.com/socket", false)]
    [InlineData(null, false)]
    public void Pages_fetch_from_google_and_youtube_only(string? address, bool expected)
        => Assert.Equal(expected, YouTubeSignInPolicy.Resource(address));

    [Theory]
    [InlineData("https://www.youtube.com/", true)]
    [InlineData("https://m.youtube.com/?app=m", true)]
    [InlineData("https://accounts.youtube.com/accounts/SetSID", false)] // the hand-over is not finished there
    [InlineData("https://accounts.google.com/", false)]
    [InlineData("https://www.youtube.com.example.org/", false)]
    public void The_sign_in_is_looked_for_once_the_window_is_on_youtube(string address, bool expected)
        => Assert.Equal(expected, YouTubeSignInPolicy.IsYouTubePage(address));
}

public class YouTubeSignInResolveTests
{
    private const string BotCheck = "ERROR: [youtube] x: Sign in to confirm you're not a bot";
    private const string AgeGate = "ERROR: [youtube] x: Sign in to confirm your age";
    private const string Playable = """{"title":"T","url":"https://media.test/v"}""";
    private static readonly TimeSpan Soon = TimeSpan.FromSeconds(30);

    private sealed class FakeSignIn(IReadOnlyList<YouTubeCookie>? cookies) : IYouTubeSignIn
    {
        public int Asked;
        public int Ended;
        public bool Allowed = true;
        public bool Available { get; set; } = true;
        public CancellationTokenSource Stop { get; } = new();
        public List<IReadOnlyList<YouTubeCookie>> Kept { get; } = new();
        public string CookieFolder { get; } = Path.Combine(SignInSamples.NewFolder(), "cookies");

        public YouTubeSignInRun? Begin()
        {
            Asked++;
            return cookies is null
                ? null
                : new YouTubeSignInRun(cookies, Stop.Token, () => Allowed, Kept.Add, () => Ended++);
        }

        public string[] FilesLeft() => Directory.Exists(CookieFolder) ? Directory.GetFiles(CookieFolder) : [];
    }

    private static YouTubeLink Link()
    {
        YouTubeLink.Classify("https://youtu.be/dQw4w9WgXcQ", out var link);
        return link!;
    }

    private static YouTubeResolver Resolver(YouTubeResolver.ToolRunner run, IYouTubeSignIn? signIn, bool own = true)
        => new(() => [new YouTubeToolset("yt-dlp.exe", "deno.exe", own, "deno.exe")], run, Soon, null, signIn);

    private static string? CookiesPath(IReadOnlyList<string> arguments)
    {
        int at = arguments.ToList().IndexOf("--cookies");
        return at < 0 ? null : arguments[at + 1];
    }

    private static Task<ToolOutput> Refuse(string stderr) => Task.FromResult(new ToolOutput(1, "", stderr));

    private static Task<ToolOutput> Play() => Task.FromResult(new ToolOutput(0, Playable, ""));

    [Fact]
    public async Task A_video_that_opens_without_the_sign_in_never_touches_it()
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        var runs = new List<IReadOnlyList<string>>();

        await Resolver((_, arguments, _, _) => { runs.Add(arguments); return Play(); }, signIn)
            .ResolveAsync(Link(), privateSession: false);

        Assert.Single(runs);
        Assert.Null(CookiesPath(runs[0]));
        Assert.Equal(0, signIn.Asked);
        Assert.Empty(signIn.FilesLeft());
    }

    [Fact]
    public async Task After_a_bot_check_the_same_video_opens_with_the_sign_in_from_a_private_file()
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        var runs = new List<IReadOnlyList<string>>();
        string? seenPath = null, seenText = null;
        UnixFileMode? mode = null;

        YouTubeVideo video = await Resolver((_, arguments, _, _) =>
        {
            runs.Add(arguments);
            if (CookiesPath(arguments) is not { } path)
                return Refuse(BotCheck);
            (seenPath, seenText) = (path, File.ReadAllText(path));
            if (!OperatingSystem.IsWindows())
                mode = File.GetUnixFileMode(path);
            return Play();
        }, signIn).ResolveAsync(Link(), privateSession: false);

        Assert.Equal("T", video.Title);
        Assert.Equal(3, runs.Count); // yt-dlp as it is, the other player clients, the sign-in
        Assert.Null(CookiesPath(runs[0]));
        Assert.Null(CookiesPath(runs[1]));
        Assert.Equal(signIn.CookieFolder, Path.GetDirectoryName(seenPath));
        Assert.Contains("SAPISID\tSAPISID-secret", seenText);
        Assert.DoesNotContain("example.com", seenText);
        if (!OperatingSystem.IsWindows())
            Assert.Equal(UnixFileMode.UserRead | UnixFileMode.UserWrite, mode);
        Assert.Contains("--no-cache-dir", runs[2]);
        Assert.DoesNotContain(runs[2], argument => argument.Contains("secret")); // the path, never a cookie
        Assert.Equal(new[] { "--", "https://www.youtube.com/watch?v=dQw4w9WgXcQ" }, runs[2].TakeLast(2));
        Assert.False(File.Exists(seenPath));
        Assert.Empty(signIn.FilesLeft());
    }

    [Fact]
    public async Task A_video_that_asks_for_an_account_goes_straight_to_the_sign_in()
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        var runs = new List<IReadOnlyList<string>>();

        await Resolver((_, arguments, _, _) =>
        {
            runs.Add(arguments);
            return CookiesPath(arguments) is null ? Refuse(AgeGate) : Play();
        }, signIn).ResolveAsync(Link(), privateSession: false);

        Assert.Equal(2, runs.Count);
        Assert.NotNull(CookiesPath(runs[1]));
    }

    [Theory]
    [InlineData(BotCheck, YouTubeErrorKind.BotCheck, 2)]
    [InlineData(AgeGate, YouTubeErrorKind.SignInRequired, 1)]
    public async Task A_private_session_neither_reads_nor_uses_the_sign_in(string stderr, YouTubeErrorKind kind, int expectedRuns)
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        var runs = new List<IReadOnlyList<string>>();

        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            Resolver((_, arguments, _, _) => { runs.Add(arguments); return Refuse(stderr); }, signIn)
                .ResolveAsync(Link(), privateSession: true));

        Assert.Equal(kind, error.Kind);
        Assert.Equal(YouTubeSignInOffer.PrivateSession, error.Offer);
        Assert.Contains("private session does not use your YouTube sign-in", error.Message);
        Assert.Equal(expectedRuns, runs.Count);
        Assert.All(runs, run => Assert.Null(CookiesPath(run)));
        Assert.Equal(0, signIn.Asked);
        Assert.Empty(signIn.FilesLeft());
    }

    /// <summary>The next video of its queue, and the same one tried again. The window tells History of both first.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // it was open when the session began
    public async Task What_was_chosen_in_a_private_session_does_not_get_the_sign_in_after_it(bool fromPrivate)
    {
        var history = new HistoryService(null);
        OkPlayer.Core.Ffi.QueueResume queue = new Jellyfin.FakeQueueCore().Resume;
        void Switch(bool on)
        {
            history.Private = on;
            queue.PrivateChanged(on);
        }
        if (fromPrivate)
        {
            Switch(true); // the queue is chosen in it, and goes on to the video after it
            queue.QueueOpened(privateSession: true);
            Switch(false);
        }
        history.Opened(Link().WatchUrl, byViewer: true, fromPrivate: queue.OpensFromPrivate(inQueue: true));
        if (!fromPrivate)
        {
            Switch(true);
            Switch(false);
        }
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        YouTubeResolver resolver = Resolver(
            (_, arguments, _, _) => CookiesPath(arguments) is null ? Refuse(AgeGate) : Play(), signIn);

        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() => resolver.ResolveAsync(Link(), queue.PrivateLookup(history, Link().WatchUrl)));

        Assert.Equal(YouTubeSignInOffer.PrivateSession, error.Offer); // the window offers no sign-in then
        Assert.Equal(0, signIn.Asked);
        Assert.DoesNotContain("turn Private session off", YouTubeErrors.Message(error, privateSession: false));
        Assert.Equal(error.Message, YouTubeErrors.Message(error, privateSession: true));

        history.Opened(Link().WatchUrl, byViewer: true); // chosen anew
        Assert.Equal("T", (await resolver.ResolveAsync(Link(), queue.PrivateLookup(history, Link().WatchUrl))).Title);
        Assert.Equal(1, signIn.Asked);
    }

    /// <summary>It was tried in a private session, and an ordinary queue comes to it later by itself.</summary>
    [Fact]
    public async Task A_video_of_an_ordinary_queue_gets_the_sign_in_also_when_it_was_open_in_a_private_session()
    {
        var history = new HistoryService(null);
        OkPlayer.Core.Ffi.QueueResume queue = new Jellyfin.FakeQueueCore().Resume;
        string page = Link().WatchUrl;
        history.Private = true;
        queue.PrivateChanged(true);
        queue.QueueOpened(privateSession: true);
        history.Opened(page, byViewer: true);
        history.Private = false;
        queue.PrivateChanged(false);

        queue.QueueOpened(privateSession: false);
        history.Opened("/films/a.mkv", byViewer: true);
        history.Opened(page, byViewer: false, fromPrivate: queue.OpensFromPrivate(inQueue: true));
        Assert.True(history.IsPrivate(page)); // History counts it as reached only when it has loaded
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        YouTubeResolver resolver = Resolver(
            (_, arguments, _, _) => CookiesPath(arguments) is null ? Refuse(AgeGate) : Play(), signIn);
        Func<bool> isPrivate = queue.PrivateLookup(history, page);
        Assert.Equal("T", (await resolver.ResolveAsync(Link(), isPrivate)).Title);
        Assert.Equal(1, signIn.Asked);

        history.Private = true; // a session that comes and goes during the lookup counts
        queue.PrivateChanged(true);
        Assert.True(isPrivate());
        history.Private = false;
        queue.PrivateChanged(false);
        Assert.True(isPrivate());
    }

    /// <summary>It comes back from under a song, whose queue is still in front when the lookup begins.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void A_parked_video_is_looked_up_as_its_own_queue_says(bool guest)
    {
        var history = new HistoryService(null);
        OkPlayer.Core.Ffi.QueueResume queue = new Jellyfin.FakeQueueCore().Resume;
        string page = Link().WatchUrl;
        history.Opened(page, byViewer: true, fromPrivate: true);
        queue.QueueReturned(withheld: false, guest: !guest);
        Assert.Equal(guest, queue.PrivateLookup(history, page, new ParkedLane(MediaLane.Video, page, null) { Guest = guest })());
    }

    /// <summary>A list that was chosen in the session and read after it: its first video opens before the queue is there.</summary>
    [Fact]
    public void The_first_video_of_a_list_from_a_private_session_is_looked_up_without_the_sign_in()
    {
        var history = new HistoryService(null);
        OkPlayer.Core.Ffi.QueueResume queue = new Jellyfin.FakeQueueCore().Resume;
        string page = Link().WatchUrl;
        queue.PrivateChanged(true);
        int switches = queue.ReadsList(inQueue: false);
        queue.PrivateChanged(false);
        queue.QueueReturned(withheld: false); // an ordinary queue is in front meanwhile
        queue.OpensAcross(switches);
        history.Opened(page, byViewer: true, fromPrivate: queue.OpensFromPrivate(inQueue: false));
        Assert.True(queue.PrivateLookup(history, page)());
    }

    [Theory]
    [InlineData(BotCheck, YouTubeErrorKind.BotCheck)]
    [InlineData(AgeGate, YouTubeErrorKind.SignInRequired)]
    public async Task Without_a_sign_in_the_refusal_offers_one(string stderr, YouTubeErrorKind kind)
    {
        var signIn = new FakeSignIn(null);

        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            Resolver((_, _, _, _) => Refuse(stderr), signIn).ResolveAsync(Link(), privateSession: false));

        Assert.Equal(kind, error.Kind);
        Assert.Equal(YouTubeSignInOffer.Offered, error.Offer);
        Assert.Contains("Sign in to YouTube in OK Player", error.Message);
        Assert.Equal(1, signIn.Asked);
    }

    [Fact]
    public async Task A_player_that_cannot_open_the_sign_in_window_does_not_offer_to()
    {
        // A second player: the first has the sign-in, and its own window would never open.
        var signIn = new FakeSignIn(null) { Available = false };

        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            Resolver((_, _, _, _) => Refuse(BotCheck), signIn).ResolveAsync(Link(), privateSession: false));

        Assert.Equal(YouTubeSignInOffer.Unavailable, error.Offer);
        Assert.DoesNotContain("Sign in to YouTube in OK Player", error.Message);
    }

    [Fact]
    public async Task A_resolver_without_a_sign_in_window_offers_nothing()
    {
        var plain = await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            Resolver((_, _, _, _) => Refuse(AgeGate), signIn: null).ResolveAsync(Link(), privateSession: false));
        Assert.Equal(YouTubeSignInOffer.Unavailable, plain.Offer);
        Assert.DoesNotContain("Sign in to YouTube in OK Player", plain.Message);

        // The open that names no session never uses the sign-in either.
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        var guest = await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            Resolver((_, _, _, _) => Refuse(AgeGate), signIn).ResolveAsync(Link()));
        Assert.Equal(YouTubeSignInOffer.Unavailable, guest.Offer);
        Assert.Equal(0, signIn.Asked);
    }

    [Fact]
    public async Task A_yt_dlp_that_is_not_the_players_own_never_gets_the_cookies()
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        var runs = new List<IReadOnlyList<string>>();

        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            Resolver((_, arguments, _, _) => { runs.Add(arguments); return Refuse(BotCheck); }, signIn, own: false)
                .ResolveAsync(Link(), privateSession: false));

        Assert.Equal(YouTubeSignInOffer.Unavailable, error.Offer);
        Assert.All(runs, run => Assert.Null(CookiesPath(run)));
        Assert.Equal(0, signIn.Asked);
    }

    [Fact]
    public void Only_a_yt_dlp_installed_with_the_player_or_updated_by_it_is_its_own()
    {
        string app = Path.Combine(Path.GetTempPath(), "okp-app");
        string inApp = Path.Combine(app, "yt-dlp.exe");
        string onPath = Path.Combine(Path.GetTempPath(), "okp-bin", "yt-dlp.exe");
        string below = Path.Combine(app, "tools", "yt-dlp.exe");
        var updated = new OkPlayer.Core.Ffi.YouTubeToolPaths("updated-yt-dlp.exe", null, Updating: false);

        Assert.True(YouTubeResolver.Toolsets(null, inApp, null, app)[0].Own);
        Assert.True(YouTubeResolver.Toolsets(null, inApp, null, app + Path.DirectorySeparatorChar)[0].Own);
        Assert.False(YouTubeResolver.Toolsets(null, onPath, null, app)[0].Own);
        Assert.False(YouTubeResolver.Toolsets(null, below, null, app)[0].Own);
        Assert.False(YouTubeResolver.Toolsets(null, inApp, null)[0].Own);
        Assert.Equal([true, false], YouTubeResolver.Toolsets(updated, onPath, null, app).Select(set => set.Own));
    }

    [Fact]
    public async Task A_refusal_with_the_sign_in_says_so_and_leaves_no_file()
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());

        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            Resolver((_, _, _, _) => Refuse(BotCheck + " SAPISID-secret"), signIn).ResolveAsync(Link(), privateSession: false));

        Assert.Equal(YouTubeSignInOffer.AlreadySignedIn, error.Offer);
        Assert.Contains("even with your sign-in", error.Message);
        Assert.DoesNotContain("secret", error.ToString());
        Assert.Empty(signIn.FilesLeft());
    }

    private static OperationCanceledException Cancelled(CancellationTokenSource viewer)
    {
        viewer.Cancel();
        return new OperationCanceledException(viewer.Token);
    }

    public static TheoryData<string> Endings => new() { "crash", "timeout", "cancel", "blocked", "too much", "other verdict" };

    [Theory]
    [MemberData(nameof(Endings))]
    public async Task The_cookies_file_is_gone_however_the_signed_in_run_ends(string ending)
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        string? seen = null;
        using var viewer = new CancellationTokenSource();

        Exception error = await Assert.ThrowsAnyAsync<Exception>(() => Resolver((_, arguments, _, _) =>
        {
            if (CookiesPath(arguments) is not { } path)
                return Refuse(BotCheck);
            seen = path;
            Assert.True(File.Exists(path));
            return ending switch
            {
                "crash" => Task.FromResult(new ToolOutput(-1073741819, "", "Traceback SAPISID-secret")), // no verdict
                "timeout" => throw new TimeoutException(),
                "cancel" => throw Cancelled(viewer),
                "blocked" => throw new Win32Exception(5, path + " SAPISID-secret"),
                "too much" => throw new InvalidDataException(),
                _ => Refuse("ERROR: [youtube] x: Video unavailable"),
            };
        }, signIn).ResolveAsync(Link(), privateSession: false, viewer.Token));

        Assert.NotNull(seen);
        Assert.Equal(1, signIn.Ended); // the run is given back after its file is gone
        Assert.False(File.Exists(seen));
        Assert.Empty(signIn.FilesLeft());
        Assert.DoesNotContain("secret", error.ToString());
        Assert.DoesNotContain(seen!, error.ToString());
        if (ending == "cancel")
            Assert.IsAssignableFrom<OperationCanceledException>(error);
        else
            Assert.IsType<YouTubeResolveException>(error);
    }

    [Fact]
    public async Task Cookies_yt_dlp_rotated_are_kept_and_a_file_cut_off_by_a_deadline_is_not()
    {
        static string Rotate(string path)
        {
            IReadOnlyList<YouTubeCookie> now = YouTubeCookies.ParseNetscape(File.ReadAllText(path));
            File.WriteAllText(path, YouTubeCookies.NetscapeText(
                [.. now.Where(c => c.Name != "SAPISID"), SignInSamples.Cookie("SAPISID", "rotated")]));
            return path;
        }

        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        await Resolver((_, arguments, _, _) =>
        {
            if (CookiesPath(arguments) is not { } path)
                return Refuse(AgeGate);
            Rotate(path);
            return Play();
        }, signIn).ResolveAsync(Link(), privateSession: false);

        YouTubeCookie kept = Assert.Single(Assert.Single(signIn.Kept));
        Assert.Equal(("SAPISID", "rotated"), (kept.Name, kept.Value));

        // A refusal that yt-dlp reached by itself still rotates.
        var refused = new FakeSignIn(SignInSamples.SignedIn());
        await Assert.ThrowsAsync<YouTubeResolveException>(() => Resolver((_, arguments, _, _) =>
        {
            if (CookiesPath(arguments) is { } path)
                Rotate(path);
            return Refuse(AgeGate);
        }, refused).ResolveAsync(Link(), privateSession: false));
        Assert.Single(refused.Kept);

        var cut = new FakeSignIn(SignInSamples.SignedIn());
        await Assert.ThrowsAsync<YouTubeResolveException>(() => Resolver((_, arguments, _, _) =>
        {
            if (CookiesPath(arguments) is not { } path)
                return Refuse(AgeGate);
            Rotate(path);
            throw new TimeoutException(); // killed while it wrote
        }, cut).ResolveAsync(Link(), privateSession: false));
        Assert.Empty(cut.Kept);
    }

    // ---- a stand-in yt-dlp as a real process ----

    /// <summary>A program for the player to start. Another process writes it: a file that is open for writing cannot be started
    /// ("Text file busy"), and a process that another test starts just then holds what is open here for a moment
    /// longer.</summary>
    private static string Script(string body)
    {
        string folder = SignInSamples.NewFolder();
        string text = Path.Combine(folder, "text"), path = Path.Combine(folder, "yt-dlp");
        File.WriteAllText(text, "#!/bin/sh\n" + body.ReplaceLineEndings("\n"));
        File.SetUnixFileMode(text, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
        using var copy = System.Diagnostics.Process.Start("/bin/cp", [text, path]);
        copy.WaitForExit();
        Assert.Equal(0, copy.ExitCode);
        return path;
    }

    // Finds the file named after --cookies; without one it answers as YouTube does to a bot.
    private const string FindCookies = """
        cookies=
        while [ $# -gt 0 ]; do
          if [ "$1" = "--cookies" ]; then cookies=$2; fi
          shift
        done
        if [ -z "$cookies" ]; then
          echo "ERROR: [youtube] x: Sign in to confirm you're not a bot" >&2
          exit 1
        fi

        """;

    private static YouTubeResolver RealResolver(string tool, IYouTubeSignIn signIn, TimeSpan timeout) =>
        new(() => [new YouTubeToolset(tool, null, Own: true)], BoundedProcess.RunAsync, timeout, null, signIn);

    // ---- what the review of the first version asked for ----

    [Fact]
    public async Task No_run_loads_plugins_and_the_run_with_the_sign_in_takes_only_the_players_own_deno()
    {
        var runs = new List<IReadOnlyList<string>>();
        YouTubeResolver.ToolRunner run = (_, arguments, _, _) =>
        {
            runs.Add(arguments);
            return CookiesPath(arguments) is null ? Refuse(BotCheck) : Play();
        };
        static string? Deno(IReadOnlyList<string> arguments)
        {
            int at = arguments.ToList().IndexOf("--js-runtimes");
            return at < 0 ? null : arguments[at + 1];
        }

        // A Deno from PATH serves the runs without the sign-in and never the one with it.
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        await new YouTubeResolver(() => [new YouTubeToolset("yt-dlp.exe", "path-deno.exe", Own: true)], run, Soon, null, signIn)
            .ResolveAsync(Link(), privateSession: false);
        Assert.Equal(3, runs.Count);
        Assert.All(runs, arguments => Assert.Contains("--no-plugin-dirs", arguments));
        Assert.All(runs, arguments => Assert.True(
            arguments.ToList().IndexOf("--no-plugin-dirs") < arguments.ToList().IndexOf("--"))); // an option, not an operand
        Assert.Equal("deno:path-deno.exe", Deno(runs[0]));
        Assert.DoesNotContain("--no-js-runtimes", runs[0]);
        Assert.DoesNotContain("--no-js-runtimes", runs[1]);
        // Without a Deno of its own the run is told to use none: left alone, yt-dlp would find one in PATH.
        Assert.Null(Deno(runs[2]));
        Assert.Contains("--no-js-runtimes", runs[2]);

        runs.Clear();
        await new YouTubeResolver(
            () => [new YouTubeToolset("yt-dlp.exe", "path-deno.exe", Own: true, OwnDeno: "own-deno.exe")], run, Soon, null,
            new FakeSignIn(SignInSamples.SignedIn())).ResolveAsync(Link(), privateSession: false);
        Assert.Equal("deno:own-deno.exe", Deno(runs[2]));
        // First the list is cleared, then the player's own is named: the other order would clear that too.
        Assert.True(runs[2].ToList().IndexOf("--no-js-runtimes") < runs[2].ToList().IndexOf("--js-runtimes"));
        Assert.Equal(1, runs[2].Count(argument => argument == "--js-runtimes"));
    }

    /// <summary>#1686: the time of the lookup is up once YouTube has refused. The viewer still gets the refusal, with what they
    /// can do about it. A sign-in has its turn all the same, and when that takes too long it is only a matter of time.</summary>
    [Theory]
    [InlineData(false, false)]
    [InlineData(false, true)] // no time is left even to begin
    [InlineData(true, false)]
    [InlineData(true, true)]
    public async Task A_refusal_is_not_forgotten_when_the_other_clients_run_out_of_time(bool signedIn, bool over)
    {
        foreach (bool isPrivate in new[] { false, true })
        {
            int runs = 0;
            var resolver = new YouTubeResolver(() => [new YouTubeToolset("yt-dlp.exe", null, Own: true)], async (_, _, _, _) =>
            {
                if (++runs > 1)
                    throw new TimeoutException();
                if (over)
                    await Task.Delay(100);
                return await Refuse(BotCheck);
            }, Soon, null, new FakeSignIn(signedIn ? SignInSamples.SignedIn() : null), over ? TimeSpan.FromMilliseconds(50) : null);

            var error = await Assert.ThrowsAsync<YouTubeResolveException>(() => resolver.ResolveAsync(Link(), isPrivate));

            Assert.Equal(isPrivate ? (YouTubeErrorKind.BotCheck, YouTubeSignInOffer.PrivateSession)
                : signedIn ? (YouTubeErrorKind.TimedOut, YouTubeSignInOffer.Unavailable)
                : (YouTubeErrorKind.BotCheck, YouTubeSignInOffer.Offered), (error.Kind, error.Offer));
            Assert.Equal((over ? 1 : 2) + (signedIn && !isPrivate ? 1 : 0), runs);
        }
    }

    /// <summary>It comes last, and two silent connections in each run before it used to leave it too little (#1686).</summary>
    [Theory]
    [InlineData(BotCheck)] // the other clients are asked before it
    [InlineData(AgeGate)]
    public async Task The_run_with_the_sign_in_has_its_time_whatever_the_others_took(string refusal)
    {
        TimeSpan? had = null;
        async Task<YouTubeVideo> PlaysAsync(TimeSpan timeout, TimeSpan limit) => await new YouTubeResolver(
            () => [new YouTubeToolset("yt-dlp.exe", null, Own: true)], async (_, arguments, time, _) =>
            {
                if (CookiesPath(arguments) is null)
                {
                    await Task.Delay(30);
                    return await Refuse(refusal);
                }
                had = time;
                return await Play();
            }, timeout, null, new FakeSignIn(SignInSamples.SignedIn()), limit).ResolveAsync(Link(), privateSession: false);

        await PlaysAsync(TimeSpan.FromSeconds(45), TimeSpan.FromMilliseconds(10)); // nothing is left
        Assert.Equal(TimeSpan.FromSeconds(25), had);
        await PlaysAsync(TimeSpan.FromSeconds(45), TimeSpan.FromSeconds(40)); // more is left than that
        Assert.InRange(had!.Value, TimeSpan.FromSeconds(26), TimeSpan.FromSeconds(40));
        await PlaysAsync(TimeSpan.FromSeconds(45), TimeSpan.FromHours(1)); // never more than any run
        Assert.Equal(TimeSpan.FromSeconds(45), had);
    }

    [Fact]
    public async Task A_run_that_was_called_off_does_not_start()
    {
        // A program that is not there: starting it would say so, and a run that is called off never gets that far.
        string missing = Path.Combine(SignInSamples.NewFolder(), "no-such-program");
        await Assert.ThrowsAnyAsync<Win32Exception>(
            () => BoundedProcess.RunAsync(missing, ["x"], Soon, CancellationToken.None));

        using var calledOff = new CancellationTokenSource();
        calledOff.Cancel();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(
            () => BoundedProcess.RunAsync(missing, ["x"], Soon, calledOff.Token));
    }

    [Fact]
    public void Only_a_deno_installed_with_the_player_or_updated_by_it_is_its_own()
    {
        string app = Path.Combine(Path.GetTempPath(), "okp-app");
        string inApp = Path.Combine(app, "deno.exe"), onPath = Path.Combine(Path.GetTempPath(), "okp-bin", "deno.exe");
        string tool = Path.Combine(app, "yt-dlp.exe");
        var updated = new OkPlayer.Core.Ffi.YouTubeToolPaths("updated-yt-dlp.exe", "updated-deno.exe", Updating: false);
        var onlyTool = new OkPlayer.Core.Ffi.YouTubeToolPaths("updated-yt-dlp.exe", null, Updating: false);

        Assert.Equal(inApp, YouTubeResolver.Toolsets(null, tool, inApp, app)[0].OwnDeno);
        Assert.Null(YouTubeResolver.Toolsets(null, tool, onPath, app)[0].OwnDeno);
        Assert.Equal(onPath, YouTubeResolver.Toolsets(null, tool, onPath, app)[0].Deno); // still used without the sign-in
        Assert.All(YouTubeResolver.Toolsets(updated, tool, onPath, app), set => Assert.Equal("updated-deno.exe", set.OwnDeno));
        Assert.Null(YouTubeResolver.Toolsets(onlyTool, null, onPath, app)[0].OwnDeno);
    }

    [Fact]
    public async Task A_real_process_is_told_to_load_no_plugins()
    {
        if (OperatingSystem.IsWindows())
            return;
        string seen = Path.Combine(SignInSamples.NewFolder(), "seen");
        string tool = Script($$"""
            echo "$YTDLP_NO_PLUGINS $*" > "{{seen}}"
            echo '{{Playable}}'
            """);

        await RealResolver(tool, new FakeSignIn(null), Soon).ResolveAsync(Link(), privateSession: false);

        string line = File.ReadAllText(seen);
        Assert.StartsWith("1 ", line);
        Assert.Contains("--no-plugin-dirs", line);
    }

    [Fact]
    public async Task A_private_session_that_begins_during_the_lookup_counts_at_once()
    {
        // It begins while the lookup without the sign-in still runs: the sign-in is not even looked for.
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        bool isPrivate = false;
        var early = await Assert.ThrowsAsync<YouTubeResolveException>(() => Resolver((_, _, _, _) =>
        {
            isPrivate = true;
            return Refuse(AgeGate);
        }, signIn).ResolveAsync(Link(), () => isPrivate));
        Assert.Equal(YouTubeSignInOffer.PrivateSession, early.Offer);
        Assert.Equal(0, signIn.Asked);

        // It begins while yt-dlp runs with the sign-in: the answer is not used, and nothing is written back.
        var running = new FakeSignIn(SignInSamples.SignedIn());
        isPrivate = false;
        string? seen = null;
        var late = await Assert.ThrowsAsync<YouTubeResolveException>(() => Resolver((_, arguments, _, _) =>
        {
            if (CookiesPath(arguments) is not { } path)
                return Refuse(AgeGate);
            seen = path;
            File.WriteAllText(path, YouTubeCookies.NetscapeText([SignInSamples.Cookie("SAPISID", "rotated")]));
            isPrivate = true;
            return Play();
        }, running).ResolveAsync(Link(), () => isPrivate));
        Assert.Equal(YouTubeErrorKind.SignInRequired, late.Kind);
        Assert.Equal(YouTubeSignInOffer.PrivateSession, late.Offer);
        Assert.Empty(running.Kept);
        Assert.False(File.Exists(seen));

        // The sign-in is withdrawn between the hand-out and the start: yt-dlp does not start with it.
        var withdrawn = new FakeSignIn(SignInSamples.SignedIn()) { Allowed = false };
        int runs = 0;
        var refused = await Assert.ThrowsAsync<YouTubeResolveException>(() => Resolver((_, arguments, _, _) =>
        {
            runs++;
            Assert.Null(CookiesPath(arguments));
            return Refuse(AgeGate);
        }, withdrawn).ResolveAsync(Link(), privateSession: false));
        Assert.Equal(1, runs);
        Assert.Equal(YouTubeSignInOffer.Unavailable, refused.Offer);
        Assert.Empty(withdrawn.FilesLeft());
        Assert.False(Directory.Exists(withdrawn.CookieFolder)); // no cookies file was ever written for it
    }

    [Fact]
    public async Task Withdrawing_the_sign_in_stops_the_run_that_holds_it_and_no_other()
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        var started = new TaskCompletionSource();
        Task<YouTubeVideo> open = Resolver(async (_, arguments, _, token) =>
        {
            if (CookiesPath(arguments) is null)
                return new ToolOutput(1, "", AgeGate);
            started.SetResult();
            await Task.Delay(Timeout.Infinite, token); // as yt-dlp does until it is killed
            throw new InvalidOperationException();
        }, signIn).ResolveAsync(Link(), privateSession: false);
        await started.Task.WaitAsync(Soon);

        signIn.Stop.Cancel(); // a sign-out, or a private session

        var error = await Assert.ThrowsAsync<YouTubeResolveException>(() => open.WaitAsync(Soon));
        Assert.Equal(YouTubeErrorKind.SignInRequired, error.Kind);
        Assert.Equal(YouTubeSignInOffer.Unavailable, error.Offer);
        Assert.Empty(signIn.FilesLeft());
        Assert.Equal(1, signIn.Ended);

        // The run without the sign-in is not given that stop.
        var guest = new FakeSignIn(SignInSamples.SignedIn());
        bool guestCouldBeStopped = true;
        await Resolver((_, _, _, token) =>
        {
            guest.Stop.Cancel();
            guestCouldBeStopped = token.IsCancellationRequested;
            return Play();
        }, guest).ResolveAsync(Link(), privateSession: false);
        Assert.False(guestCouldBeStopped);
    }

    [Theory]
    [InlineData("https://www.youtube.com/watch?v=fixture0001", true)]
    [InlineData("https://youtu.be/fixture0001", true)]
    [InlineData("HTTPS://M.YouTube.com/watch?v=fixture0001", true)]
    [InlineData("https://music.youtube.com/watch?v=fixture0001", true)]
    [InlineData("https://youtube.com/shorts/fixture0001", true)]
    [InlineData("http://youtu.be/fixture0001", false)]
    [InlineData("https://www.youtube-nocookie.com/embed/fixture0001", false)]
    [InlineData("https://other.youtube.com/watch?v=fixture0001", false)]
    [InlineData("https://www.youtube.com:443/watch?v=fixture0001", false)]
    [InlineData("https://www.youtube.com./watch?v=fixture0001", false)]
    public void Only_an_ordinary_secure_link_on_a_playback_host_may_use_the_sign_in(string address, bool expected)
    {
        Assert.Equal(YouTubeLinkKind.Video, YouTubeLink.Classify(address, out YouTubeLink? link));
        Assert.Equal("https://www.youtube.com/watch?v=fixture0001", link!.WatchUrl); // the same video is played
        Assert.Equal(expected, link.AccountVideo);
    }

    [Fact]
    public async Task A_video_that_came_in_by_another_address_stays_without_the_sign_in()
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        var runs = new List<IReadOnlyList<string>>();
        YouTubeResolver resolver = Resolver((_, arguments, _, _) =>
        {
            runs.Add(arguments);
            return CookiesPath(arguments) is null ? Refuse(BotCheck) : Play();
        }, signIn);
        static YouTubeLink Of(string address)
        {
            YouTubeLink.Classify(address, out YouTubeLink? link);
            return link!;
        }

        var embed = await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            resolver.ResolveAsync(Of("https://www.youtube-nocookie.com/embed/fixture0001"), privateSession: false));
        Assert.Equal(YouTubeSignInOffer.Unavailable, embed.Offer);
        Assert.DoesNotContain("Sign in to YouTube in OK Player", embed.Message);

        // The queue, a playlist file and a repeated open name it by its ordinary address afterwards.
        var again = await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            resolver.ResolveAsync(Of("https://www.youtube.com/watch?v=fixture0001"), privateSession: false));
        Assert.Equal(YouTubeSignInOffer.Unavailable, again.Offer);
        Assert.Equal(0, signIn.Asked);
        Assert.All(runs, arguments => Assert.Null(CookiesPath(arguments)));

        // A playlist file tells the resolver what it read before it keeps only the ordinary address.
        string kept = resolver.AccountVideos.Seen(Of("http://youtu.be/fixture0002")).WatchUrl;
        await Assert.ThrowsAsync<YouTubeResolveException>(() => resolver.ResolveAsync(Of(kept), privateSession: false));
        Assert.Equal(0, signIn.Asked);

        // Another video is not affected.
        await resolver.ResolveAsync(Of("https://www.youtube.com/watch?v=fixture0003"), privateSession: false);
        Assert.Equal(1, signIn.Asked);
    }

    [Fact]
    public async Task A_real_process_reads_the_cookies_file_and_it_is_gone_afterwards()
    {
        if (OperatingSystem.IsWindows())
            return; // the stand-in is a shell script
        string seen = Path.Combine(SignInSamples.NewFolder(), "seen");
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        string tool = Script(FindCookies + $$"""
            grep -c "SAPISID-secret" "$cookies" > "{{seen}}"
            echo "$cookies" >> "{{seen}}"
            echo '{{Playable}}'
            """);

        YouTubeVideo video = await RealResolver(tool, signIn, Soon).ResolveAsync(Link(), privateSession: false);

        Assert.Equal("T", video.Title);
        string[] lines = File.ReadAllLines(seen);
        Assert.Equal("1", lines[0]);
        Assert.False(File.Exists(lines[1]));
        Assert.Empty(signIn.FilesLeft());
    }

    [Theory]
    [InlineData("kill -9 $$")] // yt-dlp crashes
    [InlineData("sleep 60")]   // yt-dlp hangs until the deadline
    public async Task A_real_process_that_dies_or_hangs_leaves_no_cookies_file(string ending)
    {
        if (OperatingSystem.IsWindows())
            return;
        string seen = Path.Combine(SignInSamples.NewFolder(), "seen");
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        string tool = Script(FindCookies + $$"""
            echo "$cookies" > "{{seen}}"
            {{ending}}
            """);

        await Assert.ThrowsAsync<YouTubeResolveException>(() =>
            RealResolver(tool, signIn, TimeSpan.FromSeconds(4)).ResolveAsync(Link(), privateSession: false));

        Assert.False(File.Exists(File.ReadAllLines(seen)[0]));
        Assert.Empty(signIn.FilesLeft());
    }

    [Fact]
    public async Task Cancelling_a_real_signed_in_run_leaves_no_cookies_file()
    {
        if (OperatingSystem.IsWindows())
            return;
        string seen = Path.Combine(SignInSamples.NewFolder(), "seen");
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        string tool = Script(FindCookies + $$"""
            echo "$cookies" > "{{seen}}"
            sleep 60
            """);
        using var cancel = new CancellationTokenSource();

        Task<YouTubeVideo> open = RealResolver(tool, signIn, Soon).ResolveAsync(Link(), privateSession: false, cancel.Token);
        for (int waited = 0; !File.Exists(seen) && waited < 200; waited++)
            await Task.Delay(50);
        Assert.True(File.Exists(seen));
        cancel.Cancel();

        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => open);
        Assert.False(File.Exists(File.ReadAllLines(seen)[0]));
        Assert.Empty(signIn.FilesLeft());
    }
}
