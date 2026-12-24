using System.Runtime.InteropServices;
using System.Text.Json;
using OkPlayer.Core.Feedback;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Tests;

/// <summary>The Send Feedback dialog without its controls: which states it walks, what it refuses, what it keeps
/// after a failure, and what a report may contain. Delivery itself belongs to okp-core and is tested there and in
/// OkPlayer.Core.Tests.</summary>
public class FeedbackSessionTests
{
    private static readonly FeedbackReceipt Receipt = new(42, "https://git.oklabs.uk/BeFeast/ok-player/issues/42");
    private static readonly FeedbackMetadata Meta = new("1.2.3", "1.2.3", "abc1234", "Windows", "10.0.1", "x86_64", "beta");
    private static readonly FeedbackMetadata OldMeta = Meta with { Version = "1.0.0", Source = "old" };
    private static readonly FeedbackDiagnostics Now = new(FeedbackPlayback.Playing, false, 1280, 720);
    private static readonly FeedbackDiagnostics Then = new(FeedbackPlayback.Paused, true, 1920, 1080);
    private static readonly byte[] Png = [1, 2, 3];

    private sealed class FakeOutbox : IFeedbackOutbox
    {
        public Func<FeedbackForm> OnForm = () => new("Public.", "Ada");
        public Func<FeedbackReceipt> OnSubmit = () => Receipt;
        public Action OnDiscard = () => { };
        public readonly List<(FeedbackReport Report, Guid? Retry)> Submitted = [];
        public readonly List<Guid> Discarded = [];

        public FeedbackForm Form() => OnForm();

        public FeedbackReceipt Submit(FeedbackReport report, Guid? retry)
        {
            Submitted.Add((report, retry));
            return OnSubmit();
        }

        public void Discard(Guid token)
        {
            Discarded.Add(token);
            OnDiscard();
        }
    }

    private readonly FakeOutbox _outbox = new();
    private readonly List<string> _log = [];
    private bool _private;

    private FeedbackSession Session(IFeedbackOutbox? outbox = null) =>
        new(outbox ?? _outbox, Meta, Now, () => _private, _log.Add);

    private async Task<FeedbackSession> Opened(string text = "No sound")
    {
        var session = Session();
        await session.OpenAsync();
        session.Text = text;
        return session;
    }

    private Guid SaveDraft(FeedbackDiagnostics? diagnostics)
    {
        var token = Guid.NewGuid();
        var report = new FeedbackReport("Saved words", FeedbackKind.Feature, "Grace", OldMeta, diagnostics, Png);
        _outbox.OnForm = () => new("Public.", "Ada", new FeedbackDraft(token, report, "Not delivered."), "Retry");
        return token;
    }

    // ---- opening ----

    [Fact]
    public async Task A_new_form_shows_the_core_s_privacy_text_and_the_remembered_name()
    {
        var session = Session();
        Assert.Equal(FeedbackState.Opening, session.State);

        await session.OpenAsync();

        Assert.Equal(FeedbackState.Editing, session.State);
        Assert.Equal(("Public.", "Ada", "", ""), (session.Privacy, session.ReporterName, session.Text, session.Status));
        Assert.Equal(FeedbackKind.Bug, session.Kind);
        Assert.True(session.IncludeDiagnostics);
        Assert.False(session.HasSavedReport);
        Assert.Equal("Send", session.SendLabel);
    }

    [Fact]
    public async Task A_saved_report_comes_back_whole_with_the_reason_it_is_pending()
    {
        SaveDraft(Then);
        var session = Session();
        await session.OpenAsync();

        Assert.True(session.HasSavedReport);
        Assert.Equal("Retry", session.SendLabel);
        Assert.Equal(("Saved words", "Grace", "Not delivered."), (session.Text, session.ReporterName, session.Status));
        Assert.Equal(FeedbackKind.Feature, session.Kind);
        Assert.Same(Png, session.Screenshot);
        Assert.True(session.IncludeDiagnostics);
    }

