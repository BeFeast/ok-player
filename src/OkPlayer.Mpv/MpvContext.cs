using System.Runtime.InteropServices;
using OkPlayer.Mpv.Interop;

namespace OkPlayer.Mpv;

/// <summary>
/// Managed wrapper around a libmpv core handle: lifecycle, options/commands/properties, property
/// observation, and a background event pump. UI-agnostic — events are raised on the pump thread,
/// so consumers must marshal to their UI dispatcher.
/// </summary>
public sealed class MpvContext : IDisposable
{
    private MpvHandle _handle;
    private Thread? _eventThread;
    private volatile bool _disposed;
    private static int _running;

    /// <summary>How many engines there are in the process, with those that <see cref="Dispose"/> had to leave alone.</summary>
    public static int Running => Volatile.Read(ref _running);

    // Closes the check-then-call gap after IsDown, so that an off-thread caller can't use a freed handle. The event pump is
    // not counted: it blocks in mpv_wait_event(-1), and Dispose joins it before it destroys anything.
    private readonly NativeCalls _calls = new();

    /// <summary>Raised when a file finishes loading (event data has no payload).</summary>
    public event EventHandler? FileLoaded;
    /// <summary>Raised when playback (re)starts after a seek or load.</summary>
    public event EventHandler? PlaybackRestart;
    /// <summary>Raised when the current file ends.</summary>
    public event EventHandler<MpvEndFileReason>? EndFile;
    /// <summary>Raised when mpv is shutting down.</summary>
    public event EventHandler? Shutdown;
    /// <summary>Raised when an observed property changes, with the value parsed from the event itself.
    /// Consumers must use this value rather than calling Get*Property: a synchronous get on the UI
    /// thread can deadlock against a core that is briefly busy (e.g. servicing a screenshot render).</summary>
    public event Action<string, object?>? PropertyChanged;
    /// <summary>Raised for each libmpv log message (level, prefix, text).</summary>
    public event Action<MpvLogLevel, string, string>? LogMessageReceived;
    /// <summary>Raised when an async command (issued via the reply-userdata overload) finishes; the bool is true on success.</summary>
    public event Action<ulong, bool>? CommandReply;

    public MpvContext()
    {
        MpvNative.EnsureResolver();
        _handle = MpvNative.mpv_create();
        if (!_handle.IsValid)
            throw new InvalidOperationException("mpv_create() returned null — libmpv-2.dll could not initialize.");
        Interlocked.Increment(ref _running);
    }

    /// <summary>Point the loader at a bundled libmpv-2.dll. Call before constructing any MpvContext.</summary>
    public static void SetLibraryPath(string path) => MpvNative.SetCustomMpvPath(path);

    public MpvHandle Handle => _handle;

    public void SetOption(string name, string value)
        => MpvException.Check(MpvNative.mpv_set_option_string(_handle, name, value), $"set_option({name})");

    /// <summary>mpv_initialize. Set options (vo, hwdec, …) first, then call this, then create the render context.</summary>
    public void Initialize()
    {
        MpvException.Check(MpvNative.mpv_initialize(_handle), "initialize");
        _eventThread = new Thread(EventLoop) { IsBackground = true, Name = "mpv-events" };
        _eventThread.Start();
    }

    /// <summary>Let native code add a stream protocol to this engine. <paramref name="register"/> gets the raw
    /// <c>mpv_handle*</c> and the address of <c>mpv_stream_cb_add_ro</c>, and says whether it succeeded. The engine
    /// cannot be destroyed meanwhile. Does not wait for the player core, so it is safe on the UI thread.</summary>
    /// <returns>False also when the engine is down.</returns>
    public bool AddStreamProtocol(Func<IntPtr, IntPtr, bool> register)
    {
        if (IsDown || !_calls.TryEnter())
            return false;
        try { return register(_handle.Value, MpvNative.FunctionAddress("mpv_stream_cb_add_ro")); }
        finally { _calls.Exit(); }
    }

    public void RequestLogMessages(MpvLogLevel level)
    {
        string s = level switch
        {
            MpvLogLevel.Fatal => "fatal",
            MpvLogLevel.Error => "error",
            MpvLogLevel.Warn => "warn",
            MpvLogLevel.Info => "info",
            MpvLogLevel.V => "v",
            MpvLogLevel.Debug => "debug",
            MpvLogLevel.Trace => "trace",
            _ => "no",
        };
        MpvNative.mpv_request_log_messages(_handle, s);
    }

    private int _renderThreadId; // 0 = guard off; set (DEBUG only) to the render/UI thread of the main engine

