using System.Runtime.InteropServices;

namespace OkPlayer.Core.Ffi;

/// <summary>The rules of the field for an exact volume (<c>okp_core::volume</c>).</summary>
public static class VolumeEntry
{
    /// <summary>What typing this leaves in the field: digits and one decimal point.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe string Sanitize(string text)
    {
        fixed (byte* entry = Utf8Text.Encode(text, nameof(text)))
        {
            OkpCore.EnsureLiveMpv();
            // Two calls: the first only asks for the size.
            var needed = LiveMpvMethods.okp_volume_entry_sanitize(entry, null, 0);
            if (needed == 0)
                throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned no text.");
            var buffer = new byte[needed];
            fixed (byte* output = buffer)
            {
                if (LiveMpvMethods.okp_volume_entry_sanitize(entry, output, needed) != needed)
                    throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned another text.");
                return Utf8Text.Decode(MemoryMarshal.CreateReadOnlySpanFromNullTerminated(output));
            }
        }
    }

    /// <summary>The volume in percent an entry asks for, within the player's range. Null when it is no
    /// number.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe double? Level(string text)
    {
        double level;
        fixed (byte* entry = Utf8Text.Encode(text, nameof(text)))
        {
            OkpCore.EnsureLiveMpv();
            return LiveMpvMethods.okp_volume_entry_level(entry, &level) ? level : null;
        }
    }
}
