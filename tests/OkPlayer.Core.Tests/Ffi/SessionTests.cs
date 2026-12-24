using System.Collections.Concurrent;
using System.Text;
using System.Text.Json;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>A real libmpv session without a window or a sound device.</summary>
[Collection(RealEngine.Name)]
public sealed class SessionTests : IDisposable
{
    private readonly MediaScratch _media = new();

    public void Dispose() => _media.Dispose();

    internal static SessionConfig Config(MediaScratch media, params SessionOption[] options) =>
        new(new SessionApp("OK Player", SessionPlatform.Linux), media.File("data"), media.File("config"),
            media.File("cache"), "no")
        {
            MpvOptions = [new("ao", "null"), new("pause", "yes"), .. options],
        };

    private Session Start() => new(Config(_media, new SessionOption("vo", "null")));

    internal static JsonElement Dispatch(Session session, object command) =>
        session.Dispatch(JsonSerializer.Serialize(new { schema_version = 1, command }));

    private static JsonElement Query(Session session, object query) =>
        session.Query(JsonSerializer.Serialize(new { schema_version = 1, query }));

    private static JsonElement Snapshot(Session session) =>
        Query(session, new { snapshot = new { } }).GetProperty("snapshot").GetProperty("snapshot");

    private static string? Status(Session session) => Snapshot(session).GetProperty("status").GetString();

    internal static void Open(Session session, string path)
    {
        var reply = Dispatch(session, new { open = new { source = new { kind = "local", location = path } } });
        Assert.True(reply.TryGetProperty("accepted", out _), reply.ToString());
        Eventually.True(() => Status(session) == "paused"
            && Snapshot(session).GetProperty("time_pos").ValueKind == JsonValueKind.Number, "the file opens");
    }

    private static string Name(JsonElement value) => Assert.Single(value.EnumerateObject()).Name;

    [LiveMpvFact]
    public void A_file_opens_and_its_events_arrive_after_a_wakeup()
    {
        using var session = Start();
        using var woken = new ManualResetEventSlim();
        session.SetWakeup(woken.Set);
        var film = _media.Film("фильм 🎬.y4m");

        Assert.Equal("no_active_media",
            Dispatch(session, new { toggle_pause = new { } }).GetProperty("rejected").GetProperty("reason").GetString());
        Open(session, film);

        Assert.True(woken.Wait(TimeSpan.FromSeconds(10)));
        Assert.Contains(session.DrainEvents(), batch => Name(batch) == "snapshot_changed");
        var snapshot = Snapshot(session);
        Assert.Equal(film, snapshot.GetProperty("source").GetProperty("location").GetString());
        Assert.Equal(4, snapshot.GetProperty("duration").GetDouble(), 0.2);
    }

    [LiveMpvFact]
    public void Documents_the_session_refuses_get_a_reply()
    {
        using var session = Start();

        foreach (var document in new[] { "", "not json", """{"schema_version":1,"command":{"rewind":{}}}""" })
            Assert.Equal("malformed", session.Dispatch(document).GetProperty("rejected").GetProperty("reason").GetString());
        Assert.Equal("unsupported_schema_version",
            session.Query("""{"schema_version":2,"query":{"snapshot":{}}}""").GetProperty("rejected").GetProperty("reason").GetString());

        Assert.Throws<ArgumentNullException>("command", () => session.Dispatch(null!));
        Assert.Throws<ArgumentException>("command", () => session.Dispatch("{\0}"));
        Assert.Throws<ArgumentException>("query", () => session.Query("\ud800"));
        Assert.Throws<ArgumentException>("key", () => session.PreviewFrame("a\0"));
    }

    [LiveMpvFact]
    public void A_config_the_core_refuses_is_explained()
    {
        var config = Config(_media);

        Assert.Contains("data_dir", Assert.Throws<SessionException>(() => new Session(config with { DataDir = "relative" })).Message);
        Assert.Contains("не-команда", Assert.Throws<SessionException>(
            () => new Session(config with { ShellCommands = ["не-команда"] })).Message);
        Assert.Throws<ArgumentException>("config", () => new Session(config with { DataDir = "/\ud800" }));
        Assert.Throws<ArgumentException>("config",
            () => new Session(config with { App = new SessionApp("a", (SessionPlatform)7) }));
        Assert.Throws<ArgumentNullException>("config", () => new Session(null!));
    }