    /// <summary>Mark the calling thread as the render/UI thread. In DEBUG, any later synchronous (blocking)
    /// mpv call from this thread throws — turning the "blocking call on the UI thread" deadlock class into a
    /// deterministic dev-time failure rather than an intermittent freeze. Only the main render engine calls
    /// this; the thumbnail engine never does, so its off-thread reads stay allowed. No-op in Release.</summary>
    [System.Diagnostics.Conditional("DEBUG")]
    public void MarkRenderThread() => _renderThreadId = Environment.CurrentManagedThreadId;

    [System.Diagnostics.Conditional("DEBUG")]
    private void GuardBlockingCall(string op)
    {
        if (_renderThreadId != 0 && Environment.CurrentManagedThreadId == _renderThreadId)
            throw new InvalidOperationException(
                $"Blocking mpv call '{op}' on the render/UI thread can deadlock a briefly-busy core. Issue " +
                "commands via CommandAsync, set properties via SetProperty (async), or read off the UI thread.");
    }

    /// <summary>True once the engine is torn down (or its handle invalid). Public calls short-circuit on it
    /// so a command/read racing disposal — e.g. an off-thread property read still in flight when the view
    /// unloads — can't pass a freed mpv handle to libmpv and crash.</summary>
    private bool IsDown => _disposed || !_handle.IsValid;

    public void Command(params string[] args)
    {
        if (IsDown)
            return;
        GuardBlockingCall("command");
        // mpv_command wants a NULL-terminated argv.
        var argv = new string?[args.Length + 1];
        Array.Copy(args, argv, args.Length);
        argv[args.Length] = null;
        if (!_calls.TryEnter())
            return;
        try
        {
            MpvException.Check(MpvNative.mpv_command(_handle, argv), $"command({string.Join(' ', args)})");
        }
        finally { _calls.Exit(); }
    }

    /// <summary>Fire-and-forget command — does not block the caller. Use for actions that may need a
    /// render to complete (e.g. screenshot), which would deadlock if issued synchronously on the
    /// render thread.</summary>
    public void CommandAsync(params string[] args) => CommandAsync(0, args);

    /// <summary>Async command tagged with <paramref name="replyUserData"/>, echoed back via <see cref="CommandReply"/> when it finishes.</summary>
    public void CommandAsync(ulong replyUserData, params string[] args)
    {
        if (IsDown)
            return;
        var argv = new string?[args.Length + 1];
        Array.Copy(args, argv, args.Length);
        argv[args.Length] = null;
        if (!_calls.TryEnter())
            return;
        try
        {
            MpvException.Check(MpvNative.mpv_command_async(_handle, replyUserData, argv), $"command_async({string.Join(' ', args)})");
        }
        finally { _calls.Exit(); }
    }

    // Async: a synchronous mpv_command("loadfile") blocks the caller until the core accepts it, which
    // DEADLOCKS the UI thread when the core is briefly busy (e.g. encoding an in-flight screenshot, whose
    // completion needs a render the blocked UI thread can no longer drive). Fire it async like screenshots.
    /// <param name="options">Of this file alone, as "name=value,name=value".</param>
    public void Loadfile(string pathOrUrl, string? options = null)
    {
        if (options is null)
            CommandAsync("loadfile", pathOrUrl, "replace");
        else
            CommandAsync("loadfile", pathOrUrl, "replace", "-1", options);
    }

    /// <summary>The tracks that were chosen, the delays and the A-B loop belong to one file, and the next one begins with the
    /// defaults, or with those of the viewer's mpv.conf. Without this they stay for every file after it. The same list as in
    /// <c>okp_session::engine</c>. The list may hold options of theirs, which stay.
    /// Call it once, after <see cref="Initialize"/>.</summary>
    public void KeepChoicesToTheirFile()
    {
        foreach (string option in new[] { "aid", "sid", "secondary-sid", "sub-delay", "audio-delay", "ab-loop-a", "ab-loop-b" })
            CommandAsync("change-list", "reset-on-next-file", "append", option);
    }

    // Property writes go through the async "set" command, never the synchronous mpv_set_property_*: a
    // synchronous write BLOCKS the caller until the core accepts it, which deadlocks the UI thread whenever
    // the core is briefly busy (e.g. encoding an in-flight screenshot). The UI never needs the write's return
    // value — it observes the property change — so fire-and-forget is both safe and the only deadlock-free way.
    public void SetProperty(string name, string value) => CommandAsync("set", name, value);

    public void SetProperty(string name, double value)
        => CommandAsync("set", name, value.ToString(System.Globalization.CultureInfo.InvariantCulture));

    public void SetProperty(string name, bool value) => CommandAsync("set", name, value ? "yes" : "no");

