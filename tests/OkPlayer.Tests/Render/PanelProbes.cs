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
        public double ActualWidth => 100;
        public double ActualHeight => 100;
        public event EventHandler? Loaded, Unloaded;
        public event Action<object, SizeChangedEventArgs> SizeChanged { add { } remove { } }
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

namespace Microsoft.UI.Xaml.Media
{
    public class RenderingEventArgs { public TimeSpan RenderingTime { get; } }
    public static class CompositionTarget
    {
        public static readonly List<string> Trace = [];
        public static event Action<object?, object> Rendering
        {
            add => Trace.Add("start");
            remove => Trace.Add("stop");
        }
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
        public event Action<ulong, bool> CommandReply { add { } remove { } }
        public event Action<MpvLogLevel, string, string> LogMessageReceived { add { } remove { } }
        public void SetOption(string key, string value) { }
        public void SetProperty(string key, bool value) { }
        public void CommandAsync(ulong token, params string[] args) { }
        public void Initialize() { }
        public void MarkRenderThread() { }
        public void RequestLogMessages(MpvLogLevel level) { }
        public void Loadfile(string path) { }
        public void Dispose() => CompositionTarget.Trace.Add("mpv");
    }

    public sealed class MpvRenderContext : IDisposable
    {
        public MpvRenderContext(MpvContext engine, Func<string, IntPtr> resolve) { }
        public void SetUpdateCallback(Action onUpdate) { }
        public MpvRenderUpdateFlag Update() => default;
        public void Render(int handle, int width, int height) { }
        public void ReportSwap() { }
        public void Dispose() => CompositionTarget.Trace.Add("render");
    }
}
