using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

public enum FeedbackKind
{
    [JsonStringEnumMemberName("bug")] Bug,
    [JsonStringEnumMemberName("feature")] Feature,
}

public enum FeedbackPlayback
{
    [JsonStringEnumMemberName("idle")] Idle,
    [JsonStringEnumMemberName("loading")] Loading,
    [JsonStringEnumMemberName("playing")] Playing,
    [JsonStringEnumMemberName("paused")] Paused,
    [JsonStringEnumMemberName("buffering")] Buffering,
    [JsonStringEnumMemberName("ended")] Ended,
    [JsonStringEnumMemberName("error")] Error,
}

/// <summary>Build and platform details, public in the issue tracker.</summary>
public sealed record FeedbackMetadata(
    string Version, string Build, string Source, string Os, string OsVersion, string Arch, string Channel);

public sealed record FeedbackDiagnostics(FeedbackPlayback Playback, bool Fullscreen, uint Width, uint Height);

/// <param name="Screenshot">A PNG of at most 8 MiB.</param>
public sealed record FeedbackReport(
    string Text, FeedbackKind Kind, string ReporterName, FeedbackMetadata Meta,
    FeedbackDiagnostics? Diagnostics = null, byte[]? Screenshot = null);

/// <summary>A report that was saved but not confirmed as delivered.</summary>
/// <param name="Token">Pass it to <see cref="FeedbackOutbox.Submit"/> to retry, or to
/// <see cref="FeedbackOutbox.Discard"/>.</param>
/// <param name="Message">Why it is still pending, for the viewer.</param>
public sealed record FeedbackDraft(Guid Token, FeedbackReport Report, string Message);

/// <param name="Privacy">What the form must tell the viewer about publication.</param>
/// <param name="SendLabel">What the send button does next, for the viewer.</param>
public sealed record FeedbackForm(
    string Privacy, string ReporterName, FeedbackDraft? Draft = null, string SendLabel = "Send");

public sealed record FeedbackReceipt(ulong IssueNumber, string IssueUrl);

/// <summary>The core did not carry out a feedback request. The message is meant for the viewer.</summary>
public sealed class FeedbackException : Exception
{
    public FeedbackException(string message, Guid? retryToken, string? sendLabel = null) : base(message) =>
        (RetryToken, SendLabel) = (retryToken, sendLabel);

    /// <summary>Set when the report was saved: submit it again with this token.</summary>
    public Guid? RetryToken { get; }

    /// <summary>The new title of the send button, set together with <see cref="RetryToken"/>.</summary>
    public string? SendLabel { get; }
}

/// <summary>
/// Tester feedback (<c>okp_core::feedback</c>): one pending report per profile, kept until its delivery is
/// confirmed. Every call reads or writes a file, and <see cref="Submit"/> also waits for the network, so
/// stay off the UI thread.
/// </summary>
public sealed class FeedbackOutbox
{
    private readonly byte[] _directory;
    private readonly ushort _testPort;

    /// <param name="directory">The profile's absolute directory.</param>
    public FeedbackOutbox(string directory) : this(directory, testPort: 0) { }

    /// <param name="testPort">Nonzero: a separate queue that sends to this loopback port.</param>
    internal FeedbackOutbox(string directory, ushort testPort)
    {
        _directory = Utf8Text.EncodeAbsolutePath(directory, nameof(directory));
        _testPort = testPort;
    }

    /// <summary>What the feedback form shows, a pending report included.</summary>
    /// <exception cref="FeedbackException">The saved state cannot be read.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public unsafe FeedbackForm Form()
    {
        OkpCore.EnsureLoaded();
        fixed (byte* directory = _directory)
        {
            using var reply = NativeMethods.okp_feedback_form(directory, _testPort);
            return Unwrap(CoreJson.Decode(reply.Read(), FeedbackJson.Default.FeedbackReplyFeedbackForm));
        }
    }

    /// <summary>Send a report and wait for the receipt.</summary>
    /// <param name="retry">The pending report this one replaces; null when there is none.</param>
    /// <exception cref="FeedbackException">The report was refused, or its delivery is not confirmed.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public unsafe FeedbackReceipt Submit(FeedbackReport report, Guid? retry = null)
    {
        ArgumentNullException.ThrowIfNull(report);
        OkpCore.EnsureLoaded();
        var request = CoreJson.Encode(
            new FeedbackSubmission(retry, report), FeedbackJson.Default.FeedbackSubmission, nameof(report));
        fixed (byte* directory = _directory, submission = request)
        {
            using var reply = NativeMethods.okp_feedback_submit(directory, _testPort, submission);
            return Unwrap(CoreJson.Decode(reply.Read(), FeedbackJson.Default.FeedbackReplyFeedbackReceipt));
        }
    }

    /// <summary>Forget the pending report with this token.</summary>
    /// <exception cref="FeedbackException">Another report is pending, or none.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public unsafe void Discard(Guid token)
    {
        OkpCore.EnsureLoaded();
        fixed (byte* directory = _directory, text = Utf8Text.Encode(token.ToString(), nameof(token)))
        {
            using var reply = NativeMethods.okp_feedback_discard(directory, _testPort, text);
            if (!Unwrap(CoreJson.Decode(reply.Read(), FeedbackJson.Default.FeedbackReplyBoolean)))
                throw CoreJson.Unreadable();
        }
    }

    private static T Unwrap<T>(FeedbackReply<T> reply) =>
        reply.Error is { } error ? throw new FeedbackException(error, reply.RetryToken, reply.SendLabel)
        : reply.Value ?? throw CoreJson.Unreadable();
}

internal sealed record FeedbackSubmission(Guid? Token, FeedbackReport Report);

internal sealed record FeedbackReply<T>(
    T? Value = default, string? Error = null, Guid? RetryToken = null, string? SendLabel = null);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    UseStringEnumConverter = true,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(StrictStringConverter)])]
[JsonSerializable(typeof(FeedbackSubmission))]
[JsonSerializable(typeof(FeedbackReply<FeedbackForm>))]
[JsonSerializable(typeof(FeedbackReply<FeedbackReceipt>))]
[JsonSerializable(typeof(FeedbackReply<bool>))]
internal sealed partial class FeedbackJson : JsonSerializerContext;
