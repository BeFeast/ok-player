using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>The queue an earlier start left. Open its current entry paused at <see cref="Position"/>.</summary>
/// <param name="Position">Seconds into the current entry.</param>
/// <param name="AutoAdvance">Whether the next entry plays by itself.</param>
public sealed record ResumedQueue(
    Playlist Playlist, double Position, bool AutoAdvance, MediaLane Lane = MediaLane.Video);

/// <summary>What the player holds when it closes.</summary>
/// <param name="Playlist">Null while the folder of the file is still being listed.</param>
/// <param name="Source">What the engine opens or plays, or null.</param>
/// <param name="Position">Seconds into it, or null while that is not known.</param>
public sealed record FrontQueue(
    Playlist? Playlist, string? Source, double? Position, bool AutoAdvance, MediaLane Lane = MediaLane.Video);

/// <summary>
/// Up Next across a restart of the player. What is kept, what is dropped and the document are the shared core's
/// (<c>okp_core::queue_handoff</c>); this passes it the shell's queue and knows whether that queue may come back.
/// Without a usable core nothing is kept and nothing comes back. Call it from one thread. Only
/// <see cref="Finish"/> waits.
/// </summary>
/// <param name="configDirectory">The absolute directory of the settings and the history.</param>
/// <param name="log">Told once why the core cannot be used.</param>
public sealed class QueueResume(string configDirectory, Action<string> log) : IDisposable
{
    private QueueResumeHandle? _handle;
    private bool _unusable;
    private bool _withheld; // the queue in front stays away from the next start

    /// <summary>The next start must not bring back the queue in front. It takes this along when it is
    /// parked.</summary>
    public bool Withheld => _withheld;

    /// <summary>A saved queue may still come back, so <see cref="Take"/> is worth asking again.</summary>
    public bool Reading { get; private set; }

    /// <summary>Changes when the private session is switched; see <see cref="OpenedSince"/>.</summary>
    public int PrivateSwitches { get; private set; }

    /// <summary>The process started.</summary>
    /// <param name="named">Its command line named something to open, usable or not.</param>
    public void Launch(bool named, bool privateSession, bool resume) =>
        Ask(new LaunchQueueResume(configDirectory, named, privateSession, resume));

    /// <summary>The player can take media now.</summary>
    public void PlayerReady() => Ask(new QueueResumeReady());

    /// <summary>The saved queue, once, when it has been read and the player is ready.</summary>
    public ResumedQueue? Take()
    {
        if (!Reading || Ask(new TakeResumedQueue()) is not { Queue: { } queue } reply)
            return null;
        _withheld = false;
        return new ResumedQueue(
            Playlist.Restore(queue.Items, queue.Index, queue.Order, queue.Repeat), reply.Position, queue.AutoAdvance,
            queue.Lane);
    }

    /// <summary>Something else is opened or closed: the saved queue does not come back.</summary>
    public void Cancel()
    {
        if (Reading)
            Ask(new CancelQueueResume());
    }

    /// <summary>A new queue replaced the one in front.</summary>
    public void QueueOpened(bool privateSession) => _withheld = privateSession;

    /// <summary>A parked queue is in front again.</summary>
    /// <param name="withheld">What <see cref="Withheld"/> is for it.</param>
    public void QueueReturned(bool withheld) => _withheld = withheld;

    /// <summary>The queue in front was chosen when <see cref="PrivateSwitches"/> was <paramref name="switches"/> and
    /// had to be read first. When the private session was switched meanwhile, the queue stays private.</summary>
    public void OpenedSince(int switches) => _withheld |= switches != PrivateSwitches;

    /// <summary>The private session was switched. What is in front was played in it, or is seen in it now.</summary>
    public void PrivateChanged(bool privateSession)
    {
        PrivateSwitches++;
        _withheld = true;
        if (privateSession)
            Cancel();
    }

    /// <summary>The viewer cleared History.</summary>
    public void HistoryCleared()
    {
        _withheld = true;
        DiscardUnread();
    }

    /// <summary>The viewer removed files from History. A queue that holds one of them, or may hold it, is not
    /// kept.</summary>
    /// <param name="queue">The queue in front, or null when it is not known yet.</param>
    public void HistoryRemoved(IReadOnlyCollection<string> paths, Playlist? queue)
    {
        _withheld |= MayHold(queue, paths);
        DiscardUnread();
    }

    internal static bool MayHold(Playlist? queue, IReadOnlyCollection<string> paths) =>
        queue is null || queue.Items.Any(item => paths.Contains(item, StringComparer.OrdinalIgnoreCase));

    private void DiscardUnread()
    {
        if (Reading)
            Ask(new DiscardUnreadQueue());
    }

