using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

public sealed class JellyfinServiceTests : IDisposable
{
    private readonly JellyfinFixture _app = new();
    private FakeJellyfin Core => _app.Core;
    private JellyfinService Service => _app.Service;

    public void Dispose() => _app.Dispose();

    private static readonly JellyfinSavedSession Saved = new(FakeJellyfin.Server, FakeJellyfin.Token);

    private static Task<JellyfinException> Fails(Func<Task> action) => Assert.ThrowsAsync<JellyfinException>(action);

    [Fact]
    public async Task Signing_in_applies_the_policy_lists_libraries_and_saves()
    {
        int changes = 0;
        Service.Changed += () => changes++;

        await Service.SignInAsync($" {FakeJellyfin.Server} ", " Ada ", FakeJellyfin.Password, remember: true);

        Assert.Equal("Ada", Service.User);
        Assert.Equal(["Movies", "Shows"], Service.Libraries.Select(library => library.Title));
        Assert.Equal(["login", "visibility", "credential"], Core.Actions);
        var login = Core.Requests("login")[0];
        Assert.Equal(FakeJellyfin.Server, login.GetProperty("server").GetString());
        Assert.Equal("Ada", login.GetProperty("username").GetString());
        Assert.Equal(FakeJellyfin.Password, login.GetProperty("password").GetString());
        Assert.False(Core.Requests("visibility")[0].GetProperty("private_session").GetBoolean());
        Assert.Equal(Saved, _app.Store.Saved);
        Assert.Null(Service.Notice);
        Assert.Equal(1, changes);
    }

    [Fact]
    public async Task A_sign_in_that_is_not_kept_replaces_the_saved_one()
    {
        _app.Store.Saved = Saved;
        await _app.SignInAsync(remember: false);

        Assert.Null(_app.Store.Saved);
        Assert.Empty(Core.Requests("credential"));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_sign_in_that_cannot_be_saved_still_works(bool coreRefuses)
    {
        if (coreRefuses)
            Core["credential"] = _ => FakeJellyfin.Error("Jellyfin returned an unexpected response.");
        else
            _app.Store.Works = false;
        await _app.SignInAsync();

        Assert.Equal("Ada", Service.User);
        Assert.Equal("Signed in for this session only. The sign-in could not be saved.", Service.Notice);
    }

    [Theory]
    [InlineData("", "Ada", "Enter the address")]
    [InlineData("https://a", "  ", "Enter your Jellyfin username")]
    [InlineData("http://media.example.org", "Ada", "Use an https:// address")]
    [InlineData("HTTP://192.0.2.1:8096", "Ada", "Use an https:// address")]
    public async Task Input_that_cannot_work_never_reaches_the_core(string server, string user, string message)
    {
        var error = await Fails(() => Service.SignInAsync(server, user, FakeJellyfin.Password, true));

        Assert.Equal(JellyfinFailureKind.InvalidInput, error.Kind);
        Assert.StartsWith(message, error.Message);
        Assert.Equal(0, Core.Opened);
    }

    [Theory]
    [InlineData("http://localhost:8096")]
    [InlineData("http://127.0.0.1:8096")]
    [InlineData("media.example.org")]
    public async Task Other_addresses_are_for_the_core_to_judge(string server)
    {
        await Service.SignInAsync(server, "Ada", "p", false);
        Assert.Equal(server, Core.Requests("login")[0].GetProperty("server").GetString());
    }

    [Theory]
    [InlineData("Jellyfin rejected this sign-in. Check your credentials.")]
    [InlineData("Could not reach Jellyfin. Check the address, connection and TLS certificate.")]
    [InlineData("Use HTTPS.")]
    public async Task A_refused_sign_in_shows_the_message_of_the_core(string message)
    {
        Core["login"] = _ => FakeJellyfin.Error(message);

        var error = await Fails(() => _app.SignInAsync());

        Assert.Equal((JellyfinFailureKind.Failed, message), (error.Kind, error.Message));
        Assert.Null(Service.User);
        await Service.Retiring;
        Assert.Empty(Core.Requests("logout")); // the server does not know this session
        Assert.Equal(1, Core.Closed);
        Core["login"] = _ => """{"user":"Ada"}""";
        await _app.SignInAsync(); // and it can be tried again
        Assert.Equal("Ada", Service.User);
    }

    [Fact]
    public async Task A_sign_in_without_a_policy_is_ended_on_the_server()
    {
        Core["visibility"] = _ => FakeJellyfin.Error("Jellyfin returned an unexpected response.");

        await Fails(() => _app.SignInAsync());
        await Service.Retiring;

        Assert.Null(Service.User);
        Assert.Single(Core.Requests("logout"));
        Assert.Null(_app.Store.Saved);
    }

    [Fact]
    public async Task The_saved_sign_in_is_restored()
    {
        Assert.False(await Service.RestoreAsync());
        _app.Store.Saved = Saved;

        Assert.True(await Service.RestoreAsync());

        Assert.Equal("Ada", Service.User);
        Assert.Equal(["restore", "visibility"], Core.Actions);
        Assert.Equal(FakeJellyfin.Token, Core.Requests("restore")[0].GetProperty("credential").GetString());
        Assert.False(await Service.RestoreAsync()); // already signed in
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public Task Whoever_asks_for_the_saved_sign_in_while_it_is_on_its_way_gets_its_outcome(bool works) => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        _app.Store.Saved = Saved;
        Core["restore"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return works ? """{"user":"Ada"}""" : FakeJellyfin.Error("No.");
        };

        var asked = new[] { Service.RestoreAsync(), Service.RestoreAsync() };
        release.Set();
        foreach (var one in asked)
        {
            if (works)
                Assert.True(await one);
            else
                Assert.StartsWith("No.", (await Fails(() => one)).Message);
        }
        Assert.Single(Core.Requests("restore"));

        // The next one asks anew.
        Core["restore"] = _ => """{"user":"Ada"}""";
        Assert.Equal(!works, await Service.RestoreAsync());
    });

