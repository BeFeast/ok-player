using System.Runtime.InteropServices;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

public sealed class SkipIntroTests
{
    private const string Episode = "okpjellyfin://épisode";

    [Fact]
    public unsafe void PollAndPressPassThePlaybackSnapshotToTheAbi()
    {
        var calls = new List<(string, double, double, bool)>();
        double Native(byte* location, double at, double length, bool pressed)
        {
            calls.Add((Marshal.PtrToStringUTF8((nint)location)!, at, length, pressed));
            return at is >= 10 and < 45 ? 45 : -1;
        }

        var offer = new SkipIntroOffer((source, at, length, pressed) =>
            JellyfinMedia.SkipIntro(source, at, length, pressed, Native));
        Assert.False(offer.Poll(Episode, 1, 100));
        Assert.True(offer.Poll(Episode, 10, 100));
        Assert.Null(offer.Press("okpjellyfin://next", 11, 100));
        Assert.Equal(45, offer.Press(Episode, 12, 100));
        Assert.False(offer.Poll(Episode, 45, 100));
        Assert.Equal(new[] { (Episode, 1d, 100d, false), (Episode, 10d, 100d, false),
            (Episode, 12d, 100d, true), (Episode, 45d, 100d, false) }, calls);
    }

    [Fact]
    public void ReturnYieldsToTheCurrentKeymapAndFocus()
    {
        var defaults = ShortcutModel.DefaultBindings();
        ShortcutBinding[] custom = [new(ShortcutAction.PlayPause, new ShortcutChord("Return", default))];
        var unassigned = ShortcutModel.ActionForKey(defaults, "Return", default);
        var assigned = ShortcutModel.ActionForKey(custom, "Return", default);
        Assert.Null(unassigned);
        Assert.Equal(ShortcutAction.PlayPause, assigned);
        Assert.True(SkipIntroOffer.AcceptsReturn("Return", default, unassigned, true));
        Assert.False(SkipIntroOffer.AcceptsReturn("Return", default, assigned, true));
        Assert.False(SkipIntroOffer.AcceptsReturn("Return", default, null, false));
        Assert.False(SkipIntroOffer.AcceptsReturn("Return", new ShortcutModifiers(Shift: true), null, true));
        Assert.False(SkipIntroOffer.AcceptsReturn("Space", default, null, true));
    }

    [Fact]
    public void DoubleTriggerConsumesOneOfferBeforeThePlayheadMoves()
    {
        int presses = 0;
        var offer = new SkipIntroOffer((_, _, _, pressed) =>
        {
            if (pressed)
                presses++;
            return 45;
        });

        Assert.True(offer.Poll(Episode, 10, 100));
        var jumps = new[] { offer.Press(Episode, 10, 100), offer.Press(Episode, 10, 100) };
        Assert.Equal(new double?[] { 45, null }, jumps);
        Assert.Equal(1, presses);
    }
}
