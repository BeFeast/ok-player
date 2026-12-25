using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

public class SettingsServiceTests : IDisposable
{
    private readonly string _path = Path.Combine(Path.GetTempPath(), $"okplayer-settings-{Guid.NewGuid():N}.json");

    private SettingsService New() => new(_path); // internal test ctor

    public void Dispose()
    {
        try { File.Delete(_path); } catch { }
    }

    [Fact]
    public void FreshService_HasSmartDefaults()
    {
        var s = New().Current;
        Assert.Equal("Auto", s.Theme);
        Assert.Equal(100, s.DefaultVolume);
        Assert.True(s.ResumePlayback);
        Assert.Equal(1.0, s.DefaultSpeed);
        Assert.True(s.HardwareDecoding);
        Assert.Equal(0.0, s.Brightness);
        Assert.Equal(0.0, s.Contrast);
        Assert.Equal(0.0, s.Saturation);
        Assert.Equal(0.0, s.Gamma);
        Assert.False(s.AudioNormalization);   // off by default
        Assert.Equal("", s.AudioDevice);      // empty = mpv's default output
        Assert.Equal(0, s.HistoryRetentionDays); // keep forever by default
        Assert.Equal("", s.Keybindings);
    }

    [Fact]
    public void Save_ThenReload_PersistsEverySetting()
    {
        var a = New();
        var settings = typeof(AppSettings).GetProperties()
            .Where(p => p.Name != nameof(AppSettings.SchemaVersion)).ToList();
        foreach (var setting in settings) // something else than its default
            setting.SetValue(a.Current, setting.GetValue(a.Current) switch
            {
                bool on => !on,
                int number => number + 7,
                double number => number - 0.6, // below zero for the picture
                _ => $"play-pause=P\nof={setting.Name}",
            });
        var chosen = settings.ConvertAll(setting => (setting.Name, setting.GetValue(a.Current))); // as saving may change it
        Assert.True(a.Save());

        var reloaded = New().Current; // a fresh service reads the same file
        Assert.Equal(chosen, settings.ConvertAll(setting => (setting.Name, setting.GetValue(reloaded))));
    }

    /// <summary>The names in the files the viewers have. A setting under another name would be lost to them.</summary>
    [Fact]
    public void EverySettingKeepsItsNameInTheFile()
    {
        const string stored = """
        {
          "version": 2,
          "playback": { "volume": 42, "resume": false, "default_speed": 1.5, "skip_step_seconds": 9, "hide_controls_when_paused": false },
          "audio": { "normalization": true, "device": "wasapi/{headphones}" },
          "video": { "hwdec": "no", "brightness": 18, "contrast": -12, "saturation": 24, "gamma": -6 },
          "subtitles": { "scale": 1.4, "position": 90, "style": "Boxed" },
          "appearance": { "theme": "Light", "palette": "Auto", "light_palette": "Riviera", "dark_palette": "Scope",
            "accent_source": "System", "history_layout": "Grid" },
          "updates": { "auto_check": false, "channel": "public" },
          "advanced": { "keybindings": "play-pause=P" },
          "privacy": { "history_retention_days": 30 }
        }
        """;
        File.WriteAllText(_path, stored);
        var service = New();
        var defaults = new AppSettings();
        Assert.All(typeof(AppSettings).GetProperties().Where(p => p.Name != nameof(AppSettings.SchemaVersion)), setting =>
            Assert.NotEqual((setting.Name, setting.GetValue(defaults)), (setting.Name, setting.GetValue(service.Current))));

        Assert.True(service.Save());
        Assert.True(JsonNode.DeepEquals(JsonNode.Parse(stored), JsonNode.Parse(File.ReadAllText(_path))));
    }

    // Regression: %APPDATA% files take brief exclusive locks from Defender / the Search indexer. The save
    // used to swallow the resulting sharing violation and silently drop the write (the System accent
    // "reverting to teal after restart"). Save must retry across a transient lock and still land.
    [Fact]
    public void Save_RetriesAcrossATransientLock_AndStillPersists()
    {
        var a = New();
        a.Current.AccentSource = "System";
        a.Save();                              // create the file first so the next save is a replace
        Assert.True(File.Exists(_path));

        a.Current.DefaultVolume = 42;          // a change we expect to survive despite the lock
        var locker = new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.None);
        // Free it within the retry budget.
        Task release = BriefLock.Release(locker, 60, OkPlayer.Core.ViewerFile.Staged(_path));
        a.Save();                              // retries until the lock clears instead of giving up
        release.Wait();

