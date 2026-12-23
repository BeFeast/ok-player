using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>Whose shortcuts and labels a session uses. The core has no Windows table; Windows shares the
/// Linux one.</summary>
public enum SessionPlatform
{
    [JsonStringEnumMemberName("linux")] Linux,
    [JsonStringEnumMemberName("macos")] MacOS,
}

public sealed record SessionApp(string Name, SessionPlatform Platform);

/// <summary>One libmpv option.</summary>
public sealed record SessionOption(string Name, string Value);

/// <summary>What a session starts with. The directories must be absolute.</summary>
/// <param name="CacheDir">For files that may be deleted at any time.</param>
/// <param name="Hwdec">libmpv's <c>hwdec</c> value; null keeps the session's default.</param>
public sealed record SessionConfig(SessionApp App, string DataDir, string ConfigDir, string CacheDir, string? Hwdec = null)
{
    /// <summary>Extra libmpv options, applied in order after the session's defaults.</summary>
    public IReadOnlyList<SessionOption> MpvOptions { get; init; } = [];

    /// <summary>IDs of the registry commands this shell carries out itself.</summary>
    public IReadOnlyList<string> ShellCommands { get; init; } = [];
}

/// <summary>A session or its renderer could not be created. The message says why.</summary>
public sealed class SessionException(string message) : Exception(message);

/// <summary>
/// Playback (<c>okp_session</c>): one libmpv engine, its queue, history and settings. Commands, queries and
/// events are the JSON documents <c>docs/session-abi.md</c> defines. Any thread may call it, except from the
/// renderer's update callback. Dispose it: an installed wakeup keeps it alive otherwise.
/// </summary>
public sealed class Session : IDisposable
{
    public const int PreviewWidth = 160;
    public const int PreviewHeight = 90;

    /// <summary>The version of the documents these bindings were written for.</summary>
    public const int SchemaVersion = 1;

    private readonly SessionHandle _handle;
    private readonly Lock _wakeupGate = new();
    private volatile bool _disposed;

    /// <summary>Start libmpv. Reads the profile from disk, so stay off the UI thread.</summary>
    /// <exception cref="SessionException">The core refused the config, or libmpv did not start.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public unsafe Session(SessionConfig config)
    {
        ArgumentNullException.ThrowIfNull(config);
        var json = CoreJson.Encode(
            new SessionConfigDocument(SchemaVersion, config.App, config.DataDir, config.ConfigDir, config.CacheDir,
                config.Hwdec, config.MpvOptions, config.ShellCommands),
            SessionJson.Default.SessionConfigDocument, nameof(config));
        OkpCore.EnsureLiveMpv();
        SessionCallbacks.RequireSessionCallsAllowed();
        var error = new byte[ErrorCapacity];
        fixed (byte* text = json, message = error)
            _handle = LiveMpvMethods.okp_session_new(text, message, (nuint)error.Length);
        if (_handle.IsInvalid)
            throw new SessionException(ErrorText(error));
    }

    /// <summary>The session, for a call that is allowed now. The handle alone does not refuse one: a call still
    /// running, or a renderer, keeps it open after <see cref="Dispose"/>.</summary>
    internal SessionHandle Handle
    {
        get
        {
            SessionCallbacks.RequireSessionCallsAllowed();
            ObjectDisposedException.ThrowIf(_disposed, this);
            return _handle;
        }
    }

    /// <summary>Send a command document.</summary>
    /// <returns>The reply's <c>result</c>: an object with one property, such as <c>accepted</c>, <c>no_op</c>,
    /// <c>rejected</c> or <c>failed</c>.</returns>
    /// <exception cref="OkpCoreException">The core gave no readable reply.</exception>
    public unsafe JsonElement Dispatch(string command)
    {
        fixed (byte* text = Utf8Text.Encode(command, nameof(command)))
        {
            using var reply = LiveMpvMethods.okp_session_dispatch(Handle, text);
            return Result(reply);
        }
    }

    /// <summary>Ask a question document.</summary>
    /// <returns>The reply's <c>result</c>: an object with one property, named after the query, or
    /// <c>rejected</c>.</returns>
    /// <exception cref="OkpCoreException">The core gave no readable reply.</exception>
    public unsafe JsonElement Query(string query)
    {
        fixed (byte* text = Utf8Text.Encode(query, nameof(query)))
        {
            using var reply = LiveMpvMethods.okp_session_query(Handle, text);
            return Result(reply);
        }
    }

    /// <summary>Take every queued event. Skip the kinds you do not know: newer cores add some.</summary>
    /// <exception cref="OkpCoreException">The core gave no readable reply.</exception>
    public IReadOnlyList<JsonElement> DrainEvents()
    {
        using var reply = LiveMpvMethods.okp_session_drain_events(Handle);
        var batch = CoreJson.Decode(reply.Read(), SessionJson.Default.SessionEventBatch);
        RequireSchema(batch.SchemaVersion);
        return batch.Events;
    }

