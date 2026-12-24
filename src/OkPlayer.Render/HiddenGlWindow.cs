using OpenTK.Windowing.Desktop;

namespace OkPlayer.Render;

/// <summary>The window that is never shown and owns the OpenGL context.
/// <para>On a machine without OpenGL its constructor throws, and the unfinished object is left to the garbage collector.
/// The finalizer of <see cref="NativeWindow"/> then throws as well, because it does not run on the main thread, and that
/// ends the process seconds after the viewer was told that video is unavailable. Here the finalizer does nothing: a window
/// that was made is kept for the life of the process, and one that was not has nothing to release.</para></summary>
internal sealed class HiddenGlWindow(NativeWindowSettings settings) : NativeWindow(settings)
{
    protected override void Dispose(bool disposing)
    {
        if (disposing)
            base.Dispose(disposing);
    }
}
