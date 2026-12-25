// Narrow test doubles for the WinUI/native boundaries of the linked production MpvVideoPanel.
// No lifecycle decisions here. The panel owns all subscriptions, initialization and disposal.
using Microsoft.UI.Xaml.Media;
using OkPlayer.Mpv.Interop;

namespace Microsoft.UI.Xaml
{
    public enum HorizontalAlignment { Stretch }
    public enum VerticalAlignment { Stretch }
    public class SizeChangedEventArgs : EventArgs;
}

namespace Microsoft.UI.Xaml.Controls
{
    public class ContentControl
    {
        public HorizontalAlignment HorizontalContentAlignment { get; set; }
        public VerticalAlignment VerticalContentAlignment { get; set; }
        public bool IsTabStop { get; set; }
        public object? Content { get; set; }
        public double ActualWidth { get; private set; } = 100;
        public double ActualHeight { get; private set; } = 100;
        public Microsoft.UI.Dispatching.DispatcherQueue DispatcherQueue { get; } = new();
        public event EventHandler? Loaded, Unloaded;
        public event Action<object, SizeChangedEventArgs>? SizeChanged;
        public void Resize(double width, double height)
        {
            (ActualWidth, ActualHeight) = (width, height);
            SizeChanged?.Invoke(this, new SizeChangedEventArgs());
        }
        public void RaiseLoaded() => Loaded?.Invoke(this, EventArgs.Empty);
        public void RaiseUnloaded() => Unloaded?.Invoke(this, EventArgs.Empty);
    }

    public class SwapChainPanel : OkPlayer.Render.Interop.ISwapChainPanelNative
    {
        public double CompositionScaleX => 1;
        public double CompositionScaleY => 1;
        public event EventHandler CompositionScaleChanged { add { } remove { } }
        public void SetSwapChain(IntPtr handle) { }
    }
}

namespace Microsoft.UI.Dispatching
{
    /// <summary>Work for the UI thread, until the test lets it run.</summary>
    public class DispatcherQueue
    {
        private readonly Queue<Action> _work = [];
        public int Waiting { get { lock (_work) return _work.Count; } }
        public bool TryEnqueue(Action work)
        {
            lock (_work)
                _work.Enqueue(work);
            return true;
        }
        public void RunNext()
        {
            Action work;
            lock (_work)
                work = _work.Dequeue();
            work();
        }
    }
}

namespace Microsoft.UI.Xaml.Media
{
    public class RenderingEventArgs { public TimeSpan RenderingTime { get; init; } }
    public static class CompositionTarget
    {
        public static readonly List<string> Trace = [];
        public static event Action<object?, object> Rendering
        {
            add { Trace.Add("start"); _rendering += value; }
            remove { Trace.Add("stop"); _rendering -= value; }
        }
        private static Action<object?, object>? _rendering;
        private static int _ticks;
        public static void Tick() =>
            _rendering?.Invoke(null, new RenderingEventArgs { RenderingTime = TimeSpan.FromMilliseconds(16 * ++_ticks) });
    }
}

namespace WinRT
{
    public static class Cast { public static T As<T>(this object obj) => (T)obj; }
}

namespace OpenTK.Graphics.OpenGL
{
    public enum ClearBufferMask { ColorBufferBit, DepthBufferBit }
    public static class GL
    {
        public static void ClearColor(float r, float g, float b, float a) { }
        public static void Clear(ClearBufferMask mask) { }
    }
}

namespace OkPlayer.Render.Interop
{
    public interface ISwapChainPanelNative { void SetSwapChain(IntPtr handle); }
}

namespace OkPlayer.Render
{
    internal sealed class GlInteropDevice : IDisposable
    {
        public static Action? OnCreate;
        public GlInteropDevice() => OnCreate?.Invoke();
        public static IntPtr GetProcAddress(string name) => default;
        public void Dispose() => CompositionTarget.Trace.Add("device");
    }

