using System.Diagnostics;
using System.Runtime.InteropServices;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Video drawn into a real OpenGL context that has no window.</summary>
[Collection(RealEngine.Name)]
public sealed class SessionRendererTests : IDisposable
{
    private const int Width = 64;
    private const int Height = 36;

    private readonly MediaScratch _media = new();

    public void Dispose() => _media.Dispose();

    [OpenGlFact]
    public void Frames_are_drawn_and_reported()
    {
        using var gl = OffscreenGl.TryCreate(Width, Height)!;
        using var due = new AutoResetEvent(false);
        var log = _media.File("mpv.log");
        // Without a window, libmpv's default scalers sometimes draw black for good when the render thread is late
        // for the first frame: they read their weights from a texture. Bilinear ones need none.
        using var session = new Session(SessionTests.Config(_media, new("log-file", log),
            new("scale", "bilinear"), new("dscale", "bilinear"), new("cscale", "bilinear")));
        Exception? refused = null;
        using var renderer = session.CreateRenderer(() =>
        {
            refused ??= Record.Exception(() => session.VideoClick(0));
            due.Set();
        });
        Assert.Throws<InvalidOperationException>(() => session.CreateRenderer(() => { }));

        // The render thread must stay free while the file opens.
        var opening = Task.Run(() => SessionTests.Open(session, _media.Film()));
        Draw(renderer, due, () => opening.IsCompleted && gl.Centre().Red > 200, () => $"red: {gl.Centre()}, {opening.Status}\n{Tail(log)}");
        opening.GetAwaiter().GetResult();
        MediaScratch.AssertRed(gl.Centre());
        Assert.IsType<InvalidOperationException>(refused);

        var seeking = Task.Run(() => SessionTests.Dispatch(
            session, new { seek = new { seconds = 3.0, mode = "absolute", precision = "exact" } }));
        Draw(renderer, due, () => gl.Centre().Blue > 200, () => $"blue: {gl.Centre()}, {seeking.Status}\n{Tail(log)}");
        Assert.True(seeking.GetAwaiter().GetResult().TryGetProperty("accepted", out _));
        MediaScratch.AssertBlue(gl.Centre());

        // A frame is announced unless this thread was too late for it, so go on seeking until one is.
        var announced = false;
        for (var i = 0; i < 50 && !announced; i++)
        {
            var next = Task.Run(() => SessionTests.Dispatch(
                session, new { seek = new { seconds = 1.0 + i % 2, mode = "absolute", precision = "exact" } }));
            for (var wait = 0; wait < 25 && !announced; wait++)
            {
                due.WaitOne(20);
                announced = renderer.Update();
            }
            Assert.True(renderer.Render(Width, Height));
            renderer.ReportSwap();
            next.GetAwaiter().GetResult();
        }
        Assert.True(announced);

        Assert.True(renderer.Render(Width, Height));
        var swaps = renderer.ReportSwap();
        Assert.True(swaps > 1);
        Assert.Equal(swaps + 1, renderer.ReportSwap());
        Assert.Throws<ArgumentOutOfRangeException>("width", () => renderer.Render(0, 1));
        Assert.Throws<ArgumentOutOfRangeException>("height", () => renderer.Render(1, -1));
    }

    [OpenGlFact]
    public void A_renderer_outlives_its_session_and_can_be_replaced()
    {
        using var gl = OffscreenGl.TryCreate(Width, Height)!;
        var session = new Session(SessionTests.Config(_media));
        var first = session.CreateRenderer(() => { });
        first.Dispose();
        first.Dispose();
        Assert.Throws<ObjectDisposedException>(() => first.Update());
        Assert.Throws<ObjectDisposedException>(() => first.Render(1, 1));
        Assert.Throws<ObjectDisposedException>(() => first.ReportSwap());

        var second = session.CreateRenderer(() => { });
        session.Dispose();
        Assert.Throws<ObjectDisposedException>(() => session.VideoClick(0));
        second.Update();
        Assert.Equal(1UL, second.ReportSwap());
        second.Dispose();
    }

    private static void Draw(SessionRenderer renderer, AutoResetEvent due, Func<bool> done, Func<string> what)
    {
        int turns = 0, signals = 0, frames = 0;
        var slowest = TimeSpan.Zero;
        Eventually.True(() =>
        {
            turns++;
            if (due.WaitOne(20))
                signals++;
            var clock = Stopwatch.StartNew();
            if (renderer.Update())
                frames++;
            // Also when no frame is due: on a busy computer libmpv stops waiting for the render thread, takes
            // the frame as shown, and announces no other while paused.
            Assert.True(renderer.Render(Width, Height));
            renderer.ReportSwap();
            if (clock.Elapsed > slowest)
                slowest = clock.Elapsed;
            return done();
        }, () => $"{turns} turns, {signals} signals, {frames} frames, slowest {slowest}, {what()}");
    }