    [Theory]
    [InlineData("", JellyfinFailureKind.Failed)]
    [InlineData(""","serverChanged":true""", JellyfinFailureKind.ServerChanged)]
    public async Task A_failed_restore_keeps_the_saved_sign_in(string more, JellyfinFailureKind kind)
    {
        _app.Store.Saved = Saved;
        Core["restore"] = _ => FakeJellyfin.Error("No.", more: more);

        var error = await Fails(Service.RestoreAsync);

        Assert.Equal((kind, "No. Your sign-in is still saved."), (error.Kind, error.Message));
        Assert.Equal(Saved, _app.Store.Saved);
    }

    [Fact]
    public async Task A_restore_that_fails_at_the_policy_does_not_end_the_sign_in_on_the_server()
    {
        _app.Store.Saved = Saved;
        Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");

        await Fails(Service.RestoreAsync);
        await Service.Retiring;

        Assert.Empty(Core.Requests("logout"));
        Assert.Equal(Saved, _app.Store.Saved);
    }

    [Fact]
    public async Task An_expired_saved_sign_in_is_forgotten()
    {
        _app.Store.Saved = Saved;
        Core["restore"] = _ => FakeJellyfin.Error("Sign in to Jellyfin again.", expired: true);

        var error = await Fails(Service.RestoreAsync);

        Assert.Equal(JellyfinFailureKind.Expired, error.Kind);
        Assert.StartsWith("Your saved Jellyfin sign-in has expired.", error.Message);
        Assert.Null(_app.Store.Saved);
    }

    [Fact]
    public async Task A_token_revoked_while_browsing_signs_out()
    {
        await _app.SignInAsync();
        Core["recent"] = _ => FakeJellyfin.Error("Sign in to Jellyfin again.", expired: true);
        bool changed = false;
        Service.Changed += () => changed = true;

        var error = await Fails(Service.RecentAsync);

        Assert.Equal(JellyfinFailureKind.Expired, error.Kind);
        Assert.True(changed);
        Assert.Null(Service.User);
        Assert.Empty(Service.Libraries);
        Assert.Null(_app.Store.Saved);
        Assert.NotNull(Service.Notice); // the page that asked is gone, so the reason stays here
        Assert.Equal(JellyfinFailureKind.Expired, (await Fails(Service.RecentAsync)).Kind);
    }