    [LiveMpvFact]
    public void A_long_refusal_is_cut_between_characters()
    {
        foreach (var padding in new[] { "", "a", "aa", "aaa" })
        {
            var message = Assert.Throws<SessionException>(() => new Session(
                Config(_media) with { ShellCommands = [padding + string.Concat(Enumerable.Repeat("🎬", 3000))] })).Message;
            Assert.EndsWith("🎬", message);
            Assert.InRange(Encoding.UTF8.GetByteCount(message), Session.ErrorCapacity - 4, Session.ErrorCapacity - 1);
        }
    }

    [LiveMpvFact]
    public void A_click_pauses_and_a_double_click_takes_that_back()
    {
        using var session = Start();
        Open(session, _media.Film());

        Assert.False(session.VideoClick(1));
        Eventually.True(() => Status(session) == "playing", "the click plays");
        Assert.True(session.VideoClick(2));
        Eventually.True(() => Status(session) == "paused", "the double click restores the pause");
        Assert.False(session.VideoClick(0));
    }

    [LiveMpvFact]
    public void Subtitles_can_make_room_for_controls()
    {
        using var session = Start();

        Assert.True(session.SetSubtitleClearance(720, 0));
        Assert.True(session.SetSubtitleClearance(720, 90));
        Assert.False(session.SetSubtitleClearance(0, 90));
        Assert.False(session.SetSubtitleClearance(double.NaN, 90));
        Assert.True(session.SetSecondarySubtitleClearance(720, 40));
        Assert.True(session.SetSecondarySubtitleClearance(720, 0));
    }

    [LiveMpvFact]
    public void A_seek_preview_is_a_picture_of_that_moment()
    {
        using var session = Start();
        Open(session, _media.Film());

        string Ready(double fraction)
        {
            var preview = default(JsonElement);
            Eventually.True(() =>
            {
                preview = Query(session, new { seek_preview = new { fraction } })
                    .GetProperty("seek_preview").GetProperty("preview");
                return preview.GetProperty("thumbnail_ready").GetBoolean();
            }, "the preview is decoded");
            return preview.GetProperty("thumbnail_key").GetString()!;
        }

        MediaScratch.AssertRed(MediaScratch.Centre(session.PreviewFrame(Ready(0.2)), Session.PreviewWidth, Session.PreviewHeight));
        MediaScratch.AssertBlue(MediaScratch.Centre(session.PreviewFrame(Ready(0.8)), Session.PreviewWidth, Session.PreviewHeight));
        Assert.Null(session.PreviewFrame("g0:t0"));
    }

    [LiveMpvFact]
    public void Only_the_installed_wakeup_runs_and_none_after_dispose()
    {
        int first = 0, second = 0;
        var session = Start();
        session.SetWakeup(() => Interlocked.Increment(ref first));
        Open(session, _media.Film());
        Eventually.True(() => Volatile.Read(ref first) > 0, "the first wakeup runs");

        session.SetWakeup(() => Interlocked.Increment(ref second));
        var replaced = Volatile.Read(ref first);
        Eventually.True(() => Volatile.Read(ref second) > 0, "the undrained batch wakes the second");
        session.DrainEvents();
        Dispatch(session, new { set_speed = new { speed = 1.5 } });
        Eventually.True(() => Volatile.Read(ref second) > 1, "a new batch wakes it again");

        session.SetWakeup(null);
        session.DrainEvents();
        var removed = Volatile.Read(ref second);
        Dispatch(session, new { set_speed = new { speed = 2.0 } });
        Eventually.True(() => session.DrainEvents().Count > 0, "events go on without a wakeup");

        session.SetWakeup(() => Interlocked.Increment(ref second));
        Dispatch(session, new { set_speed = new { speed = 1.0 } });
        session.Dispose();
        var disposed = Volatile.Read(ref second);
        Thread.Sleep(200);
        Assert.Equal(replaced, Volatile.Read(ref first));
        Assert.InRange(disposed, removed, removed + 1);
        Assert.Equal(disposed, Volatile.Read(ref second));
    }