    public string? GetPropertyString(string name)
    {
        if (IsDown)
            return null;
        GuardBlockingCall("get " + name);
        if (!_calls.TryEnter())
            return null;
        try
        {
            IntPtr ptr = MpvNative.mpv_get_property_string_raw(_handle, name);
            if (ptr == IntPtr.Zero)
                return null;
            try { return Marshal.PtrToStringUTF8(ptr); }
            finally { MpvNative.mpv_free(ptr); } // mpv owns the heap string — free it (fixes reference leak)
        }
        finally { _calls.Exit(); }
    }

    public double? GetPropertyDouble(string name)
    {
        if (IsDown)
            return null;
        GuardBlockingCall("get " + name);
        if (!_calls.TryEnter())
            return null;
        try
        {
            return MpvNative.mpv_get_property_double(_handle, name, MpvFormat.Double, out double v) == MpvError.Success ? v : null;
        }
        finally { _calls.Exit(); }
    }

    public long? GetPropertyLong(string name)
    {
        if (IsDown)
            return null;
        GuardBlockingCall("get " + name);
        if (!_calls.TryEnter())
            return null;
        try
        {
            return MpvNative.mpv_get_property_long(_handle, name, MpvFormat.Int64, out long v) == MpvError.Success ? v : null;
        }
        finally { _calls.Exit(); }
    }

    public bool? GetPropertyBool(string name)
    {
        if (IsDown)
            return null;
        GuardBlockingCall("get " + name);
        if (!_calls.TryEnter())
            return null;
        try
        {
            return MpvNative.mpv_get_property_flag(_handle, name, MpvFormat.Flag, out int v) == MpvError.Success ? v != 0 : null;
        }
        finally { _calls.Exit(); }
    }

    public void ObserveProperty(string name, MpvFormat format = MpvFormat.None)
        => MpvException.Check(MpvNative.mpv_observe_property(_handle, 0, name, format), $"observe_property({name})");

    private void EventLoop()
    {
        while (!_disposed)
        {
            IntPtr evPtr = MpvNative.mpv_wait_event(_handle, -1);
            if (evPtr == IntPtr.Zero)
                continue;

            MpvEvent ev = Marshal.PtrToStructure<MpvEvent>(evPtr);
            switch (ev.EventId)
            {
                case MpvEventId.Shutdown:
                    Shutdown?.Invoke(this, EventArgs.Empty);
                    return;
                case MpvEventId.LogMessage:
                    var log = Marshal.PtrToStructure<MpvEventLogMessage>(ev.Data);
                    LogMessageReceived?.Invoke(log.LogLevel, log.Prefix, log.Text);
                    break;
                case MpvEventId.FileLoaded:
                    FileLoaded?.Invoke(this, EventArgs.Empty);
                    break;
                case MpvEventId.EndFile:
                    var end = Marshal.PtrToStructure<MpvEventEndFile>(ev.Data);
                    EndFile?.Invoke(this, end.Reason);
                    break;
                case MpvEventId.PlaybackRestart:
                    PlaybackRestart?.Invoke(this, EventArgs.Empty);
                    break;
                case MpvEventId.CommandReply:
                    CommandReply?.Invoke(ev.ReplyUserData, (int)ev.Error == 0); // mpv error 0 == success
                    break;
                case MpvEventId.PropertyChange:
                    var prop = Marshal.PtrToStructure<MpvEventProperty>(ev.Data);
                    var name = prop.Name;
                    if (name is not null)
                        PropertyChanged?.Invoke(name, ParsePropertyValue(prop));
                    break;
            }
        }
    }

    /// <summary>Read an observed property's value straight from the event payload (valid only during
    /// this event), so consumers never have to call back into mpv on another thread.</summary>
    private static object? ParsePropertyValue(MpvEventProperty prop)
    {
        if (prop.Data == IntPtr.Zero)
            return null;
        return prop.Format switch
        {
            MpvFormat.Double => Marshal.PtrToStructure<double>(prop.Data),
            MpvFormat.Flag => Marshal.ReadInt32(prop.Data) != 0,
            MpvFormat.Int64 => Marshal.ReadInt64(prop.Data),
            MpvFormat.String or MpvFormat.OsdString => Marshal.PtrToStringUTF8(Marshal.ReadIntPtr(prop.Data)),
            _ => null,
        };
    }

    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;
        if (_handle.IsValid)
        {
            MpvNative.mpv_wakeup(_handle); // unblock the pump's mpv_wait_event so it observes _disposed
            bool pumpExited = _eventThread is null || _eventThread.Join(TimeSpan.FromSeconds(5));
            // Only then wait for the reads and commands that other threads have begun: the core still answers them.
            if (pumpExited && _calls.Close(TimeSpan.FromSeconds(5)))
            {
                MpvNative.mpv_terminate_destroy(_handle);
                _handle = default;
                Interlocked.Decrement(ref _running);
            }
            // If the pump or a call is still stuck, leak the handle rather than risk a use-after-free.
        }
    }
}
