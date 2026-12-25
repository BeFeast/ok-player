using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using OpenTK.Graphics.OpenGL;
using OkPlayer.Mpv;
using OkPlayer.Mpv.Interop;
using OkPlayer.Render.Interop;
using WinRT;

namespace OkPlayer.Render;

/// <summary>
/// The single video plane. Hosts a SwapChainPanel and drives the libmpv render loop on the UI thread
/// (composition cadence). Owns the MpvContext, so it is also the playback engine the chrome talks to.
/// </summary>
public sealed class MpvVideoPanel : ContentControl, IDisposable
{
    private SwapChainPanel? _panel;
    private GlInteropDevice? _device;
    private VideoSwapChain? _swapChain;
    private MpvContext? _mpv;
    private MpvRenderContext? _render;

    private bool _initialized;
    private bool _initializing;
    private bool _disposed;
    private bool _renderingHooked;
    private volatile bool _forceRender;
    private bool _skipFailed;  // it has been logged
    private int _updateQueued; // 1 while an answer to the engine waits for its turn on the UI thread
    private TimeSpan _lastRenderTime = TimeSpan.FromSeconds(-1);
    // Reply ids are shared across this ONE MpvContext (the VM attaches to the same engine): keep them distinct
    // from PlayerViewModel.SeekReply (= 2) or a reply is read as the wrong command's completion.
    private const ulong ScreenshotReply = 1;
    private const ulong ClipboardReply = 3;
    private const ulong SubtitleAddReply = 4;

    /// <summary>Raised (on the event thread) when a screenshot has finished saving successfully.</summary>
    public event EventHandler? ScreenshotSaved;

    /// <summary>The underlying libmpv context — the engine the OSC / panels command. Null until initialized.</summary>
    public MpvContext? Engine => _mpv;

    /// <summary>Raised once the engine + render context are ready.</summary>
    public event EventHandler? EngineReady;

    /// <summary>Raised when the <c>Loaded</c>-time engine init fails (e.g. no OpenGL / WGL_NV_DX_interop
    /// on this machine, #653). A XAML event handler has no caller to catch a throw — an unhandled
    /// exception there kills the process with 0xC000027B — so the failure is surfaced as an event
    /// for the host to report instead of crashing.</summary>
    public event EventHandler<Exception>? EngineInitFailed;

    /// <summary>The exception from the most recent failed engine init; null once init succeeds.
    /// Lets hosts distinguish "engine unavailable on this machine" from an ordinary open failure.</summary>
    public Exception? EngineInitFailure { get; private set; }

    /// <summary>Optional diagnostic sink for the render-init breadcrumbs — the host (App) points it at the file
    /// logger so a hang inside GL/D3D/libmpv init (which throws nothing) is still pinned to its last step.
    /// Static so it can be set before any panel is constructed; null = no-op.</summary>
    public static Action<string>? Diagnostics;

    /// <summary>Optional sink for mpv's own log messages (level, prefix, text) — routed to the file logger so an
    /// engine warning/error around a freeze is captured. Set by the host before the panel loads.</summary>
    public static Action<string, string, string>? MpvLogMessage;

    private static void Diag(string s) { try { Diagnostics?.Invoke(s); } catch { } }

    private static void LogMpv(string level, string prefix, string text)
    {
        try { MpvLogMessage?.Invoke(level, prefix, text); } catch { }
    }

    public MpvVideoPanel()
    {
        HorizontalContentAlignment = HorizontalAlignment.Stretch;
        VerticalContentAlignment = VerticalAlignment.Stretch;
        IsTabStop = false;
        Loaded += (_, _) =>
        {
            try { EnsureInitialized(); }
            catch (Exception ex) { EngineInitFailed?.Invoke(this, ex); } // already logged + rolled back
        };
        Unloaded += (_, _) => Dispose();
        SizeChanged += OnSizeChanged;
    }