    [LiveMpvFact]
    public void A_wakeup_may_use_the_session_but_not_dispose_it()
    {
        using var session = Start();
        var seen = new ConcurrentQueue<object>();
        session.SetWakeup(() =>
        {
            foreach (Action refused in new Action[] { () => session.SetWakeup(null), session.Dispose })
                seen.Enqueue(Record.Exception(refused)?.GetType() ?? typeof(void));
            seen.Enqueue(session.DrainEvents().Count);
        });
        Open(session, _media.Film());

        Eventually.True(() => seen.Count >= 3, "the wakeup runs");
        Assert.Equal([typeof(InvalidOperationException), typeof(InvalidOperationException)], seen.Take(2));
        Assert.True((int)seen.ElementAt(2) > 0);
    }

    [LiveMpvFact]
    public async Task Disposing_while_wakeups_drain_neither_hangs_nor_crashes()
    {
        var film = _media.Film();
        for (var i = 0; i < 10; i++)
        {
            var session = Start();
            session.SetWakeup(() => session.DrainEvents());
            Dispatch(session, new { open = new { source = new { kind = "local", location = film } } });
            Thread.Sleep(i * 5);
            await Task.WhenAll(Task.Run(session.Dispose), Task.Run(session.Dispose)).WaitAsync(TimeSpan.FromSeconds(30));
        }
    }

