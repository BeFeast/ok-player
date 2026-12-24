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
        IReadOnlyList<YouTubeCookie> merged = YouTubeCookies.Merge(before, rotated);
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
        public byte[] Protect(byte[] data) => [0xF1, .. data.Select(b => (byte)~b)];

        public byte[] Unprotect(byte[] data) => data is [0xF1, .. var rest]
            ? [.. rest.Select(b => (byte)~b)] : throw new CryptographicException();
    }

    private readonly string _folder = SignInSamples.NewFolder();
    private long _now = SignInSamples.Now;

    private YouTubeAccount Open() => new(_folder, new Flip(), () => _now);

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
        Assert.Equal([Saved], Directory.GetFiles(_folder)); // no staging file stays
        Assert.Equal(["SAPISID", "LOGIN_INFO", "SID"], Open().Cookies()!.Select(c => c.Name));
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
        Assert.Null(account.Cookies());
        _now = SignInSamples.Now;
        Assert.NotNull(account.Cookies());

        File.WriteAllBytes(Saved, [1, 2, 3]); // not made by this user's protector
        Assert.Null(account.Cookies());
        Assert.False(account.SignedIn);
    }

    [Fact]
    public void Rotated_cookies_replace_the_saved_ones()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));

        account.Rotated([SignInSamples.Cookie("SAPISID", "rotated"), SignInSamples.Cookie("NEW")]);

        IReadOnlyList<YouTubeCookie> cookies = Open().Cookies()!;
        Assert.Equal(["SAPISID", "LOGIN_INFO", "SID", "NEW"], cookies.Select(c => c.Name));
        Assert.Equal("rotated", cookies[0].Value);
    }

    [Fact]
    public void Signing_out_removes_the_cookies_the_profile_and_what_a_lookup_left()
    {
        YouTubeAccount account = Open();
        Assert.True(account.Save(SignInSamples.SignedIn()));
        Directory.CreateDirectory(Path.Combine(account.ProfileFolder, "EBWebView", "Default"));
        File.WriteAllText(Path.Combine(account.ProfileFolder, "EBWebView", "Default", "Cookies"), "profile");
        Directory.CreateDirectory(account.CookieFolder);
        string left = Path.Combine(account.CookieFolder, YouTubeCookieFile.Prefix + "left.txt");
        File.WriteAllText(left, "left");
        int changed = 0;
        account.Changed += () => changed++;

        Assert.True(account.SignOut());

        Assert.Equal(1, changed);
        Assert.False(File.Exists(Saved));
        Assert.False(Directory.Exists(account.ProfileFolder));
        Assert.False(File.Exists(left));
        Assert.False(account.SignedIn);
        // A lookup that was still running when the viewer signed out must not sign them in again.
        account.Rotated([SignInSamples.Cookie("SAPISID", "rotated")]);
        Assert.False(File.Exists(Saved));
        Assert.True(account.SignOut()); // nothing left is fine
    }

    [Fact]
    public void Starting_removes_what_a_player_that_ended_too_early_left()
    {
        string cookies = Path.Combine(_folder, "youtube-cookies");
        Directory.CreateDirectory(cookies);
        string left = Path.Combine(cookies, YouTubeCookieFile.Prefix + "left.txt");
        File.WriteAllText(left, "left");
        string profile = Path.Combine(_folder, "youtube-signin-profile");
        Directory.CreateDirectory(Path.Combine(profile, "EBWebView"));
        File.WriteAllText(Path.Combine(profile, "EBWebView", "Cookies"), "profile");

        YouTubeAccount account = Open();

        Assert.Equal(cookies, account.CookieFolder);
        Assert.False(File.Exists(left)); // it ended in the middle of a lookup
        Assert.Equal(profile, account.ProfileFolder);
        Assert.False(Directory.Exists(profile)); // it ended before the sign-in window's browser let go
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
    [InlineData("http://accounts.google.com/", YouTubeSignInRoute.Browser)] // not secure: not the sign-in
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
        public List<IReadOnlyList<YouTubeCookie>> Kept { get; } = new();
        public string CookieFolder { get; } = Path.Combine(SignInSamples.NewFolder(), "cookies");

        public IReadOnlyList<YouTubeCookie>? Cookies()
        {
            Asked++;
            return cookies;
        }

        public void Rotated(IReadOnlyList<YouTubeCookie> changed) => Kept.Add(changed);

        public string[] FilesLeft() => Directory.Exists(CookieFolder) ? Directory.GetFiles(CookieFolder) : [];
    }

    private static YouTubeLink Link()
    {
        YouTubeLink.Classify("https://youtu.be/dQw4w9WgXcQ", out var link);
        return link!;
    }

    private static YouTubeResolver Resolver(YouTubeResolver.ToolRunner run, IYouTubeSignIn? signIn, bool own = true)
        => new(() => [new YouTubeToolset("yt-dlp.exe", "deno.exe", own)], run, Soon, null, signIn);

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

    public static TheoryData<string> Endings => new() { "crash", "timeout", "cancel", "blocked", "too much", "other verdict" };

    [Theory]
    [MemberData(nameof(Endings))]
    public async Task The_cookies_file_is_gone_however_the_signed_in_run_ends(string ending)
    {
        var signIn = new FakeSignIn(SignInSamples.SignedIn());
        string? seen = null;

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
                "cancel" => throw new OperationCanceledException(),
                "blocked" => throw new Win32Exception(5, path + " SAPISID-secret"),
                "too much" => throw new InvalidDataException(),
                _ => Refuse("ERROR: [youtube] x: Video unavailable"),
            };
        }, signIn).ResolveAsync(Link(), privateSession: false));

        Assert.NotNull(seen);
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

    private static string Script(string body)
    {
        string path = Path.Combine(SignInSamples.NewFolder(), "yt-dlp");
        File.WriteAllText(path, "#!/bin/sh\n" + body.ReplaceLineEndings("\n"));
        File.SetUnixFileMode(path, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);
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