    [Fact]
    public async Task Without_the_core_library_the_dialog_explains_itself_and_offers_nothing()
    {
        // The real binding: okp_ffi is not next to these tests, as in a build that came without it.
        var profile = Path.Combine(Path.GetTempPath(), "okp-feedback-" + Guid.NewGuid());
        var session = Session(new CoreFeedbackOutbox(profile));
        await session.OpenAsync();

        Assert.Equal(FeedbackState.Unavailable, session.State);
        Assert.Equal(FeedbackSession.MissingCore, session.Status);
        Assert.Equal(["feedback: open failed (OkpCoreException, LibraryMissing)"], _log);
        Assert.False(Directory.Exists(profile));

        session.Text = "No sound";
        await session.SubmitAsync();
        session.Attach(Png);
        Assert.Equal(FeedbackState.Unavailable, session.State);
        Assert.Null(session.Screenshot);
    }

    public static TheoryData<Exception, string> OpenFailures => new()
    {
        { new OkpCoreException(OkpCoreFailure.AbiMismatch, "x"), FeedbackSession.MissingCore },
        { new EntryPointNotFoundException("x"), FeedbackSession.MissingCore },
        { new FeedbackException("Could not read feedback.", null), "Could not read feedback." },
        { new ArgumentException(@"C:\Users\ada\secret"), FeedbackSession.Unusable },
    };

    [Theory]
    [MemberData(nameof(OpenFailures))]
    public async Task A_form_that_cannot_be_read_makes_feedback_unavailable(Exception failure, string status)
    {
        _outbox.OnForm = () => throw failure;
        var session = await Opened();

        Assert.Equal((FeedbackState.Unavailable, status), (session.State, session.Status));
        await session.SubmitAsync();
        Assert.Empty(_outbox.Submitted);
    }

    // ---- sending ----

    [Theory]
    [InlineData("")]
    [InlineData(" \r\n\t ")]
    public async Task A_report_without_words_or_an_image_is_not_sent(string text)
    {
        var session = await Opened(text);
        await session.SubmitAsync();

        Assert.Equal((FeedbackState.Editing, FeedbackSession.NothingToSend), (session.State, session.Status));
        Assert.Empty(_outbox.Submitted);

        session.Attach(Png); // an image alone says enough
        await session.SubmitAsync();
        Assert.Equal(FeedbackState.Sent, session.State);
        Assert.Same(Png, Assert.Single(_outbox.Submitted).Report.Screenshot);
    }

    [Fact]
    public async Task A_delivered_report_gives_the_issue_and_cannot_be_sent_twice()
    {
        var session = await Opened("Line 1\rLine 2\r\nLine 3");
        session.Kind = FeedbackKind.Feature;
        session.ReporterName = "Grace";
        await session.SubmitAsync();

        Assert.Equal((FeedbackState.Sent, "Feedback sent. Issue #42."), (session.State, session.Status));
        Assert.Same(Receipt, session.Receipt);
        var (report, retry) = Assert.Single(_outbox.Submitted);
        Assert.Null(retry);
        Assert.Equal(new FeedbackReport("Line 1\nLine 2\nLine 3", FeedbackKind.Feature, "Grace", Meta, Now), report);

        await session.SubmitAsync();
        await session.DiscardAsync();
        Assert.Single(_outbox.Submitted);
        Assert.Empty(_outbox.Discarded);
    }

    [Fact]
    public async Task While_a_report_is_sent_the_dialog_is_busy_and_nothing_else_starts()
    {
        using var started = new ManualResetEventSlim();
        using var finish = new ManualResetEventSlim();
        _outbox.OnSubmit = () =>
        {
            started.Set();
            finish.Wait(TimeSpan.FromSeconds(30));
            return Receipt;
        };
        var token = SaveDraft(Then);
        var session = Session();
        await session.OpenAsync();
        var states = new List<FeedbackState>();
        session.Changed += () => states.Add(session.State);

        var sending = session.SubmitAsync();
        Assert.True(started.Wait(TimeSpan.FromSeconds(30)));
        Assert.Equal((FeedbackState.Sending, true, "Sending\u2026"), (session.State, session.Busy, session.Status));
        await session.SubmitAsync();
        await session.DiscardAsync();
        session.Attach([9]);
        session.RemoveScreenshot();
        session.Notify("late");
        Assert.Equal("Sending\u2026", session.Status);
        finish.Set();
        await sending;

        Assert.False(session.Busy);
        Assert.False(session.HasSavedReport);
        Assert.Equal([FeedbackState.Sending, FeedbackState.Sent], states);
        Assert.Equal(token, Assert.Single(_outbox.Submitted).Retry);
        Assert.Same(Png, session.Screenshot);
        Assert.Empty(_outbox.Discarded);
    }