        var reloaded = New().Current;
        Assert.Equal(42, reloaded.DefaultVolume);
        Assert.Equal("System", reloaded.AccentSource);
    }

    [Fact]
    public void Save_RaisesChanged()
    {
        var s = New();
        int fired = 0;
        s.Changed += () => fired++;
        s.Save();
        Assert.Equal(1, fired);
    }

    [Fact]
    public void CorruptFile_FallsBackToDefaults()
    {
        File.WriteAllText(_path, "{ this is not valid json ");
        Assert.Equal("Auto", New().Current.Theme); // unreadable settings are non-fatal
    }

    [Fact]
    public void AFileInUseAtTheStart_IsNotReplacedByTheDefaults()
    {
        var saved = New();
        saved.Current.Theme = "Dark";
        saved.Current.DefaultVolume = 42;
        saved.Current.Keybindings = "play-pause=P";
        saved.Save();
        string before = File.ReadAllText(_path);

        SettingsService service;
        using (new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            service = New();
            Assert.Contains("can't be read", service.TakeNotice());
            Assert.Null(service.TakeNotice());
            service.Current.DefaultVolume = 77;
            service.Save();
        }
        Assert.Equal(before, File.ReadAllText(_path));

        service.Current.SkipStep = 9;
        service.Save();

        foreach (AppSettings now in new[] { service.Current, New().Current })
            Assert.Equal(("Dark", 77, "play-pause=P", 9), (now.Theme, now.DefaultVolume, now.Keybindings, now.SkipStep));
    }

    [Fact]
    public void ShortcutsAreNotSavedWhileTheViewersOwnAreNotKnown()
    {
        var saved = New();
        saved.Current.Keybindings = "play-pause=P\nmute=N";
        saved.Save();
        string before = File.ReadAllText(_path);

        SettingsService service;
        string shown;
        using (new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            service = New();
            Assert.False(service.TryRead());
            shown = service.Current.Keybindings; // the defaults
            Assert.Equal(ShortcutSave.Unread, service.SaveKeybindings(shown, "fullscreen=G"));
        }
        // It can be read again, but the list on the screen is still the one of the defaults.
        Assert.Equal(ShortcutSave.Outdated, service.SaveKeybindings(shown, "fullscreen=G"));
        foreach (AppSettings now in new[] { service.Current, New().Current })
            Assert.Equal("play-pause=P\nmute=N", now.Keybindings);

        string all = service.Current.Keybindings + "\nfullscreen=G";
        Assert.Equal(ShortcutSave.Saved, service.SaveKeybindings(service.Current.Keybindings, all));
        Assert.Equal(all, New().Current.Keybindings);
        Assert.NotEqual(before, File.ReadAllText(_path));
    }

    [Fact]
    public void AFileThatCanBeReadAgain_ComesBackWithWhatWasChangedMeanwhile()
    {
        var saved = New();
        saved.Current.Keybindings = "play-pause=P";
        saved.Current.HistoryRetentionDays = 7;
        saved.Save();
        SettingsService service;
        using (new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            service = New();
            service.Current.DefaultVolume = 77;
            service.Save();
        }
        int changed = 0;
        service.Changed += () => changed++;

        Assert.True(service.TryRead());
        Assert.True(service.TryRead());

        Assert.Equal(1, changed);
        Assert.Equal(7, service.SavedRetentionDays);
        foreach (AppSettings now in new[] { service.Current, New().Current })
            Assert.Equal(("play-pause=P", 77), (now.Keybindings, now.DefaultVolume));
    }

    [Fact]
    public void AChoicePutBackToItsDefaultWhileTheFileIsInUse_IsStillAChoice()
    {
        var saved = New();
        saved.Current.HistoryRetentionDays = 7;
        saved.Current.Palette = "Scope";
        saved.Current.SkipStep = 9;
        Assert.True(saved.Save());

        SettingsService service;
        using (new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            service = New();
            service.Current.HistoryRetentionDays = 30;
            service.Current.Palette = "Riviera";
            Assert.False(service.Save());
            Assert.Equal(0, service.SavedRetentionDays); // nothing may be deleted for a choice that is not saved
            service.Current.HistoryRetentionDays = 0;
            service.Current.Palette = null;
            Assert.False(service.Save());
        }
        Assert.True(service.Save());

        foreach (AppSettings now in new[] { service.Current, New().Current })
            Assert.Equal((0, (string?)null, 9), (now.HistoryRetentionDays, now.Palette, now.SkipStep));
    }

    [Fact]
    public void ARetentionThatCannotBeSaved_IsNotTheSavedOne()
    {
        var service = New();
        service.Current.HistoryRetentionDays = 30;
        Assert.True(service.Save());
        string staged = OkPlayer.Core.ViewerFile.Staged(_path);
        Directory.CreateDirectory(staged); // the place it writes to first is taken
        try
        {
            service.Current.HistoryRetentionDays = 7;
            Assert.False(service.Save());
            Assert.Equal(30, service.SavedRetentionDays);
        }
        finally { Directory.Delete(staged); }
        Assert.True(service.Save());
        Assert.Equal((7, 7), (service.SavedRetentionDays, New().SavedRetentionDays));
    }

    [Fact]
    public void AFileOfANewerPlayer_StaysAsItIs()
    {
        const string newer = """{ "version": 99, "appearance": { "theme": "Dark" }, "privacy": { "history_retention_days": 7 } }""";
        File.WriteAllText(_path, newer);
        var service = New();
        Assert.Contains("newer", service.TakeNotice());
        Assert.Null(service.TakeNotice());
        service.Current.DefaultVolume = 42;
        Assert.False(service.Save());
        Assert.Equal(ShortcutSave.Unread, service.SaveKeybindings("", "fullscreen=G"));
        Assert.Equal((42, 0), (service.Current.DefaultVolume, service.SavedRetentionDays));
        Assert.Equal(newer, File.ReadAllText(_path));
        Assert.Empty(Directory.GetFiles(Path.GetDirectoryName(_path)!, Path.GetFileName(_path) + ".unreadable-*"));

        // A file this player knows takes its place: what was changed meanwhile joins it.
        File.WriteAllText(_path, """{ "version": 2, "appearance": { "theme": "Light" } }""");
        Assert.True(service.Save());
        Assert.Equal(("Light", 42), (New().Current.Theme, New().Current.DefaultVolume));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void AFileOfANewerPlayer_GivesThatReasonAndOffersNoOtherLook(bool shortcuts)
    {
        File.WriteAllText(_path, """{ "version": 99 }""");
        var service = New();
        service.TakeNotice(); // said once in the main window, and still true in Settings

        SettingsNotice notice = Assert.IsType<SettingsNotice>(service.UnreadNotice(shortcuts));
        Assert.Contains("from a newer OK Player", notice.Text);
        Assert.DoesNotContain("in use", notice.Text);
        Assert.Equal((false, shortcuts, !shortcuts),
            (notice.CanTryAgain, notice.Text.Contains("your shortcuts can't be shown"), notice.Text.Contains("are not saved")));

        Assert.False(service.Save()); // a change does not hide it
        Assert.Equal(notice, service.UnreadNotice(shortcuts));

        File.WriteAllText(_path, """{ "version": 2 }""");
        Assert.True(service.TryRead());
        Assert.Null(service.UnreadNotice(shortcuts));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void AFileInUse_OffersAnotherLookUntilItIsRead(bool shortcuts)
    {
        Assert.True(New().Save());
        SettingsService service;
        using (new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            service = New();
            SettingsNotice notice = Assert.IsType<SettingsNotice>(service.UnreadNotice(shortcuts));
            Assert.DoesNotContain("newer", notice.Text);
            Assert.Equal((true, shortcuts), (notice.CanTryAgain, notice.Text.Contains("your shortcuts can't be shown")));
        }
        bool? told = null;
        service.Changed += () => told = service.UnreadNotice(shortcuts) is not null; // the window looks when it is told
        Assert.True(service.TryRead());
        Assert.False(told);
        Assert.Null(service.UnreadNotice(shortcuts));
    }

    [Fact]
    public void AFileThatIsReadOrDamagedOrMissing_NeedsNoNoticeInSettings()
    {
        Assert.Null(New().UnreadNotice(false));
        File.WriteAllText(_path, "{ this is not valid json ");
        Assert.Null(New().UnreadNotice(false)); // it is copied and replaced, so changes are saved
        Assert.Null(new SettingsService(null).UnreadNotice(false));
    }

    [Theory]
    [InlineData("{ this is not valid json ")]
    [InlineData("""{ "version": 0, "appearance": { "theme": "Dark" } }""")]
    public void ADamagedFile_IsCopiedBeforeItIsReplaced(string damaged)
    {
        File.WriteAllText(_path, damaged);
        var service = New();
        Assert.Contains("damaged", service.TakeNotice());
        service.Save();
        string copy = Assert.Single(Directory.GetFiles(Path.GetDirectoryName(_path)!, Path.GetFileName(_path) + ".unreadable-*"));
        try { Assert.Equal(damaged, File.ReadAllText(copy)); }
        finally { File.Delete(copy); }
        Assert.Null(New().TakeNotice());
    }

    [Fact]
    public void Save_WritesTheSharedCanonicalVideoSchema_AndOmitsNeutralValues()
    {
        var service = New();
        service.Current.SetVideoAdjustment(VideoAdjustmentKind.Brightness, 17);
        service.Current.SetVideoAdjustment(VideoAdjustmentKind.Contrast, 0);
        service.Current.SetVideoAdjustment(VideoAdjustmentKind.Saturation, 125);
        service.Current.SetVideoAdjustment(VideoAdjustmentKind.Gamma, double.NaN);
        service.Save();

        using JsonDocument json = JsonDocument.Parse(File.ReadAllText(_path));
        JsonElement root = json.RootElement;
        Assert.Equal(2, root.GetProperty("version").GetInt32());
        Assert.False(root.TryGetProperty("SchemaVersion", out _));
        Assert.Equal("public", root.GetProperty("updates").GetProperty("channel").GetString());
        JsonElement video = root.GetProperty("video");
        Assert.Equal("auto-safe", video.GetProperty("hwdec").GetString());
        Assert.Equal(17.0, video.GetProperty("brightness").GetDouble());
        Assert.Equal(100.0, video.GetProperty("saturation").GetDouble());
        Assert.False(video.TryGetProperty("contrast", out _));
        Assert.False(video.TryGetProperty("gamma", out _));
    }

    [Fact]
    public void CanonicalLoadAndSave_PreservesLinuxOnlyFields()
    {
        File.WriteAllText(_path, """
        {
          "version": 2,
          "playback": { "auto_advance": false, "repeat": "all", "shuffle": true },
          "audio": { "downmix_surround_to_stereo": true },
          "video": { "brightness": 12, "contrast": -8 },
          "updates": { "auto_check": true, "channel": "candidate" },
          "advanced": { "keybindings": "space cycle pause" },
          "future_section": { "kept": true }
        }
        """);

        var service = New();
        Assert.Equal(12.0, service.Current.Brightness);
        Assert.Equal(-8.0, service.Current.Contrast);
        Assert.Equal("space cycle pause", service.Current.Keybindings);
        service.Current.Gamma = 9;
        service.Save();

        using JsonDocument json = JsonDocument.Parse(File.ReadAllText(_path));
        JsonElement root = json.RootElement;
        Assert.False(root.GetProperty("playback").GetProperty("auto_advance").GetBoolean());
        Assert.Equal("all", root.GetProperty("playback").GetProperty("repeat").GetString());
        Assert.True(root.GetProperty("playback").GetProperty("shuffle").GetBoolean());
        Assert.True(root.GetProperty("audio").GetProperty("downmix_surround_to_stereo").GetBoolean());
        Assert.Equal("candidate", root.GetProperty("updates").GetProperty("channel").GetString());
        Assert.Equal("space cycle pause", root.GetProperty("advanced").GetProperty("keybindings").GetString());
        Assert.True(root.GetProperty("future_section").GetProperty("kept").GetBoolean());
        Assert.Equal(9.0, root.GetProperty("video").GetProperty("gamma").GetDouble());
    }

    [Fact]
    public void LegacyWindowsDocument_MigratesToCanonicalOnSave()
    {
        File.WriteAllText(_path, """
        {
          "Theme": "Dark",
          "DefaultVolume": 75,
          "HardwareDecoding": false,
          "SchemaVersion": 1
        }
        """);

        var service = New();
        Assert.Equal("Dark", service.Current.Theme);
        Assert.Equal(75, service.Current.DefaultVolume);
        Assert.False(service.Current.HardwareDecoding);
        service.Current.Keybindings = "play-pause=P";
        service.Current.Brightness = 14;
        service.Save();

        using JsonDocument json = JsonDocument.Parse(File.ReadAllText(_path));
        JsonElement root = json.RootElement;
        Assert.Equal(2, root.GetProperty("version").GetInt32());
        Assert.False(root.TryGetProperty("Theme", out _));
        Assert.Equal("Dark", root.GetProperty("appearance").GetProperty("theme").GetString());
        Assert.Equal(75, root.GetProperty("playback").GetProperty("volume").GetInt32());
        Assert.Equal("public", root.GetProperty("updates").GetProperty("channel").GetString());
        Assert.Equal("no", root.GetProperty("video").GetProperty("hwdec").GetString());
        Assert.Equal(14.0, root.GetProperty("video").GetProperty("brightness").GetDouble());
        Assert.Equal("play-pause=P", root.GetProperty("advanced").GetProperty("keybindings").GetString());
    }
}
