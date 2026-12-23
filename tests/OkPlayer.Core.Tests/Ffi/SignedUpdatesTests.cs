using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

public class SignedUpdatesTests
{
    private static readonly SignedUpdateConfig Config = new("0.11.0", "42.7",
        new SignedUpdateInstall("/Users/test/Applications/OK Player.app", "/Users/test", Packaged: true,
            PersistentIdentity: true, ReadOnly: false, UpdaterPresent: true),
        new SignedUpdatePreferences(Mode: UpdateMode.Ask));

    private static readonly SignedUpdateOffer Offer = new("42.8", "0.12.0", new string('a', 64),
        "ok-player/macos/builds/42.8/ok-player-macos-arm64.zip");

    [LiveMpvFact]
    public void An_update_goes_from_check_to_restart()
    {
        using var updates = new SignedUpdates(Config);
        var idle = updates.View();
        Assert.Equal(("0.11.0", "42.7", SignedUpdatePhase.Idle), (idle.Version, idle.Build, idle.Phase));
        Assert.Equal(new SignedUpdatePreferences(UpdateChannel.Beta, UpdateMode.Ask), idle.Preferences);
        Assert.Equal([1680, 1800], idle.CheckInterval);
        Assert.Null(idle.LastCheck);
        Assert.True(idle.CanCheck && idle.CanConfigure);

        Assert.True(updates.Apply(new SignedUpdateAction.Check(1, Automatic: true)));
        Assert.Equal(SignedUpdatePhase.Checking, updates.View().Phase);
        Assert.False(updates.Apply(new SignedUpdateAction.Download()));
        Assert.True(updates.Apply(new SignedUpdateAction.Checked(2.5, Offer)));
        var available = updates.View();
        Assert.Equal((SignedUpdatePhase.Available, 2.5), (available.Phase, available.LastCheck));
        Assert.Equal(Offer, available.Offer);
        Assert.EndsWith(Offer.Key, available.DownloadUrl);
        Assert.Contains("42.8", available.Notice);
        Assert.True(available.CanDownload && available.CanSkip);

        Assert.True(updates.Apply(new SignedUpdateAction.Download()));
        Assert.True(updates.View().StartDownload);
        Assert.True(updates.Apply(new SignedUpdateAction.InstallFailed("Подпись")));
        Assert.Equal("Could not download the update. Подпись", updates.View().Problem);
        Assert.True(updates.Apply(new SignedUpdateAction.Download()));
        Assert.True(updates.Apply(new SignedUpdateAction.Staged()));
        Assert.True(updates.View().CanRestart);
        Assert.True(updates.Apply(new SignedUpdateAction.Restart()));
        Assert.True(updates.Apply(new SignedUpdateAction.ConfirmFailed("offline")));
        Assert.Equal(SignedUpdatePhase.Ready, updates.View().Phase);
        Assert.True(updates.Apply(new SignedUpdateAction.Restart()));
        Assert.True(updates.Apply(new SignedUpdateAction.Confirmed()));
        Assert.Equal(SignedUpdatePhase.RestartPending, updates.View().Phase);
    }

    [LiveMpvFact]
    public void The_other_ways_an_update_can_go()
    {
        using var updates = new SignedUpdates(Config);
        void Do(SignedUpdateAction action) => Assert.True(updates.Apply(action), action.ToString());

        Do(new SignedUpdateAction.RelaunchFailed(1, "a"));
        Assert.Equal(SignedUpdatePhase.InstallFailed, updates.View().Phase);
        Do(new SignedUpdateAction.Check(2, false));
        Do(new SignedUpdateAction.CheckFailed(3, "b"));
        Assert.Equal(SignedUpdatePhase.CheckFailed, updates.View().Phase);
        Do(new SignedUpdateAction.Check(4, false));
        Do(new SignedUpdateAction.Checked(5, null));
        Assert.Equal(SignedUpdatePhase.Current, updates.View().Phase);
        Do(new SignedUpdateAction.Check(6, false));
        Do(new SignedUpdateAction.Checked(7, Offer));
        Do(new SignedUpdateAction.Skip());
        var skipped = updates.View();
        Assert.True(skipped.Skipped);
        Assert.Equal("42.8", skipped.Preferences.SkippedBeta);

        Do(new SignedUpdateAction.Choose(UpdateChannel.Stable));
        Do(new SignedUpdateAction.SetMode(UpdateMode.Background));
        Assert.Equal((UpdateChannel.Stable, UpdateMode.Background), (updates.View().Preferences.Channel, updates.View().Preferences.Mode));
        Do(new SignedUpdateAction.Check(8, true));
        Do(new SignedUpdateAction.Checked(9, Offer));
        Do(new SignedUpdateAction.Staged());
        Do(new SignedUpdateAction.Restart());
        Do(new SignedUpdateAction.RestartRefused(Withdrawn: true));
        Assert.True(updates.View().Recheck);
        Assert.Contains("withdrawn", updates.View().Notice);
        Do(new SignedUpdateAction.Check(10, false));
        Do(new SignedUpdateAction.Checked(11, Offer));
        Do(new SignedUpdateAction.Staged());
        Do(new SignedUpdateAction.StageLost("c"));
        Assert.Equal(SignedUpdatePhase.InstallFailed, updates.View().Phase);
        Do(new SignedUpdateAction.SetMode(UpdateMode.Off));
        Assert.Null(updates.View().CheckInterval);
    }

    [LiveMpvFact]
    public void An_old_profile_and_a_test_feed_are_understood()
    {
        using var updates = new SignedUpdates(Config with
        {
            Preferences = new SignedUpdatePreferences(UpdateChannel.Stable, Automatic: false),
            Install = Config.Install with { FixturePort = 54321 },
        });

        Assert.Equal(UpdateMode.Off, updates.View().Preferences.Mode);
        Assert.Equal("http://127.0.0.1:54321/ok-player/macos/stable/latest.json", updates.View().FeedUrl);
    }

    [LiveMpvFact]
    public unsafe void Bad_input_and_a_disposed_object_are_refused()
    {
        Assert.Throws<ArgumentException>("config", () => new SignedUpdates(Config with { Build = "\ud800" }));
        Assert.Throws<ArgumentException>("config", () => new SignedUpdates(Config with { Install = null! }));
        Assert.Throws<ArgumentNullException>("config", () => new SignedUpdates(null!));
        var updates = new SignedUpdates(Config);
        Assert.Throws<ArgumentException>("action", () => updates.Apply(new SignedUpdateAction.Choose((UpdateChannel)7)));
        Assert.Throws<ArgumentException>("action", () => updates.Apply(new SignedUpdateAction.StageLost("\ud800")));
        Assert.ThrowsAny<ArgumentException>(() => updates.Apply(new SignedUpdateAction.Check(double.NaN, false)));
        Assert.Throws<ArgumentNullException>("action", () => updates.Apply(null!));
        updates.Dispose();
        updates.Dispose();
        Assert.Throws<ObjectDisposedException>(() => updates.View());
        Assert.Throws<ObjectDisposedException>(() => updates.Apply(new SignedUpdateAction.Skip()));

        using var none = new SignedUpdatesHandle();
        fixed (byte* bad = new byte[] { 0xFF, 0 })
        {
            using var forNull = LiveMpvMethods.okp_zip_updates_new(null);
            using var forBad = LiveMpvMethods.okp_zip_updates_new(bad);
            using var view = LiveMpvMethods.okp_zip_updates_view(none);
            Assert.True(forNull.IsInvalid && forBad.IsInvalid && view.IsInvalid);
            Assert.False(LiveMpvMethods.okp_zip_updates_apply(none, bad));
        }
    }
}