    /// <summary>Create the GL/D3D device, swap-chain host, and libmpv engine. Idempotent.</summary>
    public void EnsureInitialized()
    {
        if (_disposed || _initialized || _initializing)
            return;
        _initializing = true; // UI-thread callbacks can re-enter during native and XAML construction

        try
        {
            Diag("render init: creating GL interop device (WGL_NV_DX_interop)");
            _device = new GlInteropDevice();
            if (_disposed) return;

            Diag("render init: creating SwapChainPanel");
            _panel = new SwapChainPanel();
            _panel.CompositionScaleChanged += (_, _) => UpdateSwapChainSize();
            Content = _panel;
            if (_disposed) return;

            Diag("render init: creating mpv context");
            _mpv = new MpvContext();
            _mpv.CommandReply += OnCommandReply;   // clear the screenshot render-yield as soon as it finishes
            // Route mpv's own log messages to the host's logger (engine warnings around a freeze are gold).
            _mpv.LogMessageReceived += (lvl, prefix, text) =>
            {
                LogMpv(lvl.ToString(), prefix, text);
            };
            _mpv.SetOption("vo", "libmpv");        // mandatory: the render API drives output
            _mpv.SetOption("hwdec", HardwareDecoding ? "auto-safe" : "no"); // hw decode (Settings -> Video)
            _mpv.SetOption("keep-open", "yes");     // hold the last frame instead of closing on EOF
            // Don't promote an audio file's embedded cover art to a video track. Routing that single still
            // frame through the libmpv render API freezes the UI (the app shows its own now-playing card for
            // audio instead). Without this, a flac/mp3 with album art opens, starts playing, then hangs.
            _mpv.SetOption("audio-display", "no");
            _mpv.SetOption("volume-max", "130");    // allow the PRD volume boost (>100%)
            _mpv.SetOption("osc", "no");            // we draw our own on-screen controls
            _mpv.SetOption("input-default-bindings", "no"); // the app owns the keyboard map
            string pictures = System.Environment.GetFolderPath(System.Environment.SpecialFolder.MyPictures);
            if (!string.IsNullOrEmpty(pictures))
                _mpv.SetOption("screenshot-directory", pictures);
            Diag("render init: applying user mpv.conf (reads %APPDATA%\\OkPlayer\\mpv.conf)");
            ApplyUserConfig(_mpv); // power-user escape hatch — applied last so it can override the soft defaults above
            _mpv.SetOption("title", "OK Player"); // after it: libmpv tells the volume mixer this, else the name of the film
            Diag("render init: mpv_initialize");
            _mpv.Initialize();
            _mpv.KeepChoicesToTheirFile();
            if (_disposed) return;
            _mpv.RequestLogMessages(OkPlayer.Mpv.Interop.MpvLogLevel.Warn); // surface engine warnings/errors into the log
            // EnsureInitialized runs on the UI thread (Loaded), which is also where the render loop drives mpv.
            // Arm the debug guard so any blocking mpv call mistakenly issued on this thread fails fast.
            _mpv.MarkRenderThread();

            Diag("render init: creating render context (GL)");
            _render = new MpvRenderContext(_mpv, GlInteropDevice.GetProcAddress);
            var dispatcher = DispatcherQueue; // the callback comes on threads of the engine
            _render.SetUpdateCallback(() =>
            {
                _forceRender = true;
                if (Interlocked.Exchange(ref _updateQueued, 1) == 0 && !dispatcher.TryEnqueue(AnswerEngine))
                    Volatile.Write(ref _updateQueued, 0);
            });
            if (_disposed) return;

            // SizeChanged often fires before Loaded (before the device existed), so create the swap
            // chain now that the control is laid out; CompositionScaleChanged corrects DPI later.
            if (HasRenderableSize)
            {
                Diag("render init: creating swap chain");
                TryCreateSwapChain();
            }

            if (_disposed) return;
            HookRendering();
            _initialized = true;
            EngineInitFailure = null;
            Diag("render init: done (engine ready)");
            EngineReady?.Invoke(this, EventArgs.Empty);
        }
        catch (Exception) when (_disposed)
        {
            // Closing during Loaded abandons init. Do not report a driver failure to a closing window.
        }
        catch (Exception ex)
        {
            // A subcomponent ctor failed (no WGL_NV_DX_interop, missing libmpv-2.dll, …). Roll back so
            // a later retry re-initializes instead of returning early into a null engine.
            Diag("render init FAILED: " + ex);
            EngineInitFailure = ex;
            _initialized = false;
            throw;
        }
        finally
        {
            _initializing = false;
            if (_disposed || !_initialized)
                TeardownEngine();
        }
    }