    /// <summary>The player closes: have the queue written for the next start, or see that nothing comes back. Nothing
    /// is written once <paramref name="limit"/> has passed.</summary>
    public void Quit(FrontQueue front, bool privateSession, bool resume, TimeSpan limit)
    {
        double? position = front.Position is { } seconds && double.IsFinite(seconds) ? seconds : null;
        QuitWithQueue Request(QueueDocument? queue) => new(
            queue, queue is not null, position, privateSession, resume, (uint)limit.TotalMilliseconds);
        try
        {
            Ask(Request(_withheld ? null : Document(front)));
        }
        catch (ArgumentException)
        {
            Ask(Request(null)); // a file name that is not valid Unicode cannot be written down
        }
    }

    /// <summary>Wait until the queue is written, at most until the limit given to <see cref="Quit"/>.</summary>
    public void Finish() => Ask(new FinishQueueResume());

    public void Dispose()
    {
        _handle?.Dispose();
        _handle = null;
        _unusable = true;
        Reading = false;
    }

    /// <summary>The queue around what plays. Null when nothing does, or when it is not the current entry.</summary>
    private static QueueDocument? Document(FrontQueue front)
    {
        if (front.Source is not { } source)
            return null;
        if (!source.Contains("://", StringComparison.Ordinal))
            source = Path.GetFullPath(source); // as the entries of a playlist
        if (front.Playlist is not { } list)
            return new QueueDocument([source], 0, RepeatMode.Off, front.AutoAdvance, [], front.Lane);
        return string.Equals(list.Current, source, StringComparison.OrdinalIgnoreCase)
            ? new QueueDocument(
                list.Items, list.CurrentIndex, list.Repeat, front.AutoAdvance, list.ShuffledOrder, front.Lane)
            : null;
    }

    private unsafe QueueResumeReply? Ask(QueueResumeRequest request)
    {
        if (_unusable)
            return null;
        var json = CoreJson.Encode(request, QueueResumeJson.Default.QueueResumeRequest, nameof(request));
        try
        {
            OkpCore.EnsureLoaded();
            _handle ??= NativeMethods.okp_queue_resume_new();
            fixed (byte* text = json)
            {
                using var answer = NativeMethods.okp_queue_resume_request(_handle, text);
                var reply = CoreJson.Decode(answer.Read(), QueueResumeJson.Default.QueueResumeReply);
                Reading = reply.Reading;
                return reply;
            }
        }
        catch (Exception e) when (e is OkpCoreException or DllNotFoundException or EntryPointNotFoundException)
        {
            // Missing, damaged, or older than these functions.
            _unusable = true;
            Reading = false;
            log($"queue resume: not available ({e.Message})");
            return null;
        }
    }
}

internal sealed record QueueDocument(
    IReadOnlyList<string> Items, int Index, RepeatMode Repeat, bool AutoAdvance, IReadOnlyList<int> Order,
    MediaLane Lane = MediaLane.Video);

[JsonPolymorphic(TypeDiscriminatorPropertyName = "op")]
[JsonDerivedType(typeof(LaunchQueueResume), "launch")]
[JsonDerivedType(typeof(QueueResumeReady), "ready")]
[JsonDerivedType(typeof(TakeResumedQueue), "take")]
[JsonDerivedType(typeof(CancelQueueResume), "cancel")]
[JsonDerivedType(typeof(DiscardUnreadQueue), "discardUnread")]
[JsonDerivedType(typeof(QuitWithQueue), "quit")]
[JsonDerivedType(typeof(FinishQueueResume), "finish")]
internal abstract record QueueResumeRequest;

internal sealed record LaunchQueueResume(string ConfigDir, bool Explicit, bool Private, bool Resume) : QueueResumeRequest;

internal sealed record QueueResumeReady : QueueResumeRequest;

internal sealed record TakeResumedQueue : QueueResumeRequest;

internal sealed record CancelQueueResume : QueueResumeRequest;

internal sealed record DiscardUnreadQueue : QueueResumeRequest;

internal sealed record QuitWithQueue(
    QueueDocument? Queue, bool Playing, double? Position, bool Private, bool Resume, uint GraceMs) : QueueResumeRequest;

internal sealed record FinishQueueResume : QueueResumeRequest;

internal sealed record QueueResumeReply(QueueDocument? Queue, double Position, bool Reading);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters =
    [
        typeof(StrictStringConverter),
        typeof(SnakeCaseEnumConverter<RepeatMode>),
        typeof(SnakeCaseEnumConverter<MediaLane>),
    ])]
[JsonSerializable(typeof(QueueResumeRequest))]
[JsonSerializable(typeof(QueueResumeReply))]
internal sealed partial class QueueResumeJson : JsonSerializerContext;