    [Fact]
    public async Task Signing_out_forgets_here_and_on_the_server()
    {
        await _app.SignInAsync();

        await Service.SignOutAsync();

        Assert.Null(Service.User);
        Assert.Null(_app.Store.Saved);
        await Service.Retiring;
        Assert.Single(Core.Requests("logout"));
        Assert.Equal(1, Core.Closed);
    }

    [Theory]
    [InlineData(FakeJellyfin.Stream)]
    [InlineData("okpjellyfin://song/Music.audio")]
    public async Task Signing_out_closes_open_jellyfin_media(string stream)
    {
        await _app.SignInAsync();
        Service.CurrentMedia = () => stream;
        int closes = 0;
        Service.ClosePlayback += () => closes++;

        await Service.SignOutAsync();

        Assert.Equal(1, closes);
    }

    [Fact]
    public async Task Signing_out_leaves_a_local_file_and_its_queue_open()
    {
        await _app.SignInAsync();
        Service.CurrentMedia = () => "C:/Media/Film.mkv";
        Service.ClosePlayback += () => Assert.Fail("Closing playback would unload the local file and its queue.");

        await Service.SignOutAsync();
    }

    [Fact]
    public async Task Signing_out_works_without_the_server_but_reports_a_file_left_behind()
    {
        await _app.SignInAsync();
        Core["logout"] = _ => throw new IOException(FakeJellyfin.Token);
        _app.Store.Works = false;

        var error = await Fails(Service.SignOutAsync);
        await Service.Retiring;

        Assert.Contains("could not be deleted", error.Message);
        Assert.Null(Service.User);
        Assert.Equal(1, Core.Closed);
        Assert.DoesNotContain(_app.Log, line => line.Contains(FakeJellyfin.Token));
    }

