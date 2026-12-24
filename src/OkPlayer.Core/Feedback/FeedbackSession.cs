using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Feedback;

public enum FeedbackState
{
    /// <summary>Reading the form and any saved report.</summary>
    Opening,
    Editing,
    Sending,
    Discarding,
    /// <summary>The issue exists: <see cref="FeedbackSession.Receipt"/>.</summary>
    Sent,
    /// <summary>The saved report is gone; nothing is left to show.</summary>
    Discarded,
    /// <summary>Feedback cannot be used; <see cref="FeedbackSession.Status"/> says why.</summary>
    Unavailable,
}

/// <summary>
/// One opening of the Send Feedback dialog, without its controls. The shared core owns the saved report, the limits
/// and the delivery; this holds what the viewer is editing and which actions are possible. Use it from one thread:
/// the core's blocking calls run on the thread pool.
/// </summary>
public sealed class FeedbackSession
{
    /// <summary>The largest picture the core accepts.</summary>
    public const int MaxScreenshotBytes = 8 * 1024 * 1024;

    internal const string MissingCore =
        "This copy of OK Player cannot send feedback because one of its components is missing or damaged. "
        + "Install the latest version and try again.";
    internal const string Unusable = "Feedback could not be opened on this device.";
    internal const string NothingToSend = "Describe the problem or attach an image first.";
    internal const string UnsendableText = "The text contains characters that cannot be sent. Remove them and try again.";
    internal const string Interrupted = "Sending was interrupted. Reopen Feedback to check the saved report.";
    internal const string DiscardFailed = "The saved report could not be discarded. Reopen Feedback and try again.";

    private readonly IFeedbackOutbox _outbox;
    private readonly FeedbackDiagnostics _current;
    private readonly Func<bool> _isPrivate;
    private readonly Action<string>? _log;
    private FeedbackMetadata _metadata;
    private FeedbackDiagnostics? _saved;
    private Guid? _token;
    private bool _includeDiagnostics = true;

    /// <param name="isPrivate">Whether a private session is on. Diagnostics are then never sent, whatever the
    /// viewer or a saved report chose.</param>
    /// <param name="log">Gets the type of an unexpected failure, never its text.</param>
    public FeedbackSession(IFeedbackOutbox outbox, FeedbackMetadata metadata, FeedbackDiagnostics diagnostics,
        Func<bool> isPrivate, Action<string>? log = null) =>
        (_outbox, _metadata, _current, _isPrivate, _log) = (outbox, metadata, diagnostics, isPrivate, log);

    /// <summary>The state, the status or the picture changed.</summary>
    public event Action? Changed;

    public FeedbackState State { get; private set; } = FeedbackState.Opening;
    public string Status { get; private set; } = "";
    public string Privacy { get; private set; } = "";
    public FeedbackReceipt? Receipt { get; private set; }

    public string Text { get; set; } = "";
    public FeedbackKind Kind { get; set; }
    public string ReporterName { get; set; } = "";
    public byte[]? Screenshot { get; private set; }

    public bool IsPrivate => _isPrivate();

    public bool IncludeDiagnostics
    {
        get => _includeDiagnostics && !IsPrivate;
        set => _includeDiagnostics = value;
    }

    /// <summary>A report is saved: sending retries it, and it can be discarded.</summary>
    public bool HasSavedReport => _token is not null;

    /// <summary>What the send button does next, in the core's words.</summary>
    public string SendLabel { get; private set; } = "Send";

    /// <summary>A call is running that the dialog has to wait for.</summary>
    public bool Busy => State is FeedbackState.Sending or FeedbackState.Discarding;