    /// <summary>Use hardware video decoding (auto-safe) vs software. Read at engine init; the host sets it
    /// from user settings before the panel loads. Applied per engine, so it takes effect on restart.</summary>
    public static bool HardwareDecoding { get; set; } = true;

    /// <summary>The power-user escape-hatch config: mpv.conf-style <c>key=value</c> lines applied to the
    /// engine at startup. Lives next to the other OkPlayer state so it's easy to find and hand-edit.</summary>
    public static string UserConfigPath => System.IO.Path.Combine(
        System.Environment.GetFolderPath(System.Environment.SpecialFolder.ApplicationData), "OkPlayer", "mpv.conf");

    // Options the user must not override — they'd break video output, the on-screen controls, the app's
    // keyboard ownership, or open a remote-control / logging surface. The loader group
    // (include / script / scripts / load-scripts) is blocked too: it can pull in another config or run
    // arbitrary Lua/JS, so a copy-pasted mpv.conf can't turn the escape hatch into code execution.
    private static readonly System.Collections.Generic.HashSet<string> ProtectedOptions =
        new(System.StringComparer.OrdinalIgnoreCase)
        {
            "vo", "osc", "input-default-bindings", "config", "config-dir", "input-conf",
            "input-ipc-server", "terminal", "msg-level", "wid", "log-file",
            "include", "script", "scripts", "load-scripts", "scripts-dir",
        };

    /// <summary>True when <paramref name="key"/> is an engine-critical option the escape hatch must not
    /// override (video output, the OSC, the keyboard map, the config-loader / scripting surface). Trimmed and
    /// case-insensitive, matching how <see cref="ApplyUserConfig"/> tests each line. Exposed so the
    /// Settings → Advanced editor can flag a row the loader will silently skip (App references Render).</summary>
    public static bool IsProtectedOption(string key) =>
        !string.IsNullOrWhiteSpace(key) && ProtectedOptions.Contains(key.Trim());

    private static void ApplyUserConfig(MpvContext mpv)
    {
        try
        {
            if (!System.IO.File.Exists(UserConfigPath))
                return;
            foreach (string rawLine in System.IO.File.ReadAllLines(UserConfigPath))
            {
                string line = rawLine.Trim();
                if (line.Length == 0 || line[0] == '#')
                    continue;
                int eq = line.IndexOf('=');
                string key = (eq >= 0 ? line[..eq] : line).Trim();
                string val = eq >= 0 ? line[(eq + 1)..].Trim() : "yes";
                if (key.Length == 0 || ProtectedOptions.Contains(key))
                    continue;
                try { mpv.SetOption(key, val); }
                catch { /* skip an unknown/invalid option rather than fail to start */ }
            }
        }
        catch { /* the escape hatch is best-effort; never block startup on it */ }
    }

    private double ScaleX => _panel is { CompositionScaleX: > 0 } ? _panel.CompositionScaleX : 1.0;
    private double ScaleY => _panel is { CompositionScaleY: > 0 } ? _panel.CompositionScaleY : 1.0;

    // True only when both physical-pixel dimensions are at least 1px, so a fractional logical size
    // (0 &lt; w &lt; 1) during layout/animation can't truncate to a zero-sized swap chain.
    private bool HasRenderableSize => (int)(ActualWidth * ScaleX) >= 1 && (int)(ActualHeight * ScaleY) >= 1;

    private void HookRendering()
    {
        if (_renderingHooked)
            return;
        CompositionTarget.Rendering += OnRendering;
        _renderingHooked = true;
    }

    private void OnSizeChanged(object sender, SizeChangedEventArgs e)
    {
        if (_disposed || _device == null || !HasRenderableSize)
            return;
        if (_swapChain == null)
            TryCreateSwapChain();
        else
            UpdateSwapChainSize();
    }