    [Fact]
    public async Task An_undelivered_report_is_retried_with_the_token_of_the_last_attempt()
    {
        Guid first = Guid.NewGuid(), second = Guid.NewGuid();
        var session = await Opened();

        _outbox.OnSubmit = () => throw new FeedbackException("Temporarily unavailable.", first, "Retry");
        await session.SubmitAsync();
        Assert.Equal((FeedbackState.Editing, "Temporarily unavailable."), (session.State, session.Status));
        Assert.True(session.HasSavedReport);
        Assert.Equal(("No sound", "Retry"), (session.Text, session.SendLabel));

        _outbox.OnSubmit = () => throw new FeedbackException("Already arrived.", second, "Send as New Report");
        await session.SubmitAsync();
        // Refused before it was saved: the report of the second attempt is still the pending one.
        _outbox.OnSubmit = () => throw new FeedbackException("Too long.", null);
        await session.SubmitAsync();
        Assert.True(session.HasSavedReport);
        Assert.Equal("Send as New Report", session.SendLabel);
        _outbox.OnSubmit = () => Receipt;
        await session.SubmitAsync();

        Assert.Equal([null, first, second, second], _outbox.Submitted.Select(s => s.Retry));
        Assert.Equal(FeedbackState.Sent, session.State);
    }

    [Fact]
    public async Task A_refused_first_report_leaves_nothing_to_discard()
    {
        _outbox.OnSubmit = () => throw new FeedbackException("Too long.", null);
        var session = await Opened();
        await session.SubmitAsync();

        Assert.False(session.HasSavedReport);
        await session.DiscardAsync();
        Assert.Empty(_outbox.Discarded);
        Assert.Equal(FeedbackState.Editing, session.State);
    }

    public static TheoryData<Exception, string> SubmitFailures => new()
    {
        { new ArgumentException(@"C:\Users\ada\secret"), FeedbackSession.UnsendableText },
        { new OkpCoreException(OkpCoreFailure.InvalidResponse, @"C:\Users\ada\secret"), FeedbackSession.Interrupted },
        { new IOException(@"C:\Users\ada\secret"), FeedbackSession.Interrupted },
    };

    [Theory]
    [MemberData(nameof(SubmitFailures))]
    public async Task An_unexpected_failure_keeps_the_words_and_names_no_file(Exception failure, string status)
    {
        _outbox.OnSubmit = () => throw failure;
        var session = await Opened();
        await session.SubmitAsync();

        Assert.Equal((FeedbackState.Editing, status, "No sound"), (session.State, session.Status, session.Text));
        Assert.Contains(failure.GetType().Name, Assert.Single(_log));
        Assert.DoesNotContain("secret", _log[0]);
    }

    // ---- discarding and the image ----