    public async Task OpenAsync()
    {
        try
        {
            var form = await Task.Run(_outbox.Form);
            Privacy = form.Privacy;
            SendLabel = form.SendLabel;
            ReporterName = form.ReporterName;
            if (form.Draft is { } draft)
            {
                _token = draft.Token;
                // The saved report describes the build and the moment it was written in.
                _metadata = draft.Report.Meta;
                _saved = draft.Report.Diagnostics;
                _includeDiagnostics = _saved is not null;
                Text = draft.Report.Text;
                Kind = draft.Report.Kind;
                ReporterName = draft.Report.ReporterName;
                Screenshot = draft.Report.Screenshot;
            }
            Enter(FeedbackState.Editing, form.Draft?.Message ?? "");
        }
        catch (FeedbackException e)
        {
            Enter(FeedbackState.Unavailable, e.Message);
        }
        catch (Exception e)
        {
            Log("open", e);
            Enter(FeedbackState.Unavailable, IsMissingCore(e) ? MissingCore : Unusable);
        }
    }

    public async Task SubmitAsync()
    {
        if (State != FeedbackState.Editing)
            return;
        if (string.IsNullOrWhiteSpace(Text) && Screenshot is null)
        {
            Enter(FeedbackState.Editing, NothingToSend);
            return;
        }
        var report = new FeedbackReport(
            // A WinUI text box separates lines with a lone CR, which the tracker does not show as a line break.
            Text.ReplaceLineEndings("\n"), Kind, ReporterName, _metadata,
            IncludeDiagnostics ? _saved ?? _current : null, Screenshot);
        var token = _token;
        Enter(FeedbackState.Sending, "Sending\u2026");
        try
        {
            Receipt = await Task.Run(() => _outbox.Submit(report, token));
            _token = null;
            Enter(FeedbackState.Sent, $"Feedback sent. Issue #{Receipt.IssueNumber}.");
        }
        catch (FeedbackException e)
        {
            // Without a new token the report was refused before it was saved, and an older one is still there.
            _token = e.RetryToken ?? _token;
            SendLabel = e.SendLabel ?? SendLabel;
            Enter(FeedbackState.Editing, e.Message);
        }
        catch (ArgumentException e)
        {
            Log("submit", e);
            Enter(FeedbackState.Editing, UnsendableText);
        }
        catch (Exception e)
        {
            Log("submit", e);
            Enter(FeedbackState.Editing, Interrupted);
        }
    }

    public async Task DiscardAsync()
    {
        if (State != FeedbackState.Editing || _token is not { } token)
            return;
        Enter(FeedbackState.Discarding, "");
        try
        {
            await Task.Run(() => _outbox.Discard(token));
            _token = null;
            Enter(FeedbackState.Discarded, "");
        }
        catch (FeedbackException e)
        {
            Enter(FeedbackState.Editing, e.Message);
        }
        catch (Exception e)
        {
            Log("discard", e);
            Enter(FeedbackState.Editing, DiscardFailed);
        }
    }

    /// <summary>Attach a PNG in place of the current one. Ignored once the report is being sent.</summary>
    public void Attach(byte[] png)
    {
        if (State != FeedbackState.Editing)
            return;
        Screenshot = png;
        Enter(State, "Image attached. Review it before sending.");
    }

    public void RemoveScreenshot()
    {
        if (State != FeedbackState.Editing || Screenshot is null)
            return;
        Screenshot = null;
        Enter(State, "Image removed.");
    }

    /// <summary>Tell the viewer how an action of the dialog itself ended. Ignored during a call, whose own status
    /// matters more.</summary>
    public void Notify(string status)
    {
        if (!Busy)
            Enter(State, status);
    }

    private void Enter(FeedbackState state, string status)
    {
        (State, Status) = (state, status);
        Changed?.Invoke();
    }

    /// <summary>The library is absent or refused, or it is older than these bindings.</summary>
    private static bool IsMissingCore(Exception e) =>
        e is OkpCoreException or DllNotFoundException or EntryPointNotFoundException;

    // The text of an exception may name a file.
    private void Log(string action, Exception e) => _log?.Invoke(
        $"feedback: {action} failed ({e.GetType().Name}{(e is OkpCoreException core ? $", {core.Failure}" : "")})");
}