    private void TryCreateSwapChain()
    {
        if (_swapChain != null || _device == null || _panel == null || !HasRenderableSize)
            return;
        _swapChain = new VideoSwapChain(_device, (int)ActualWidth, (int)ActualHeight, ScaleX, ScaleY);
        _panel.As<ISwapChainPanelNative>().SetSwapChain(_swapChain.SwapChainHandle);
        _forceRender = true;
    }

    private void UpdateSwapChainSize()
    {
        if (_disposed || _swapChain == null || _panel == null)
            return;
        _swapChain.UpdateSize((int)ActualWidth, (int)ActualHeight, ScaleX, ScaleY);
        _forceRender = true;
    }

    private void OnRendering(object? sender, object e)
    {
        var args = (RenderingEventArgs)e;
        if (_lastRenderTime == args.RenderingTime) // dedupe duplicate composition ticks
            return;
        _lastRenderTime = args.RenderingTime;
        Draw();
    }

    /// <summary>The engine has asked for the render thread, which this is. It may be the decoder that waits, and the player
    /// core for the decoder, so this waits neither for the next composition tick, which a window out of sight may not get,
    /// nor for the video to be on screen.</summary>
    private void AnswerEngine()
    {
        Volatile.Write(ref _updateQueued, 0); // first: what it asks from here on is asked anew
        if (!_disposed && _render is { } render)
            Update(render);
    }

    /// <returns>Whether there is a new frame to draw.</returns>
    private bool Update(MpvRenderContext render)
    {
        bool hasFrame = (render.Update() & MpvRenderUpdateFlag.Frame) != 0;
        if (!hasFrame || _swapChain != null)
            return hasFrame;
        // The video page has not been shown yet. The first swap chain draws the last frame that was taken here.
        if (render.Skip() is { } error && !_skipFailed)
        {
            _skipFailed = true; // once: it would be the same for every frame
            LogMpv("Error", "render", $"a frame out of sight was not skipped, so the engine waits 200 ms for each: {error}");
        }
        render.ReportSwap();
        return false;
    }

    private void Draw()
    {
        if (_disposed || _render == null)
            return;

        bool hasFrame = Update(_render);
        if (_swapChain == null || (!hasFrame && !_forceRender))
            return;
        _forceRender = false;

        if (!_swapChain.Begin())
            return; // interop acquire failed (device removed / resize race) — skip this frame
        // Clear to OPAQUE black: the SwapChainPanel composites over the window backdrop (Mica), so any pixel
        // mpv doesn't cover (e.g. a 1px row at the window's top edge in fullscreen) must be opaque black, not
        // transparent — otherwise the light Mica shows through as a white hairline.
        GL.ClearColor(0f, 0f, 0f, 1f);
        GL.Clear(ClearBufferMask.ColorBufferBit | ClearBufferMask.DepthBufferBit);
        _render.Render(_swapChain.GLFrameBufferHandle, _swapChain.BufferWidth, _swapChain.BufferHeight);
        _swapChain.End();
        _render.ReportSwap();
    }

    // ---------- playback API (thin pass-through to the engine) ----------

    /// <param name="options">See <see cref="MpvContext.Loadfile"/>.</param>
    public void Open(string pathOrUrl, string? options = null)
    {
        EnsureInitialized();
        if (!_disposed) _mpv?.Loadfile(pathOrUrl, options);
    }

    /// <summary>Take a screenshot to the screenshot directory. <paramref name="includeSubtitles"/> uses mpv's
    /// "subtitles" mode (decoded frame + rendered subtitles) instead of the bare "video" frame. Fire-and-forget:
    /// the async command runs while the render loop keeps driving the pipeline (a paused/yielded render with
    /// vo=libmpv would starve the grab and it would never land), and ScreenshotSaved fires on success.
    /// Returns false only if no engine is loaded.</summary>
    public bool Screenshot(bool includeSubtitles = false)
    {
        if (_mpv is not { } mpv)
            return false;
        try
        {
            mpv.CommandAsync(ScreenshotReply, "screenshot", includeSubtitles ? "subtitles" : "video");
            return true;
        }
        catch (MpvException)
        {
            return false;
        }
    }