    [LiveMpvFact]
    public void A_disposed_session_refuses_calls()
    {
        var session = Start();
        session.Dispose();
        session.Dispose();

        Action[] calls =
        [
            () => session.Dispatch("{}"), () => session.Query("{}"), () => session.DrainEvents(),
            () => session.SetWakeup(null), () => session.SetWakeup(() => { }), () => session.SetJellyfin(null),
            () => session.VideoClick(1), () => session.SetSubtitleClearance(1, 0),
            () => session.SetSecondarySubtitleClearance(1, 0), () => session.PreviewFrame("a"),
            () => session.CreateRenderer(() => { }),
            () => SubtitleServices.ForYouTube(session, "https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
        ];
        Assert.All(calls, call => Assert.Throws<ObjectDisposedException>(call));
    }

    [LiveMpvFact]
    public void Without_an_opengl_context_there_is_no_renderer()
    {
        using var session = Start();

        for (var i = 0; i < 2; i++)
            Assert.NotEmpty(Assert.Throws<SessionException>(() => session.CreateRenderer(() => { })).Message);
        Assert.Throws<ArgumentNullException>("onUpdate", () => session.CreateRenderer(null!));
        Assert.Equal("idle", Status(session));
    }

    [LiveMpvFact]
    public void A_restored_queue_gets_its_jellyfin_rows_back_with_the_client()
    {
        const string item = "000000000000000000000000000000a1";
        using var server = new LoopbackServer(call => call.Target switch
        {
            "/Users/AuthenticateByName" => HttpAnswer.Json(
                """{"User":{"Id":"00000000000000000000000000000001","Name":"Viewer"},"ServerId":"00000000000000000000000000000002","AccessToken":"token"}"""),
            _ => HttpAnswer.Json(
                $$$"""{"Items":[{"Id":"{{{item}}}","Name":"Полёт","Type":"Movie","MediaSources":[{"Id":"cut-a","Protocol":"File","Container":"mkv","SupportsDirectPlay":true,"Size":1024}]}]}"""),
        });
        var viewing = Directory.CreateDirectory(_media.File("viewing")).FullName;
        var tone = _media.File("tone.wav");
        File.WriteAllBytes(tone, MediaScratch.Tone(2));

        JellyfinClient SignIn(out string profile)
        {
            var client = new JellyfinClient();
            Ask(client, new { action = "login", server = server.Address, username = "Viewer", password = "p" });
            profile = Ask(client, new
            {
                action = "visibility", show_adult = true, private_libraries = Array.Empty<string>(),
                viewing = new { directory = viewing },
            }).GetProperty("playlistProfile").GetString()!;
            return client;
        }

        static JsonElement Ask(JellyfinClient client, object request)
        {
            var reply = client.Request(JsonSerializer.Serialize(request));
            Assert.Null(reply.Error);
            return reply.Body;
        }

        bool SaveQueue()
        {
            using var client = SignIn(out var profile);
            var batch = Ask(client, new
            {
                action = "prepareplaylist",
                sources = new[] { new { kind = "jellyfin", profile, item = Guid.Parse(item), edition = "cut-a" } },
            });
            Ask(client, new { action = "activateplaylist", batch = batch.GetProperty("playlistBatch") });
            using var before = Start();
            var opened = Dispatch(before, new
            {
                playlist = new
                {
                    action = new
                    {
                        open_saved = new
                        {
                            sources = new[]
                            {
                                new { kind = "local", location = tone },
                                new { kind = "url", location = batch.GetProperty("playlistStreams")[0].GetString()! },
                            },
                            index = 0,
                        },
                    },
                },
            });
            Assert.True(opened.TryGetProperty("accepted", out _), opened.ToString());
            Eventually.True(() => Status(before) == "paused"
                && Snapshot(before).GetProperty("time_pos").ValueKind == JsonValueKind.Number, "the queue opens");
            return !Dispatch(before, new { close_for_quit = new { } }).TryGetProperty("rejected", out _);
        }

        // Quitting waits 1.5 s for the disk, then goes on without the queue and says so.
        Eventually.True(SaveQueue, "the queue is saved");

        using var session = Start();
        Assert.Equal("applied", Name(Dispatch(session, new { restore_queue = new { } })));
        string? Row() => Query(session, new { queue_view = new { } }).GetProperty("queue_view").GetProperty("view")
            .GetProperty("rows") is var rows && rows.GetArrayLength() > 1 ? rows[1].GetProperty("title").GetString() : null;
        Eventually.True(() => Status(session) == "paused"
            && Snapshot(session).GetProperty("time_pos").ValueKind == JsonValueKind.Number, "the restored queue opens");
        Assert.Equal("Jellyfin title: needs its sign-in and server", Row());

        var later = SignIn(out _);
        session.SetJellyfin(later);
        Eventually.True(() => Row() == "Полёт", "the client authorizes the row");
        // The session outlives the client.
        later.Dispose();
        session.SetJellyfin(null);
        Assert.Throws<ObjectDisposedException>(() => session.SetJellyfin(later));
        Assert.Equal("paused", Status(session));
    }

    [LiveMpvFact]
    public unsafe void The_library_itself_answers_null_and_bad_utf8()
    {
        using var session = Start();
        using var none = new SessionHandle();
        var pixels = new byte[Session.PreviewWidth * Session.PreviewHeight * 4];
        fixed (byte* bad = new byte[] { 0xFF, 0 }, document = "{}\0"u8, buffer = pixels)
        {
            OwnedUtf8Handle[] replies =
            [
                LiveMpvMethods.okp_session_dispatch(none, document), LiveMpvMethods.okp_session_dispatch(session.Handle, bad),
                LiveMpvMethods.okp_session_query(none, document), LiveMpvMethods.okp_session_query(session.Handle, null),
            ];
            foreach (var reply in replies)
                using (reply)
                    Assert.Contains("invalid_argument", reply.Read());
            using var events = LiveMpvMethods.okp_session_drain_events(none);
            Assert.Equal("""{"schema_version":1,"events":[]}""", events.Read());
            Assert.False(LiveMpvMethods.okp_session_copy_preview_frame(session.Handle, document, buffer, 16));
            Assert.False(LiveMpvMethods.okp_session_copy_preview_frame(none, document, buffer, (nuint)pixels.Length));
            using var refused = LiveMpvMethods.okp_session_new(bad, buffer, 256);
            Assert.True(refused.IsInvalid);
            Assert.Equal("the session config must be non-null UTF-8 text", Session.ErrorText(pixels.AsSpan(0, 256)));
        }
        Assert.False(LiveMpvMethods.okp_session_render_update(0));
        Assert.False(LiveMpvMethods.okp_session_render(0, 1, 1));
        Assert.Equal(0UL, LiveMpvMethods.okp_session_render_report_swap(0));
        LiveMpvMethods.okp_session_render_destroy(0);
        LiveMpvMethods.okp_session_free(0);
    }
}
