using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

public class VolumeEntryTests
{
    [LiveMpvFact]
    public void Typing_leaves_a_number()
    {
        Assert.Equal("100", VolumeEntry.Sanitize("10dsd0"));
        Assert.Equal("42.5", VolumeEntry.Sanitize("4🎬2,5"));
        Assert.Equal("", VolumeEntry.Sanitize("громко"));
        Assert.Throws<ArgumentException>("text", () => VolumeEntry.Sanitize("1\0"));
        Assert.Throws<ArgumentException>("text", () => VolumeEntry.Sanitize("\ud800"));
    }

    [LiveMpvFact]
    public unsafe void An_entry_asks_for_a_level()
    {
        Assert.Equal(42.5, VolumeEntry.Level("42.5"));
        Assert.Equal(40, VolumeEntry.Level("40%"));
        Assert.Equal(130, VolumeEntry.Level("999"));
        Assert.Equal(0, VolumeEntry.Level("0"));
        Assert.Null(VolumeEntry.Level("loud"));
        Assert.Null(VolumeEntry.Level(""));
        Assert.Throws<ArgumentNullException>("text", () => VolumeEntry.Level(null!));

        double level = -1;
        fixed (byte* bad = new byte[] { 0xFF, 0 })
        {
            Assert.False(LiveMpvMethods.okp_volume_entry_level(bad, &level));
            Assert.False(LiveMpvMethods.okp_volume_entry_level(null, &level));
            Assert.Equal(0u, LiveMpvMethods.okp_volume_entry_sanitize(bad, null, 0));
        }
        Assert.Equal(-1, level);
    }
}