    /// <summary>Grab the current frame to <paramref name="path"/> (so the caller can copy it to the clipboard).
    /// Raises <see cref="ScreenshotForClipboard"/> when the reply confirms the file is written; the caller owns
    /// the path it passed, so no path is tracked here (a fresh grab can't strand a prior one's state).</summary>
    public bool ScreenshotToClipboard(string path, bool includeSubtitles = false)
    {
        if (_mpv is not { } mpv)
            return false;
        try
        {
            mpv.CommandAsync(ClipboardReply, "screenshot-to-file", path, includeSubtitles ? "subtitles" : "video");
            return true;
        }
        catch (MpvException)
        {
            return false;
        }
    }

    /// <summary>Raised (on the event thread) for EVERY submitted clipboard grab — the bool is whether it wrote
    /// the file. Fires even on failure so the caller can keep its per-grab bookkeeping (one submit ↔ one reply)
    /// in sync; a failed reply would otherwise strand the caller's queued path.</summary>
    public event EventHandler<bool>? ScreenshotForClipboard;

    /// <summary>Load an external subtitle file and select it. Returns true if the command was submitted;
    /// <see cref="SubtitleAdded"/> then fires with whether mpv actually loaded it (a corrupt/unsupported
    /// file fails), so the caller can report success vs failure accurately rather than assuming success.</summary>
    /// <param name="select">Show it too.</param>
    public bool AddSubtitle(string path, bool select = true)
    {
        if (_mpv is not { } mpv)
            return false;
        try
        {
            mpv.CommandAsync(SubtitleAddReply, "sub-add", path, select ? "select" : "auto");
            return true;
        }
        catch (MpvException)
        {
            return false;
        }
    }

    /// <summary>Raised (on the event thread) for EVERY submitted sub-add — the bool is whether mpv loaded
    /// the file. Fires even on failure so the caller's one-submit-one-reply bookkeeping stays in sync.</summary>
    public event EventHandler<bool>? SubtitleAdded;

    private void OnCommandReply(ulong id, bool success)
    {
        if (id == ScreenshotReply && success)
            ScreenshotSaved?.Invoke(this, EventArgs.Empty);
        else if (id == ClipboardReply)
            ScreenshotForClipboard?.Invoke(this, success);
        else if (id == SubtitleAddReply)
            SubtitleAdded?.Invoke(this, success);
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        // A re-entrant close must let each constructor publish its handle before we release it.
        // EnsureInitialized's finally owns rollback in that case, even if construction throws.
        if (!_initializing) TeardownEngine();
    }

    /// <summary>Tear down the engine + GL/D3D resources in dependency order. Every field is
    /// null-checked, so this is safe to call partially and doubles as failed-init rollback.</summary>
    private void TeardownEngine()
    {
        Diag("render teardown: stopping rendering");
        if (_renderingHooked)
        {
            CompositionTarget.Rendering -= OnRendering; // stop the render loop before freeing resources
            _renderingHooked = false;
        }
        Diag("render teardown: releasing render context");
        _render?.Dispose();        // free the mpv render context (GL context still current)
        _render = null;
        Diag("render teardown: releasing swap chain");
        _swapChain?.Dispose();     // release the swap chain COM object + GL framebuffer
        _swapChain = null;
        // The UI thread owns GL teardown. On final close it is safe to wait here for the
        // event pump (up to 5 s). MpvContext retains the handle if the pump cannot join.
        Diag("render teardown: terminating mpv");
        _mpv?.Dispose();           // terminate libmpv
        _mpv = null;
        Diag("render teardown: releasing interop device");
        _device?.Dispose();        // release the D3D device + close the WGL_NV_DX_interop device
        _device = null;
        _lastRenderTime = TimeSpan.FromSeconds(-1);
        Diag("render teardown: done");
        // The static shared GL context/window is intentionally retained (single-window app).
    }
}
