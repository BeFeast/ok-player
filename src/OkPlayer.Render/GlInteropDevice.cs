using OpenTK;
using OpenTK.Graphics.Wgl;
using OpenTK.Windowing.Common;
using OpenTK.Windowing.Desktop;
using OpenTK.Windowing.GraphicsLibraryFramework;
using Silk.NET.Core.Native;
using Silk.NET.Direct3D11;
using Silk.NET.DXGI;

namespace OkPlayer.Render;

/// <summary>
/// Owns the D3D11 device/factory and the process-wide shared OpenGL context, and bridges them with
/// WGL_NV_DX_interop (wglDXOpenDeviceNV). The GL context is made current on the constructing thread
/// (the UI thread) and all GL + mpv_render calls must run on that thread.
/// </summary>
internal sealed unsafe class GlInteropDevice : IDisposable
{
    private static IGraphicsContext? s_sharedContext;
    private static IBindingsContext? s_sharedBindings;
    // The hidden GLFW window owns the WGL context; keep it alive for the process lifetime so the GC
    // can't finalize it out from under the stored context pointer.
    private static NativeWindow? s_sharedWindow;

    private bool _disposed;

    public IntPtr DxFactory { get; }
    public IntPtr DxDevice { get; }
    public IntPtr DxDeviceContext { get; }
    public IntPtr GlDevice { get; }

    // First GL/interop capability failure (no OpenGL driver, no WGL_NV_DX_interop). GL support cannot
    // appear mid-process, so later construction attempts rethrow this immediately instead of building
    // and tearing down another D3D11 device/factory per attempt (#653).
    private static Exception? s_glUnavailable;

    public GlInteropDevice()
    {
        if (s_glUnavailable is { } unavailable)
            throw new NotSupportedException(unavailable.Message, unavailable);

        IDXGIFactory2* factory = null;
        ID3D11Device* device = null;
        ID3D11DeviceContext* deviceContext = null;

        try
        {
            {
                Guid guid = typeof(IDXGIFactory2).GUID;
                int hr = DXGI.GetApi(null).CreateDXGIFactory2(0, &guid, (void**)&factory);
                if (hr < 0 || factory == null)
                    throw new InvalidOperationException($"CreateDXGIFactory2 failed (0x{hr:X8}).");
            }
            {
                var flags = CreateDeviceFlag.BgraSupport | CreateDeviceFlag.VideoSupport;
                int hr = D3D11.GetApi(null).CreateDevice(
                    null, D3DDriverType.Hardware, 0, (uint)flags, null, 0, D3D11.SdkVersion,
                    &device, null, &deviceContext);
                if (hr < 0 || device == null)
                    throw new InvalidOperationException($"D3D11CreateDevice failed (0x{hr:X8}).");
            }

            DxFactory = (IntPtr)factory;
            DxDevice = (IntPtr)device;
            DxDeviceContext = (IntPtr)deviceContext;

            try
            {
                EnsureSharedGlContext();
            }
            catch (Exception ex)
            {
                // GLFW couldn't create a WGL context: no usable OpenGL on this machine. Wrap in the
                // same exception type as the interop-missing case below so hosts can classify a GL
                // capability failure without referencing OpenTK types.
                var wrapped = new NotSupportedException(
                    "This machine's graphics driver has no usable OpenGL support (WGL context creation failed). " +
                    "An ANGLE/EGL fallback backend is required on such machines.", ex);
                s_glUnavailable = wrapped;
                throw wrapped;
            }

            GlDevice = Wgl.DXOpenDeviceNV((IntPtr)device);
            if (GlDevice == IntPtr.Zero)
            {
                var ex = new NotSupportedException(
                    "WGL_NV_DX_interop is unavailable on this GPU/driver (wglDXOpenDeviceNV returned null). " +
                    "An ANGLE/EGL fallback backend is required on such machines.");
                s_glUnavailable = ex;
                throw ex;
            }
        }
        catch
        {
            // Construction failed partway: the half-built instance is discarded and Dispose() will
            // never run on it, so release any native objects acquired in locals before rethrowing.
            if (GlDevice != IntPtr.Zero) Wgl.DXCloseDeviceNV(GlDevice);
            if (deviceContext != null) deviceContext->Release();
            if (device != null) device->Release();
            if (factory != null) factory->Release();
            throw;
        }
    }

    /// <summary>GL function-pointer loader handed to libmpv's render API.</summary>
    public static IntPtr GetProcAddress(string name) => s_sharedBindings?.GetProcAddress(name) ?? IntPtr.Zero;

    private static void EnsureSharedGlContext()
    {
        if (s_sharedContext != null)
            return;

        var settings = NativeWindowSettings.Default;
        settings.StartFocused = false;
        settings.StartVisible = false;
        settings.NumberOfSamples = 0;
        settings.APIVersion = new Version(4, 6);
        settings.Flags = ContextFlags.Offscreen;
        settings.Profile = ContextProfile.Compatability; // OpenTK's spelling; matches the 4.6 compat ask
        settings.WindowBorder = WindowBorder.Hidden;
        settings.WindowState = WindowState.Minimized;

        s_sharedWindow = new HiddenGlWindow(settings); // hidden GLFW window + real WGL context; kept alive

        s_sharedBindings = new GLFWBindingsContext();
        Wgl.LoadBindings(s_sharedBindings); // load WGL extension entry points (incl. NV_DX_interop)

        s_sharedContext = s_sharedWindow.Context;
        s_sharedContext.MakeCurrent();
    }

    /// <summary>Release the per-instance D3D device/factory/context and close the WGL_NV_DX_interop
    /// device. The process-wide shared GL context/window is intentionally retained.</summary>
    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;

        if (GlDevice != IntPtr.Zero)
            Wgl.DXCloseDeviceNV(GlDevice);
        if (DxDeviceContext != IntPtr.Zero)
            ((ID3D11DeviceContext*)DxDeviceContext)->Release();
        if (DxDevice != IntPtr.Zero)
            ((ID3D11Device*)DxDevice)->Release();
        if (DxFactory != IntPtr.Zero)
            ((IDXGIFactory2*)DxFactory)->Release();
    }
}
