using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace OkPlayer.Core.Ffi;

/// <summary>Owns an <c>OkpPlayerMachine*</c>.</summary>
internal sealed class PlayerMachineHandle : SafeHandleZeroOrMinusOneIsInvalid
{
    public PlayerMachineHandle() : base(ownsHandle: true) { }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_player_machine_free(handle);
        return true;
    }
}

/// <summary>Owns a string the core allocated, released with <c>okp_string_free</c>. Invalid when the
/// core returned null.</summary>
internal sealed class OwnedUtf8Handle : SafeHandleZeroOrMinusOneIsInvalid
{
    public OwnedUtf8Handle() : base(ownsHandle: true) { }

    /// <summary>Copy the text out.</summary>
    public unsafe string Read()
    {
        ObjectDisposedException.ThrowIf(IsClosed, this);
        if (IsInvalid)
            throw new InvalidOperationException("The core returned no text.");
        return Utf8Text.Decode(MemoryMarshal.CreateReadOnlySpanFromNullTerminated((byte*)handle));
    }

    protected override bool ReleaseHandle()
    {
        NativeMethods.okp_string_free(handle);
        return true;
    }
}