    internal sealed class VideoSwapChain : IDisposable
    {
        public VideoSwapChain(GlInteropDevice device, int w, int h, double sx, double sy) { }
        public IntPtr SwapChainHandle => default;
        public int GLFrameBufferHandle => 0;
        public int BufferWidth => 100;
        public int BufferHeight => 100;
        public void UpdateSize(int w, int h, double sx, double sy) { }
        public bool Begin() => true;
        public void End() { }
        public void Dispose() => CompositionTarget.Trace.Add("swap");
    }
}

namespace OkPlayer.Mpv.Interop
{
    public enum MpvLogLevel { Warn }
    public enum MpvRenderUpdateFlag { Frame = 1 }
}

namespace OkPlayer.Mpv
{
    public class MpvException : Exception;
    public sealed class MpvContext : IDisposable
    {
        public event EventHandler? FileLoaded, PlaybackRestart;
        public event EventHandler EndFile { add { } remove { } }

        /// <summary>Told of every call that a decoder without a window gets, on the thread of that call.</summary>
        public static Action<string>? OnCall;

        public MpvContext() => OnCall?.Invoke("create");

        /// <summary>A decoder that does at once what it is told.</summary>
        public void Command(params string[] args)
        {
            OnCall?.Invoke(args[0]);
            if (args[0] == "loadfile")
                FileLoaded?.Invoke(this, EventArgs.Empty);
            else if (args[0] == "seek")
                PlaybackRestart?.Invoke(this, EventArgs.Empty);
            else if (args[0] == "screenshot-to-file")
                File.WriteAllText(args[1], "picture");
        }

        public double? GetPropertyDouble(string name)
        {
            OnCall?.Invoke(name);
            return 100;
        }

        public event Action<ulong, bool> CommandReply { add { } remove { } }
        public event Action<MpvLogLevel, string, string> LogMessageReceived { add { } remove { } }
        /// <summary>The options of the one that was made last, as they stood when it was initialized.</summary>
        public static Dictionary<string, string> Options { get; private set; } = [];
        private readonly Dictionary<string, string> _options = [];
        public void SetOption(string key, string value) => _options[key] = value;
        public void SetProperty(string key, bool value) { }
        public void CommandAsync(ulong token, params string[] args) { }
        public void Initialize() => Options = new(_options);
        public void MarkRenderThread() { }
        public void RequestLogMessages(MpvLogLevel level) { }
        public void Loadfile(string path, string? options = null) { }
        public void KeepChoicesToTheirFile() { }
        public void Dispose() => CompositionTarget.Trace.Add("mpv");
    }

    public sealed class MpvRenderContext : IDisposable
    {
        private Action? _onUpdate;
        private bool _frame;

        /// <summary>The one that was made last.</summary>
        public static MpvRenderContext? Last { get; private set; }

        /// <summary>What the panel did, in order.</summary>
        public List<string> Calls { get; } = [];

        /// <summary>Runs inside the next update.</summary>
        public Action? During { get; set; }

        public MpvRenderContext(MpvContext engine, Func<string, IntPtr> resolve) => Last = this;
        public void SetUpdateCallback(Action onUpdate) => _onUpdate = onUpdate;

        /// <summary>The engine wants the render thread.</summary>
        public void Asks(bool frame)
        {
            _frame |= frame;
            _onUpdate!();
        }

        public MpvRenderUpdateFlag Update()
        {
            Calls.Add("update");
            var during = During;
            During = null;
            during?.Invoke();
            return _frame ? MpvRenderUpdateFlag.Frame : default;
        }

        public void Render(int handle, int width, int height) => Take("render");
        /// <summary>What the engine says to a skipped frame. Null when it did it.</summary>
        public string? SkipError { get; set; }

        public string? Skip()
        {
            Take("skip");
            return SkipError;
        }
        private void Take(string how)
        {
            _frame = false;
            Calls.Add(how);
        }
        public void ReportSwap() => Calls.Add("swap");
        public void Dispose() => CompositionTarget.Trace.Add("render");
    }
}
