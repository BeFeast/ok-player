using System.Text;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Feedback through the real library, sent to a server on this computer and never to the public
/// tracker.</summary>
public sealed class FeedbackOutboxTests : IDisposable
{
    private const string Receipt =
        """{"issue_number":42,"issue_url":"https://git.oklabs.uk/BeFeast/ok-player/issues/42"}""";

    private static readonly byte[] Png = [0x89, (byte)'P', (byte)'N', (byte)'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];

    private readonly string _profile = Directory.CreateTempSubdirectory("okp-feedback-").FullName;
    private readonly LoopbackServer _server;
    private HttpAnswer _answer = HttpAnswer.Json(Receipt, 201);

    public FeedbackOutboxTests() => _server = new LoopbackServer(_ => _answer);

    public void Dispose()
    {
        _server.Dispose();
        Directory.Delete(_profile, recursive: true);
    }

    private FeedbackOutbox Outbox => new(_profile, _server.Port);

    private static FeedbackReport Report(string text = "Звук пропал 🎬") => new(
        text, FeedbackKind.Feature, "Ada",
        new FeedbackMetadata("1.2.3", "77", "abc", "Windows", "11", "x64", "beta"),
        new FeedbackDiagnostics(FeedbackPlayback.Buffering, true, 1920, 1080), Png);

    [Fact]
    public void A_delivered_report_gives_a_receipt_and_leaves_nothing_pending()
    {
        Assert.Equal(new FeedbackReceipt(42, "https://git.oklabs.uk/BeFeast/ok-player/issues/42"),
            Outbox.Submit(Report()));

        var call = Assert.Single(_server.Calls);
        Assert.Equal("POST /api/feedback/ok-player", $"{call.Method} {call.Target}");
        var body = Encoding.UTF8.GetString(call.Body);
        Assert.Contains("name=\"text\"\r\n\r\nЗвук пропал 🎬\r\n", body);
        Assert.Contains("name=\"kind\"\r\n\r\nfr\r\n", body);
        Assert.Contains(
            """{"version":"1.2.3","build":"77","source":"abc","os":"Windows","os_version":"11","arch":"x64","channel":"beta"}""",
            body);
        Assert.Contains("\"playback\": \"buffering\"", body);
        Assert.True(call.Body.AsSpan().IndexOf(Png) > 0);

        var form = Outbox.Form();
        Assert.Null(form.Draft);
        Assert.Equal("Ada", form.ReporterName);
        Assert.Contains("public", form.Privacy);
    }

    [Fact]
    public void An_undelivered_report_is_kept_whole_and_can_be_retried()
    {
        _answer = HttpAnswer.Json("", 503);
        var failure = Assert.Throws<FeedbackException>(() => Outbox.Submit(Report()));
        Assert.NotNull(failure.RetryToken);
        Assert.Contains("temporarily unavailable", failure.Message);

        var draft = Outbox.Form().Draft;
        Assert.NotNull(draft);
        Assert.Equal(failure.RetryToken, draft.Token);
        Assert.Equal(failure.Message, draft.Message);
        Assert.Equal(Png, draft.Report.Screenshot);
        Assert.Equal(Report() with { Screenshot = null }, draft.Report with { Screenshot = null });

        // Without the token it could be a second copy of the same report.
        Assert.Null(Assert.Throws<FeedbackException>(() => Outbox.Submit(Report())).RetryToken);

        _answer = HttpAnswer.Json(Receipt, 201);
        Assert.Equal(42UL, Outbox.Submit(draft.Report, draft.Token).IssueNumber);
        Assert.Null(Outbox.Form().Draft);
    }

    [Fact]
    public void The_send_button_says_when_the_next_attempt_is_a_new_report()
    {
        Assert.Equal("Send", Outbox.Form().SendLabel);
        _answer = HttpAnswer.Json("", 503);
        var failure = Assert.Throws<FeedbackException>(() => Outbox.Submit(Report()));
        Assert.Equal(("Retry", "Retry"), (failure.SendLabel, Outbox.Form().SendLabel));

        _answer = HttpAnswer.Json("", 409);
        failure = Assert.Throws<FeedbackException>(() => Outbox.Submit(Report("Changed"), failure.RetryToken));
        Assert.Equal(("Send as New Report", "Send as New Report"), (failure.SendLabel, Outbox.Form().SendLabel));
    }

    [Fact]
    public void Only_the_pending_report_can_be_discarded()
    {
        _answer = HttpAnswer.Json("", 429);
        var token = Assert.Throws<FeedbackException>(() => Outbox.Submit(Report())).RetryToken!.Value;

        Assert.Throws<FeedbackException>(() => Outbox.Discard(Guid.NewGuid()));
        Assert.NotNull(Outbox.Form().Draft);
        Outbox.Discard(token);
        Assert.Null(Outbox.Form().Draft);
        Assert.Throws<FeedbackException>(() => Outbox.Discard(token));
    }

    [Fact]
    public void A_report_the_core_refuses_is_neither_sent_nor_saved()
    {
        foreach (var report in new[]
        {
            Report(new string('a', 10_001)),
            Report() with { ReporterName = "a\nb" },
            Report() with { Screenshot = [1, 2, 3] },
            Report() with { Kind = (FeedbackKind)7 },
        })
            Assert.Null(Assert.Throws<FeedbackException>(() => Outbox.Submit(report)).RetryToken);

        Assert.Empty(_server.Calls);
        Assert.Empty(Directory.GetFiles(_profile, "*.json"));
    }

    [Fact]
    public void Text_that_would_change_on_the_way_is_refused()
    {
        Assert.Throws<ArgumentNullException>("report", () => Outbox.Submit(null!));
        Assert.Throws<ArgumentException>("report", () => Outbox.Submit(Report("\ud800")));
        Assert.Throws<ArgumentException>("report", () => Outbox.Submit(Report(null!)));
        Assert.Throws<ArgumentException>("directory", () => new FeedbackOutbox("relative"));
        Assert.Throws<ArgumentException>("directory", () => new FeedbackOutbox(_profile + "\0"));
        Assert.Empty(_server.Calls);
    }

    [Fact]
    public void Damaged_state_is_reported_and_not_replaced()
    {
        var file = Path.Combine(_profile, "feedback-test.json");
        File.WriteAllText(file, "{");

        Assert.Throws<FeedbackException>(() => Outbox.Form());
        Assert.Throws<FeedbackException>(() => Outbox.Submit(Report()));
        Assert.Equal("{", File.ReadAllText(file));
    }

    [Fact]
    public unsafe void The_library_itself_answers_missing_and_malformed_input_with_an_error()
    {
        OkpCore.EnsureLoaded();
        fixed (byte* directory = Utf8Text.Encode(_profile, "profile"), bad = new byte[] { 0xFF, 0 }, empty = "{}\0"u8)
        {
            FeedbackTextHandle[] replies =
            [
                NativeMethods.okp_feedback_form(null, 1), NativeMethods.okp_feedback_form(bad, 1),
                NativeMethods.okp_feedback_submit(directory, 1, null), NativeMethods.okp_feedback_submit(directory, 1, empty),
                NativeMethods.okp_feedback_discard(directory, 1, null), NativeMethods.okp_feedback_discard(directory, 1, empty),
            ];
            foreach (var reply in replies)
                using (reply)
                    Assert.StartsWith("{\"error\":", reply.Read());
        }
    }
}