    /// <summary>
    /// Say what to run when events are waiting, or nothing with null. It runs on the session's own thread, once
    /// until <see cref="DrainEvents"/> takes the batch, and should only schedule that. It must not throw, which
    /// ends the process, and it cannot replace the wakeup or dispose a session. The replaced wakeup is not
    /// running when this returns, and never runs again.
    /// </summary>
    public void SetWakeup(Action? wakeup)
    {
        SessionCallbacks.RequireOutsideCallbacks();
        lock (_wakeupGate)
            Handle.InstallWakeup(wakeup);
    }

    /// <summary>Let the session play the Jellyfin rows of a restored queue as this client's user. Null takes that
    /// back. The session does not keep a disposed client alive.</summary>
    public void SetJellyfin(JellyfinClient? client)
    {
        if (client is not null)
        {
            LiveMpvMethods.okp_session_set_jellyfin(Handle, client.Handle);
            return;
        }
        using var none = new JellyfinHandle();
        LiveMpvMethods.okp_session_set_jellyfin(Handle, none);
    }

    /// <summary>Act on a click on the video. Zero forgets the gesture, as after a drag.</summary>
    /// <param name="count">1 for a single click, 2 for the second of a double click.</param>
    /// <returns>Whether to toggle fullscreen.</returns>
    public bool VideoClick(int count)
    {
        return LiveMpvMethods.okp_session_video_click(Handle, count);
    }

    /// <summary>Lift the subtitles above controls at the bottom of the video. Zero puts them back.</summary>
    /// <param name="surfaceHeight">Height of the video surface, in the unit of <paramref name="obscuredBottom"/>.</param>
    /// <returns>Whether the engine took it.</returns>
    public bool SetSubtitleClearance(double surfaceHeight, double obscuredBottom)
    {
        return LiveMpvMethods.okp_session_set_subtitle_clearance(Handle, surfaceHeight, obscuredBottom);
    }

    /// <summary>Lower the second subtitles below controls at the top of the video. Zero puts them back.</summary>
    /// <param name="referenceHeight">The height <c>sub-margin-y</c> is scaled by, in the unit of
    /// <paramref name="obscuredTop"/>.</param>
    /// <returns>Whether the engine took it.</returns>
    public bool SetSecondarySubtitleClearance(double referenceHeight, double obscuredTop)
    {
        return LiveMpvMethods.okp_session_set_secondary_subtitle_clearance(Handle, referenceHeight, obscuredTop);
    }

    /// <summary>A seek preview that is ready: <see cref="PreviewWidth"/> by <see cref="PreviewHeight"/> pixels,
    /// four bytes each in the order B, G, R, unused. Null when it is not, or belongs to another file.</summary>
    /// <param name="key">The <c>thumbnail_key</c> of a <c>seek_preview</c> reply.</param>
    public unsafe byte[]? PreviewFrame(string key)
    {
        var frame = new byte[PreviewWidth * PreviewHeight * 4];
        fixed (byte* text = Utf8Text.Encode(key, nameof(key)), pixels = frame)
            return LiveMpvMethods.okp_session_copy_preview_frame(Handle, text, pixels, (nuint)frame.Length)
                ? frame : null;
    }

    /// <summary>Draw the video with OpenGL. Call it on the render thread with its OpenGL context current, and
    /// dispose the result there before the context goes. A session has one renderer at a time.</summary>
    /// <param name="onUpdate">Wakes the render thread, which must then call
    /// <see cref="SessionRenderer.Update"/> promptly. Runs on an engine thread, must not throw, and cannot call
    /// the session or the renderer.</param>
    /// <exception cref="SessionException">libmpv refused the OpenGL context.</exception>
    /// <exception cref="InvalidOperationException">The session has a renderer.</exception>
    public SessionRenderer CreateRenderer(Action onUpdate)
    {
        ArgumentNullException.ThrowIfNull(onUpdate);
        SessionCallbacks.RequireOutsideCallbacks();
        return new SessionRenderer(Handle, onUpdate);
    }

    /// <summary>Stop playback and drop the events not taken. Calls still running finish first, and so does a
    /// <see cref="SessionRenderer"/>: libmpv stops when it is disposed too.</summary>
    public void Dispose()
    {
        if (_disposed)
            return;
        SessionCallbacks.RequireOutsideCallbacks();
        lock (_wakeupGate)
        {
            if (_disposed)
                return;
            // A wakeup may be inside a call on this session. Were that the last call, it would free the
            // session from the very thread that freeing waits for.
            _handle.InstallWakeup(null);
            _disposed = true;
            _handle.Dispose();
        }
    }

    internal const int ErrorCapacity = 4096;