    private static string Tail(string log)
    {
        using var file = new StreamReader(new FileStream(log, FileMode.Open, FileAccess.Read, FileShare.ReadWrite));
        return string.Join('\n', file.ReadToEnd().Split('\n').TakeLast(60));
    }
}

/// <summary>A <see cref="LiveMpvFactAttribute"/> that also needs EGL without a window system.</summary>
internal sealed class OpenGlFactAttribute : FactAttribute
{
    public OpenGlFactAttribute()
    {
        if (!OkpCore.TryLoad(out _))
            return;
        if (!OkpCore.HasLiveMpv)
        {
            Skip = "The core was built without live-mpv.";
            return;
        }
        using var gl = OffscreenGl.TryCreate(16, 16);
        if (gl is null)
            Skip = "This computer gives no OpenGL context without a window.";
    }
}

/// <summary>An OpenGL context on Mesa's surfaceless platform, current on the thread that made it.</summary>
internal sealed unsafe partial class OffscreenGl : IDisposable
{
    private const string Egl = "libEGL.so.1";
    private const string Gl = "libGL.so.1";

    private readonly int _width;
    private readonly int _height;
    private nint _display, _surface, _context;

    private OffscreenGl(int width, int height) => (_width, _height) = (width, height);

    public static OffscreenGl? TryCreate(int width, int height)
    {
        if (!OperatingSystem.IsLinux() || !NativeLibrary.TryLoad(Egl, out _) || !NativeLibrary.TryLoad(Gl, out _))
            return null;
        var gl = new OffscreenGl(width, height);
        if (gl.Create())
            return gl;
        gl.Dispose();
        return null;
    }

    private bool Create()
    {
        const int surfaceless = 0x31DD, openGl = 0x30A2, none = 0x3038;
        _display = eglGetPlatformDisplay(surfaceless, 0, null);
        int major, minor, count;
        if (_display == 0 || eglInitialize(_display, &major, &minor) == 0 || eglBindAPI(openGl) == 0)
            return false;
        // SURFACE_TYPE PBUFFER, RENDERABLE_TYPE OPENGL, 8 bits each of red, green and blue.
        int* wanted = stackalloc[] { 0x3033, 1, 0x3040, 8, 0x3024, 8, 0x3023, 8, 0x3022, 8, none };
        nint config;
        if (eglChooseConfig(_display, wanted, &config, 1, &count) == 0 || count == 0)
            return false;
        int* size = stackalloc[] { 0x3057, _width, 0x3056, _height, none };
        _surface = eglCreatePbufferSurface(_display, config, size);
        _context = eglCreateContext(_display, config, 0, null);
        return _surface != 0 && _context != 0 && eglMakeCurrent(_display, _surface, _surface, _context) != 0;
    }

    public (int Blue, int Green, int Red) Centre()
    {
        const uint rgba = 0x1908, unsignedByte = 0x1401;
        var pixel = stackalloc byte[4];
        glReadPixels(_width / 2, _height / 2, 1, 1, rgba, unsignedByte, pixel);
        return (pixel[2], pixel[1], pixel[0]);
    }

    public void Dispose()
    {
        if (_display == 0)
            return;
        eglMakeCurrent(_display, 0, 0, 0);
        if (_surface != 0)
            eglDestroySurface(_display, _surface);
        if (_context != 0)
            eglDestroyContext(_display, _context);
        _display = 0;
    }

    [LibraryImport(Egl)] private static partial nint eglGetPlatformDisplay(uint platform, nint native, nint* attributes);
    [LibraryImport(Egl)] private static partial uint eglInitialize(nint display, int* major, int* minor);
    [LibraryImport(Egl)] private static partial uint eglBindAPI(uint api);
    [LibraryImport(Egl)] private static partial uint eglChooseConfig(nint display, int* wanted, nint* configs, int size, int* count);
    [LibraryImport(Egl)] private static partial nint eglCreatePbufferSurface(nint display, nint config, int* attributes);
    [LibraryImport(Egl)] private static partial nint eglCreateContext(nint display, nint config, nint share, int* attributes);
    [LibraryImport(Egl)] private static partial uint eglMakeCurrent(nint display, nint draw, nint read, nint context);
    [LibraryImport(Egl)] private static partial uint eglDestroySurface(nint display, nint surface);
    [LibraryImport(Egl)] private static partial uint eglDestroyContext(nint display, nint context);
    [LibraryImport(Gl)] private static partial void glReadPixels(int x, int y, int width, int height, uint format, uint type, byte* data);
}
