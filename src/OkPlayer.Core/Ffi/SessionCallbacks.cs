using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace OkPlayer.Core.Ffi;

/// <summary>
/// Entry points for the engine's threads. The context is a <see cref="GCHandle"/> of the caller's action.
/// Some calls deadlock when made from inside a callback, so the thread remembers that it is in one.
/// </summary>
internal static class SessionCallbacks
{
    [ThreadStatic] private static bool _inWakeup;
    [ThreadStatic] private static bool _inRenderUpdate;

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static void Wakeup(nint context) => Run(context, ref _inWakeup);

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    public static void RenderUpdate(nint context) => Run(context, ref _inRenderUpdate);

    /// <summary>Refuse a call the render update callback must not make: any call on a session.</summary>
    public static void RequireSessionCallsAllowed()
    {
        if (_inRenderUpdate)
            throw new InvalidOperationException("A render update callback must only wake the render thread.");
    }

    /// <summary>Refuse a call that waits for callbacks to finish, when made from one.</summary>
    public static void RequireOutsideCallbacks()
    {
        RequireSessionCallsAllowed();
        if (_inWakeup)
            throw new InvalidOperationException("A wakeup must not replace a wakeup, nor create or dispose a renderer or dispose a session.");
    }

    private static void Run(nint context, ref bool running)
    {
        running = true;
        try
        {
            ((Action)GCHandle.FromIntPtr(context).Target!)();
        }
        finally
        {
            running = false;
        }
    }
}