    /// <summary>The message in an error buffer. The core cuts a long one at a byte, perhaps inside a
    /// character.</summary>
    internal static string ErrorText(ReadOnlySpan<byte> buffer)
    {
        var end = buffer.IndexOf((byte)0);
        var text = end < 0 ? buffer : buffer[..end];
        if (text.Length >= buffer.Length - 1)
        {
            var last = text.Length - 1;
            while (last > 0 && (text[last] & 0xC0) == 0x80)
                last--;
            var needed = text[last] switch { >= 0xF0 => 4, >= 0xE0 => 3, >= 0xC0 => 2, _ => 1 };
            if (text.Length - last < needed)
                text = text[..last];
        }
        return Utf8Text.Decode(text);
    }

    private static JsonElement Result(OwnedUtf8Handle reply)
    {
        var document = CoreJson.Decode(reply.Read(), SessionJson.Default.SessionReply);
        RequireSchema(document.SchemaVersion);
        return document.Result.ValueKind == JsonValueKind.Object ? document.Result : throw CoreJson.Unreadable();
    }

    private static void RequireSchema(int version)
    {
        if (version != SchemaVersion)
            throw new OkpCoreException(OkpCoreFailure.InvalidResponse,
                $"The shared core replied with schema version {version}; this build needs {SchemaVersion}.");
    }
}

/// <summary>
/// Draws a <see cref="Session"/>'s video into the bound OpenGL framebuffer. Every call belongs to the render
/// thread, with the OpenGL context current it was created under. That thread must never wait for another one
/// that is inside a call on the session.
/// </summary>
public sealed class SessionRenderer : IDisposable
{
    private readonly SessionHandle _session;
    private readonly nint _pointer;
    private readonly Lock _gate = new();
    private GCHandle _update;
    private bool _disposed;

    internal unsafe SessionRenderer(SessionHandle session, Action onUpdate)
    {
        // Holds the session until Dispose: libmpv must not go before its render context.
        var held = false;
        session.DangerousAddRef(ref held);
        if (Interlocked.Exchange(ref session.Rendering, 1) != 0)
        {
            session.DangerousRelease();
            throw new InvalidOperationException("The session has a renderer already.");
        }
        _session = session;
        _pointer = session.DangerousGetHandle();
        _update = GCHandle.Alloc(onUpdate);
        var created = false;
        var error = new byte[Session.ErrorCapacity];
        try
        {
            fixed (byte* message = error)
                created = LiveMpvMethods.okp_session_render_create(
                    session, &SessionCallbacks.RenderUpdate, GCHandle.ToIntPtr(_update), message, (nuint)error.Length);
        }
        finally
        {
            if (!created)
                Release();
        }
        if (!created)
            throw new SessionException(Session.ErrorText(error));
    }

    /// <summary>Do the work libmpv has for the render thread. Call it after every update callback, even when
    /// nothing will be drawn.</summary>
    /// <returns>Whether a new frame is due.</returns>
    public bool Update()
    {
        lock (Enter())
            return LiveMpvMethods.okp_session_render_update(Pointer);
    }

    /// <summary>Draw the current frame into the bound framebuffer. libmpv leaves framebuffer 0 bound, so bind any
    /// other one again before each call.</summary>
    /// <returns>False when libmpv failed to draw.</returns>
    public bool Render(int width, int height)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(width);
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(height);
        lock (Enter())
            return LiveMpvMethods.okp_session_render(Pointer, width, height);
    }

    /// <summary>Tell libmpv that the frame drawn last is on screen, so that it can time the next one.</summary>
    /// <returns>How many this renderer has reported, this one included.</returns>
    public ulong ReportSwap()
    {
        lock (Enter())
            return LiveMpvMethods.okp_session_render_report_swap(Pointer);
    }

    /// <summary>Free libmpv's render context. The update callback is not running when this returns, and never
    /// runs again.</summary>
    public void Dispose()
    {
        // It may be what frees a disposed session.
        SessionCallbacks.RequireOutsideCallbacks();
        lock (_gate)
        {
            if (_disposed)
                return;
            _disposed = true;
            LiveMpvMethods.okp_session_render_destroy(_pointer);
            Release();
        }
    }

    private nint Pointer
    {
        get
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            return _pointer;
        }
    }

    private Lock Enter()
    {
        SessionCallbacks.RequireSessionCallsAllowed();
        return _gate;
    }

    private void Release()
    {
        _update.Free();
        Volatile.Write(ref _session.Rendering, 0);
        _session.DangerousRelease();
    }
}

internal sealed record SessionConfigDocument(
    int SchemaVersion, SessionApp App, string DataDir, string ConfigDir, string CacheDir, string? Hwdec,
    IReadOnlyList<SessionOption> MpvOptions, IReadOnlyList<string> ShellCommands);

internal sealed record SessionReply(int SchemaVersion, JsonElement Result);

internal sealed record SessionEventBatch(int SchemaVersion, IReadOnlyList<JsonElement> Events);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(StrictStringConverter), typeof(SnakeCaseEnumConverter<SessionPlatform>)])]
[JsonSerializable(typeof(SessionConfigDocument))]
[JsonSerializable(typeof(SessionReply))]
[JsonSerializable(typeof(SessionEventBatch))]
internal sealed partial class SessionJson : JsonSerializerContext;