    [Fact]
    public async Task Discarding_forgets_the_saved_report_and_ends_the_dialog()
    {
        var token = SaveDraft(null);
        var session = Session();
        await session.OpenAsync();
        await session.DiscardAsync();

        Assert.Equal([token], _outbox.Discarded);
        Assert.Equal(FeedbackState.Discarded, session.State);
        Assert.False(session.HasSavedReport);
        Assert.Empty(_outbox.Submitted);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_failed_discard_keeps_the_saved_report(bool refused)
    {
        SaveDraft(null);
        _outbox.OnDiscard = () => throw (refused ? new FeedbackException("It changed.", null) : new IOException("secret"));
        var session = Session();
        await session.OpenAsync();
        await session.DiscardAsync();

        Assert.Equal((FeedbackState.Editing, refused ? "It changed." : FeedbackSession.DiscardFailed),
            (session.State, session.Status));
        Assert.True(session.HasSavedReport);
    }

    [Fact]
    public async Task Closing_without_sending_leaves_the_outbox_alone()
    {
        SaveDraft(Then);
        await Opened("Changed my mind");
        Assert.Empty(_outbox.Submitted);
        Assert.Empty(_outbox.Discarded);
    }

    [Fact]
    public async Task A_removed_image_is_not_sent()
    {
        var session = await Opened();
        session.Attach(Png);
        session.RemoveScreenshot();
        await session.SubmitAsync();
        Assert.Null(Assert.Single(_outbox.Submitted).Report.Screenshot);
    }

    // ---- privacy ----

    [Fact]
    public async Task Diagnostics_are_sent_only_with_consent()
    {
        var session = await Opened();
        session.IncludeDiagnostics = false;
        await session.SubmitAsync();
        Assert.Null(Assert.Single(_outbox.Submitted).Report.Diagnostics);
    }

    [Fact]
    public async Task A_private_session_sends_no_diagnostics_whatever_was_chosen()
    {
        SaveDraft(Then);
        _private = true;
        var session = Session();
        await session.OpenAsync();
        Assert.False(session.IncludeDiagnostics);
        session.IncludeDiagnostics = true;
        await session.SubmitAsync();
        Assert.Null(Assert.Single(_outbox.Submitted).Report.Diagnostics);
    }

    [Fact]
    public async Task A_private_session_that_starts_while_the_dialog_is_open_counts()
    {
        var session = await Opened();
        Assert.True(session.IncludeDiagnostics);
        _private = true;
        await session.SubmitAsync();
        Assert.Null(Assert.Single(_outbox.Submitted).Report.Diagnostics);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_retry_describes_the_build_and_moment_of_the_saved_report(bool hadDiagnostics)
    {
        SaveDraft(hadDiagnostics ? Then : null);
        var session = Session();
        await session.OpenAsync();
        Assert.Equal(hadDiagnostics, session.IncludeDiagnostics);
        await session.SubmitAsync();

        var report = Assert.Single(_outbox.Submitted).Report;
        Assert.Equal(OldMeta, report.Meta);
        Assert.Equal(hadDiagnostics ? Then : null, report.Diagnostics);
    }

    [Fact]
    public async Task The_request_has_the_agreed_fields_and_no_others()
    {
        var session = await Opened();
        await session.SubmitAsync();
        var json = JsonSerializer.SerializeToElement(
            new FeedbackSubmission(null, _outbox.Submitted[0].Report), FeedbackJson.Default.FeedbackSubmission);

        static IEnumerable<string> Names(JsonElement e) => e.EnumerateObject().Select(p => p.Name).Order();
        var report = json.GetProperty("report");
        Assert.Equal(["report", "token"], Names(json));
        Assert.Equal(["diagnostics", "kind", "meta", "reporter_name", "screenshot", "text"], Names(report));
        Assert.Equal(["arch", "build", "channel", "os", "os_version", "source", "version"], Names(report.GetProperty("meta")));
        Assert.Equal(["fullscreen", "height", "playback", "width"], Names(report.GetProperty("diagnostics")));
    }

    [Fact]
    public void Build_details_use_the_names_of_the_other_platforms()
    {
        Assert.Equal(new FeedbackMetadata("0.11.0", "0.11.0", "ab12cd3", "Windows", "10.0.26100.0", "x86_64", "beta"),
            FeedbackDetails.Metadata("0.11.0", "ab12cd3", new Version(10, 0, 26100, 0), Architecture.X64, "beta"));
        var bare = FeedbackDetails.Metadata("", " ", new Version(10, 0), Architecture.Arm64, "beta");
        Assert.Equal(("unknown", "unknown", "aarch64"), (bare.Version, bare.Source, bare.Arch));
    }

    [Theory]
    [InlineData(false, false, false, FeedbackPlayback.Idle)]
    [InlineData(false, false, true, FeedbackPlayback.Idle)]
    [InlineData(false, true, false, FeedbackPlayback.Loading)]
    [InlineData(true, false, false, FeedbackPlayback.Playing)]
    [InlineData(true, false, true, FeedbackPlayback.Paused)]
    public void Playback_is_reported_as_a_state_only(bool hasMedia, bool loading, bool paused, FeedbackPlayback expected) =>
        Assert.Equal(new FeedbackDiagnostics(expected, true, 1280, 0),
            FeedbackDetails.Diagnostics(hasMedia, loading, paused, true, 1280.7, double.NaN));
}