    [Fact]
    public async Task A_reply_that_arrives_after_sign_out_is_dropped()
    {
        await _app.SignInAsync();
        using var arrived = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        Core["recent"] = _ =>
        {
            arrived.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return FakeJellyfin.Items();
        };
        var recent = Service.RecentAsync();
        Assert.True(arrived.Wait(TimeSpan.FromSeconds(10)));

        await Service.SignOutAsync().WaitAsync(TimeSpan.FromSeconds(5)); // does not wait for the server
        Assert.Null(Service.User);
        release.Set();

        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => recent);
        await Service.Retiring;
        Assert.Equal("logout", Core.Actions[^1]); // after the request that was running
    }

    [Fact]
    public async Task Requests_of_one_session_wait_for_each_other()
    {
        await _app.SignInAsync();
        int running = 0, most = 0;
        Core["recent"] = _ =>
        {
            most = Math.Max(most, Interlocked.Increment(ref running));
            Thread.Sleep(20);
            Interlocked.Decrement(ref running);
            return FakeJellyfin.Items();
        };
        await Task.WhenAll(Enumerable.Range(0, 5).Select(_ => Service.RecentAsync()));
        Assert.Equal(1, most);
    }

    [Fact]
    public async Task A_private_session_neither_reads_nor_changes_the_saved_sign_in()
    {
        _app.Store.Saved = Saved;
        _app.Private = true;

        Assert.False(await Service.RestoreAsync());
        Assert.Equal(0, _app.Store.Loads);
        await _app.SignInAsync(remember: true);

        Assert.True(Core.Requests("visibility")[0].GetProperty("private_session").GetBoolean());
        Assert.Empty(Core.Requests("credential"));
        await Service.SignOutAsync();
        Assert.Equal(Saved, _app.Store.Saved);
    }

    [Fact]
    public async Task Switching_the_private_session_applies_the_policy_before_anything_else()
    {
        await _app.SignInAsync();
        _app.Private = true;

        await Assert.ThrowsAnyAsync<OperationCanceledException>(Service.RecentAsync);

        Assert.Empty(Core.Requests("recent"));
        Assert.True(Core.Requests("visibility")[^1].GetProperty("private_session").GetBoolean());
        await Service.RecentAsync();
        _app.Private = false;
        await Service.PrivateChangedAsync();
        Assert.False(Core.Requests("visibility")[^1].GetProperty("private_session").GetBoolean());
        int asked = Core.Actions.Count;
        await Service.PrivateChangedAsync(); // nothing changed
        Assert.Equal(asked, Core.Actions.Count);
        Assert.Equal(Saved, _app.Store.Saved);
    }

    [Fact]
    public async Task A_private_session_switched_on_during_the_policy_request_is_applied()
    {
        string libraries = """{"libraries":[]}""";
        Core["visibility"] = _ => { _app.Private = true; return libraries; };

        await _app.SignInAsync();

        Assert.Equal([false, true], Core.Requests("visibility").Select(r => r.GetProperty("private_session").GetBoolean()));
        Assert.Null(_app.Store.Saved);
    }

    /// <summary>The server is away, or the account is outside of the hours it is allowed (#1673).</summary>
    [Theory]
    [InlineData(true, true)]
    [InlineData(false, true)]
    [InlineData(false, false)]
    public Task A_server_that_does_not_answer_for_the_policy_ends_no_account(bool goPrivate, bool saved) => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync(remember: saved);
        Assert.NotNull((await Service.PlayAsync(new JellyfinVideo("a1", "Half seen", "Movie"))).Playback); // it plays
        var works = Core["visibility"];
        int changes = 0;
        Service.Changed += () => changes++;
        _app.Private = goPrivate;
        Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");

        var error = await Fails(goPrivate ? Service.PrivateChangedAsync : Service.RefreshAsync);
        await Service.Retiring;

        Assert.Equal((JellyfinFailureKind.Failed, "Unreachable."), (error.Kind, error.Message));
        Assert.Equal(("Ada", true, 1), (Service.User, Service.AwaitsServer, changes));
        Assert.Empty(Service.Libraries); // some of them may be what the new policy hides
        Assert.Equal("Unreachable. You are still signed in.", Service.Notice);
        Assert.Equal(saved ? Saved : null, _app.Store.Saved);
        Assert.Empty(Core.Requests("logout")); // which would end the film
        Assert.Equal(0, Core.Closed);

        // The next request asks the server first, and nothing is listed under no policy.
        Assert.Equal("Unreachable.", (await Fails(Service.RecentAsync)).Message);
        Assert.Empty(Core.Requests("recent"));
        Assert.Equal(1, changes);

        Core["visibility"] = works;
        await Assert.ThrowsAnyAsync<OperationCanceledException>(Service.RecentAsync);
        Assert.Equal((2, false, null), (changes, Service.AwaitsServer, Service.Notice));
        Assert.Equal(["Movies", "Shows"], Service.Libraries.Select(library => library.Title));
        Assert.Equal(goPrivate, Core.Requests("visibility")[^1].GetProperty("private_session").GetBoolean());
        await Service.RecentAsync();
        Assert.Single(Core.Requests("recent"));
    });

    [Fact]
    public Task Whoever_hears_that_the_server_does_not_answer_asks_it_nothing_and_later_all_ask_once() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        List<string> heard = [];
        Task? asking = null;
        Service.Changed += () =>
        {
            if (Service.AwaitsServer)
                asking = Fails(Service.ContinueWatchingAsync).ContinueWith(fails => heard.Add(fails.Result.Message));
        };
        var works = Core["visibility"];
        Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");
        int before = Core.Requests("visibility").Count;

        await Fails(Service.RefreshAsync);
        await asking!;

        Assert.Equal(["Unreachable."], heard);
        Assert.Equal(before + 1, Core.Requests("visibility").Count);

        using var release = new ManualResetEventSlim(); // all three ask before the answer
        Core["visibility"] = request =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return works(request);
        };
        Task[] three = [Service.RecentAsync(), Service.ContinueWatchingAsync(), Service.SearchAsync("Fog")];
        release.Set();
        foreach (Task one in three)
            await Assert.ThrowsAnyAsync<OperationCanceledException>(() => one);
        Assert.Equal(before + 2, Core.Requests("visibility").Count);
    });

    [Fact]
    public async Task A_sign_in_that_is_over_ends_the_account_also_when_the_policy_finds_that_out()
    {
        await _app.SignInAsync();
        Core["visibility"] = _ => FakeJellyfin.Error("Sign in to Jellyfin again.", expired: true);

        Assert.Equal(JellyfinFailureKind.Expired, (await Fails(Service.RefreshAsync)).Kind);

        Assert.Null(Service.User);
        Assert.False(Service.AwaitsServer);
        Assert.Null(_app.Store.Saved);
    }

    [Fact]
    public async Task A_core_that_is_gone_ends_the_account()
    {
        await _app.SignInAsync();
        Core["visibility"] = _ => throw new OkpCoreException(OkpCoreFailure.LibraryMissing, "x");

        Assert.Equal(JellyfinFailureKind.CoreUnavailable, (await Fails(Service.RefreshAsync)).Kind);

        Assert.Null(Service.User);
        Assert.Equal(Saved, _app.Store.Saved);
    }

    /// <summary>The private session was switched, and whoever asks before the answer sends no policy of their own.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public Task A_policy_on_its_way_is_the_one_for_all(bool refresh) => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        var works = Core["visibility"];
        Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");
        await Fails(Service.RefreshAsync);
        using var release = new ManualResetEventSlim();
        Core["visibility"] = request =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return works(request);
        };
        int before = Core.Requests("visibility").Count, changes = 0;
        Service.Changed += () => changes++;
        _app.Private = !refresh;

        Task sent = refresh ? Service.RefreshAsync() : Service.PrivateChangedAsync();
        Task[] others = [Service.RecentAsync(), Service.AskServerAsync(), Service.RefreshAsync()];
        release.Set();
        await sent;
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => others[0]);
        await Task.WhenAll(others[1..]);

        Assert.Equal((before + 1, 1), (Core.Requests("visibility").Count, changes));
    });

    /// <summary>The server of the account that was left still has not answered.</summary>
    [Fact]
    public Task Another_account_asks_its_own_server() => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        var works = Core["visibility"];
        Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");
        await Fails(Service.RefreshAsync);
        using var release = new ManualResetEventSlim();
        using var arrived = new ManualResetEventSlim();
        Core["visibility"] = _ =>
        {
            arrived.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return FakeJellyfin.Error("Too late.");
        };
        Task old = Service.AskServerAsync();
        Assert.True(arrived.Wait(TimeSpan.FromSeconds(10)));
        Core["visibility"] = works;
        await Service.SignOutAsync();
        await _app.SignInAsync();
        Core["visibility"] = _ => FakeJellyfin.Error("The new one is away.");
        await Fails(Service.RefreshAsync);

        Assert.Equal("The new one is away.", (await Fails(Service.AskServerAsync)).Message);
        Core["visibility"] = works;
        Task again = Service.AskServerAsync();
        release.Set();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => old);
        await again;
        Assert.False(Service.AwaitsServer);
    });

    [Fact]
    public async Task Another_account_does_not_wait_for_the_server_of_the_one_before()
    {
        await _app.SignInAsync();
        var works = Core["visibility"];
        Core["visibility"] = _ => FakeJellyfin.Error("Unreachable.");
        await Fails(Service.RefreshAsync);
        Core["visibility"] = works;

        await Service.SignOutAsync();
        Assert.False(Service.AwaitsServer);
        await _app.SignInAsync();

        Assert.False(Service.AwaitsServer);
        await Service.RecentAsync();
    }

    [Fact]
    public async Task Play_hands_over_the_stream_and_the_position()
    {
        await _app.SignInAsync();
        var video = new JellyfinVideo("a1", "Half seen", "Movie", Position: 600);

        var result = await Service.PlayAsync(video);
        Assert.Equal(new JellyfinPlayback(FakeJellyfin.Stream, "Half seen", 600) { Video = video }, result.Playback);
        Assert.Empty(result.Versions);

        Core["play"] = request => request.TryGetProperty("version", out _)
            ? $$"""{"stream":"{{FakeJellyfin.Stream}}","canResume":false}"""
            : """{"versions":[{"id":"v1","label":"MKV · 2160p"},{"id":"v2","label":"MP4 · 1080p"}]}""";
        result = await Service.PlayAsync(video);
        Assert.Null(result.Playback);
        Assert.Equal([new("v1", "MKV · 2160p"), new("v2", "MP4 · 1080p")], result.Versions);
        result = await Service.PlayAsync(video, "v2");
        Assert.Equal("v2", Core.Requests("play")[^1].GetProperty("version").GetString());
        Assert.Equal("v2", result.Playback!.Version);
        Assert.Equal(0, result.Playback.Start); // the position may belong to another edition
    }

    /// <summary>A window thread whose work waits until the test lets it run.</summary>
    private sealed class Held : SynchronizationContext
    {
        private readonly List<(SendOrPostCallback Work, object? State)> _posts = [];

        public override void Post(SendOrPostCallback d, object? state)
        {
            lock (_posts)
                _posts.Add((d, state));
        }

        /// <summary>Wait for the next piece of work, and take it.</summary>
        public Action Take()
        {
            (SendOrPostCallback Work, object? State) post = default;
            Assert.True(SpinWait.SpinUntil(() =>
            {
                lock (_posts)
                {
                    if (_posts.Count == 0)
                        return false;
                    post = _posts[0];
                    _posts.RemoveAt(0);
                    return true;
                }
            }, TimeSpan.FromSeconds(10)));
            return () => post.Work(post.State);
        }
    }

    [Fact]
    public async Task A_film_whose_answer_is_overtaken_by_another_policy_does_not_open()
    {
        await _app.SignInAsync();
        using var release = new ManualResetEventSlim(); // an answer that is there at once does not come through the window
        Core["play"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return $$"""{"stream":"{{FakeJellyfin.Stream}}","canResume":true}""";
        };
        var (before, window) = (SynchronizationContext.Current, new Held());
        SynchronizationContext.SetSynchronizationContext(window);
        Task<JellyfinPlayResult> play;
        try
        {
            play = Service.PlayAsync(new JellyfinVideo("a1", "Half seen", "Movie"));
            release.Set();
            Action answer = window.Take();
            for (Task policy = Service.RefreshAsync(); !policy.IsCompleted;)
                window.Take()();
            answer();
            while (!play.IsCompleted)
                window.Take()();
        }
        finally
        {
            SynchronizationContext.SetSynchronizationContext(before);
        }
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => play);
        Assert.NotNull((await Service.PlayAsync(new JellyfinVideo("a1", "Half seen", "Movie"))).Playback);
    }

    /// <summary>Its location is dead by then, and opening it would end what plays or waits.</summary>
    [Theory]
    [InlineData(true, false)]
    [InlineData(false, false)]
    [InlineData(true, true)] // the new policy is there before the player looks at the answer
    public Task A_film_chosen_before_another_policy_does_not_open(bool goPrivate, bool applied) => Ui.RunAsync(async () =>
    {
        await _app.SignInAsync();
        using var arrived = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        Core["play"] = _ =>
        {
            arrived.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return $$"""{"stream":"{{FakeJellyfin.Stream}}","canResume":true}""";
        };
        var video = new JellyfinVideo("a1", "Half seen", "Movie", Position: 600);
        var play = Service.PlayAsync(video);
        Assert.True(arrived.Wait(TimeSpan.FromSeconds(10)));
        _app.Private = goPrivate;
        var policy = goPrivate ? Service.PrivateChangedAsync() : Service.RefreshAsync();
        release.Set();
        if (applied)
            await policy;
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => play);
        await policy;
        Assert.NotNull((await Service.PlayAsync(video)).Playback); // chosen again, it opens
    });

    [Theory]
    [InlineData("""{}""")]
    [InlineData("""{"stream":"https://media-SECRET-4.example.org/Videos/1?api_key=token-SECRET-2"}""")]
    public async Task A_stream_that_is_not_from_the_core_is_not_played(string reply)
    {
        await _app.SignInAsync();
        Core["play"] = _ => reply;

        var error = await Fails(() => Service.PlayAsync(new JellyfinVideo("a", "Film", "Movie")));
        Assert.All(FakeJellyfin.Secrets, secret => Assert.DoesNotContain(secret, error.ToString()));
    }

    [Theory]
    [InlineData(OkpCoreFailure.LibraryMissing, "is missing")]
    [InlineData(OkpCoreFailure.AbiMismatch, "does not work here")]
    [InlineData(OkpCoreFailure.LoadFailed, "does not work here")]
    public async Task A_missing_core_is_explained(OkpCoreFailure failure, string message)
    {
        Assert.Null(Service.CoreProblem());
        Core.CoreFailure = new OkpCoreException(failure, "internal text");

        Assert.Contains(message, Service.CoreProblem());
        var error = await Fails(() => _app.SignInAsync());

        Assert.Equal(JellyfinFailureKind.CoreUnavailable, error.Kind);
        Assert.Contains(OkpCore.LibraryFileName, error.Message);
        Assert.Contains("Reinstall OK Player", error.Message);
        Assert.Null(Service.User);
    }

    /// <summary>This test project does not carry the native library, like an incomplete installation.</summary>
    [Fact]
    public void The_real_transport_without_the_library_is_explained_too()
    {
        Assert.False(File.Exists(Path.Combine(AppContext.BaseDirectory, OkpCore.LibraryFileName)));
        using var service = new JellyfinService(() => new CoreJellyfinTransport(), new MemoryStore(), () => false, _ => { });
        Assert.Contains("is missing", service.CoreProblem());
    }

    [Fact]
    public async Task No_log_line_or_exception_holds_a_secret()
    {
        var errors = new List<Exception>();
        async Task Try(Func<Task> action)
        {
            try { await action(); }
            catch (Exception e) { errors.Add(e); }
        }

        Core["login"] = _ => throw new InvalidOperationException($"{FakeJellyfin.Password} {FakeJellyfin.Server}");
        await Try(() => _app.SignInAsync());
        Core["login"] = _ => throw new OkpCoreException(OkpCoreFailure.InvalidResponse, FakeJellyfin.Token);
        await Try(() => _app.SignInAsync());
        Core["login"] = _ => $$$"""{"user":{"token":"{{{FakeJellyfin.Token}}}"}}""";
        await Try(() => _app.SignInAsync());
        Core["login"] = _ => """{"user":"Ada"}""";
        await _app.SignInAsync();
        Core["play"] = _ => $$"""{"stream":["{{FakeJellyfin.Stream}}"]}""";
        await Try(() => Service.PlayAsync(new JellyfinVideo("a", "Film", "Movie")));
        await Service.SignOutAsync();
        _app.Store.Saved = Saved;
        Core["restore"] = _ => throw new IOException(FakeJellyfin.Token);
        await Try(Service.RestoreAsync);
        await Service.Retiring;

        Assert.Equal(5, errors.Count);
        Assert.All(errors, error => Assert.IsType<JellyfinException>(error));
        Assert.NotEmpty(_app.Log);
        string all = string.Join('\n', errors.Select(error => error.ToString()).Concat(_app.Log));
        Assert.All(FakeJellyfin.Secrets, secret => Assert.DoesNotContain(secret, all));
        Assert.DoesNotContain("Ada", all);
    }

    [Fact]
    public async Task Closing_the_app_keeps_the_sign_in()
    {
        await _app.SignInAsync();
        Service.Dispose();
        Assert.Equal(1, Core.Closed);
        Assert.Empty(Core.Requests("logout"));
        Assert.Equal(Saved, _app.Store.Saved);
    }
}
