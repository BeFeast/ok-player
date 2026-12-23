using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Feedback;

/// <summary>Where feedback goes: the shared core in the app, a fake in tests. The calls block on files and the
/// network, and throw what <see cref="FeedbackOutbox"/> throws.</summary>
public interface IFeedbackOutbox
{
    FeedbackForm Form();
    FeedbackReceipt Submit(FeedbackReport report, Guid? retry);
    void Discard(Guid token);
}

/// <summary>The shared core's outbox in one profile directory. Creating it touches nothing, so a bad directory
/// or a missing core shows up in the first call, where the session handles it.</summary>
public sealed class CoreFeedbackOutbox(string directory) : IFeedbackOutbox
{
    public FeedbackForm Form() => new FeedbackOutbox(directory).Form();
    public FeedbackReceipt Submit(FeedbackReport report, Guid? retry) => new FeedbackOutbox(directory).Submit(report, retry);
    public void Discard(Guid token) => new FeedbackOutbox(directory).Discard(token);
}
