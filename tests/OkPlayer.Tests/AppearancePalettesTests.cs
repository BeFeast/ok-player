using System.Text.Json;
using OkPlayer.App.Services;

namespace OkPlayer.Tests;

/// <summary>The appearance choice of Settings → Appearance: what is stored, what it resolves to, and the
/// colours each palette paints with.</summary>
public class AppearancePalettesTests : IDisposable
{
    private readonly string _path = Path.Combine(Path.GetTempPath(), $"okplayer-appearance-{Guid.NewGuid():N}.json");

    public void Dispose()
    {
        try { File.Delete(_path); } catch { }
    }

    private AppSettings Load(string json)
    {
        File.WriteAllText(_path, json);
        return new SettingsService(_path).Current;
    }

    public static TheoryData<ResolvedPalette> AllPalettes => new(Enum.GetValues<ResolvedPalette>());

    // ---- persistence ----

    [Theory]
    [InlineData(AppearancePalette.BeFeast, "BeFeast", "BeFeast", "BeFeast")]
    [InlineData(AppearancePalette.Riviera, "Riviera", "Riviera", "Scope")]
    [InlineData(AppearancePalette.AzureLight, "AzureLight", "AzureLight", "Scope")]
    [InlineData(AppearancePalette.Scope, "Scope", null, "Scope")]
    [InlineData(AppearancePalette.Auto, "Auto", null, null)]
    public void Select_PersistsUnderTheSharedKeys_AndSurvivesARelaunch(
        AppearancePalette choice, string palette, string? light, string? dark)
    {
        var service = new SettingsService(_path);
        AppearancePalettes.Select(service.Current, choice);
        service.Save();

        using JsonDocument json = JsonDocument.Parse(File.ReadAllText(_path));
        JsonElement appearance = json.RootElement.GetProperty("appearance");
        string? Stored(string key) => appearance.TryGetProperty(key, out var v) ? v.GetString() : null;
        Assert.Equal(palette, Stored("palette"));
        Assert.Equal(light, Stored("light_palette"));
        Assert.Equal(dark, Stored("dark_palette"));

        var reloaded = new SettingsService(_path).Current;
        Assert.Equal(choice, AppearancePalettes.Parse(reloaded.Palette));
        foreach (bool systemDark in new[] { false, true })
            Assert.Equal(
                AppearancePalettes.Resolve(service.Current, systemDark),
                AppearancePalettes.Resolve(reloaded, systemDark));
    }

    [Theory]
    [InlineData("Azure Light", AppearancePalette.AzureLight)]
    [InlineData("azure_light", AppearancePalette.AzureLight)]
    [InlineData(" riviera ", AppearancePalette.Riviera)]
    [InlineData("SCOPE", AppearancePalette.Scope)]
    [InlineData("auto", AppearancePalette.Auto)]
    [InlineData("SomethingNewer", AppearancePalette.BeFeast)]
    [InlineData("", AppearancePalette.BeFeast)]
    [InlineData(null, AppearancePalette.BeFeast)]
    public void Parse_AcceptsTheSpellingsOfTheSharedSchema(string? stored, AppearancePalette expected)
        => Assert.Equal(expected, AppearancePalettes.Parse(stored));

    [Fact]
    public void Save_WithoutAPaletteChoice_WritesNoPaletteKeys()
    {
        var service = new SettingsService(_path);
        service.Current.Theme = "Dark";
        service.Save();

        using JsonDocument json = JsonDocument.Parse(File.ReadAllText(_path));
        JsonElement appearance = json.RootElement.GetProperty("appearance");
        Assert.Equal("Dark", appearance.GetProperty("theme").GetString());
        Assert.False(appearance.TryGetProperty("palette", out _));
        Assert.False(appearance.TryGetProperty("light_palette", out _));
        Assert.False(appearance.TryGetProperty("dark_palette", out _));
    }

    [Fact]
    public void Save_KeepsAPaletteNameThisVersionDoesNotKnow()
    {
        File.WriteAllText(_path, """{ "version": 2, "appearance": { "palette": "SomethingNewer" } }""");
        var service = new SettingsService(_path);
        service.Current.DefaultVolume = 50;
        service.Save();

        Assert.Equal("SomethingNewer", new SettingsService(_path).Current.Palette);
    }

    // ---- settings written before palettes existed ----

    [Theory]
    [InlineData("Light", false, ResolvedPalette.BeFeastLight, false)]
    [InlineData("Light", true, ResolvedPalette.BeFeastLight, false)]
    [InlineData("Dark", false, ResolvedPalette.BeFeastDark, false)]
    [InlineData("Dark", true, ResolvedPalette.BeFeastDark, false)]
    [InlineData("Auto", false, ResolvedPalette.BeFeastLight, true)]
    [InlineData("Auto", true, ResolvedPalette.BeFeastDark, true)]
    [InlineData("System", false, ResolvedPalette.BeFeastLight, true)]
    [InlineData("System", true, ResolvedPalette.BeFeastDark, true)]
    public void LegacyThemeValues_KeepTheirMeaningInBothFileFormats(
        string theme, bool systemDark, ResolvedPalette active, bool followsSystem)
    {
        var expected = new ResolvedAppearance(
            ResolvedPalette.BeFeastLight, ResolvedPalette.BeFeastDark, active, followsSystem);

        AppSettings flat = Load($$"""{ "Theme": "{{theme}}", "SchemaVersion": 1 }""");
        Assert.Equal(expected, AppearancePalettes.Resolve(flat, systemDark));

        AppSettings canonical = Load($$"""{ "version": 2, "appearance": { "theme": "{{theme}}" } }""");
        Assert.Equal(theme, canonical.Theme);
        Assert.Equal(expected, AppearancePalettes.Resolve(canonical, systemDark));
    }

    [Fact]
    public void FreshProfile_IsBeFeastFollowingTheSystem()
    {
        var fresh = new AppSettings();
        Assert.Equal(ResolvedPalette.BeFeastLight, AppearancePalettes.Resolve(fresh, systemDark: false).Active);
        Assert.Equal(ResolvedPalette.BeFeastDark, AppearancePalettes.Resolve(fresh, systemDark: true).Active);
        Assert.True(AppearancePalettes.Resolve(fresh, systemDark: true).FollowsSystem);
    }

    // ---- resolution ----

    [Theory]
    [InlineData(AppearancePalette.Riviera, ResolvedPalette.Riviera, false)]
    [InlineData(AppearancePalette.AzureLight, ResolvedPalette.AzureLight, false)]
    [InlineData(AppearancePalette.Scope, ResolvedPalette.Scope, true)]
    public void NamedPalette_IgnoresTheSystemAndTheLightDarkSwitch(
        AppearancePalette choice, ResolvedPalette active, bool dark)
    {
        foreach (string theme in new[] { "Light", "Dark", "Auto" })
            foreach (bool systemDark in new[] { false, true })
            {
                var settings = new AppSettings { Theme = theme };
                AppearancePalettes.Select(settings, choice);
                ResolvedAppearance resolved = AppearancePalettes.Resolve(settings, systemDark);

                Assert.Equal(active, resolved.Active);
                Assert.False(resolved.FollowsSystem);
                Assert.Equal(dark, AppearancePalettes.IsDark(resolved.Active));
                // The dictionary the window asks for carries the active palette.
                Assert.Equal(active, dark ? resolved.Dark : resolved.Light);
            }
    }

    [Theory]
    [InlineData(new AppearancePalette[0], ResolvedPalette.BeFeastLight, ResolvedPalette.BeFeastDark)]
    [InlineData(new[] { AppearancePalette.Riviera }, ResolvedPalette.Riviera, ResolvedPalette.Scope)]
    [InlineData(new[] { AppearancePalette.AzureLight }, ResolvedPalette.AzureLight, ResolvedPalette.Scope)]
    [InlineData(new[] { AppearancePalette.Scope }, ResolvedPalette.BeFeastLight, ResolvedPalette.Scope)]
    [InlineData(new[] { AppearancePalette.Riviera, AppearancePalette.AzureLight }, ResolvedPalette.AzureLight, ResolvedPalette.Scope)]
    [InlineData(new[] { AppearancePalette.Riviera, AppearancePalette.BeFeast }, ResolvedPalette.BeFeastLight, ResolvedPalette.BeFeastDark)]
    public void Auto_FollowsTheSystem_WithTheLastChosenSides(
        AppearancePalette[] earlier, ResolvedPalette light, ResolvedPalette dark)
    {
        var settings = new AppSettings { Theme = "Light" }; // the BeFeast switch has no say in Auto
        foreach (AppearancePalette choice in earlier)
            AppearancePalettes.Select(settings, choice);
        AppearancePalettes.Select(settings, AppearancePalette.Auto);

        Assert.Equal(new ResolvedAppearance(light, dark, light, true), AppearancePalettes.Resolve(settings, systemDark: false));
        Assert.Equal(new ResolvedAppearance(light, dark, dark, true), AppearancePalettes.Resolve(settings, systemDark: true));
    }

    // ---- colours ----

    // Role order: canvas, surface, surfaceRaised, text, textMuted, border, borderSubtle, accent, onAccent,
    // selected, focus, link, info. The values are those of the macOS and Linux shells.
    [Theory]
    [InlineData(ResolvedPalette.Riviera, "F9FCFB F4F9F8 E7F3F1 102E3A 526971 688C8F B9D6D7 006F73 FFFFFF DFEEEE 147C7B 065B61 106369")]
    [InlineData(ResolvedPalette.AzureLight, "F1F7FF F8FBFF FFFFFF 102C4C 405D7B 607FA0 C5DCF3 006AC9 FFFFFF D7EBFF 0066BD 0059AE 27496D")]
    [InlineData(ResolvedPalette.Scope, "23152F 2E233B 413750 FFF8F4 E6D9ED 9D89A6 52415E FFD2B2 351A20 52415E FFB381 FFE7D4 F1C9F3")]
    public void NamedPalettes_CarryThePlayerThreeTokens_AndTheSharedStatusColours(ResolvedPalette palette, string tokens)
    {
        BrandThemeColors c = AppearancePalettes.Colors(palette);
        AccentRgb[] actual =
        {
            c.Canvas, c.Surface, c.SurfaceRaised, c.Text, c.TextMuted, c.Border, c.BorderSubtle,
            c.Accent, c.OnAccent, c.Selected, c.Focus, c.Link, c.Info,
        };
        Assert.Equal(tokens, string.Join(' ', actual.Select(v => $"{v.R:X2}{v.G:X2}{v.B:X2}")));

        BrandThemeColors shared = AppearancePalettes.IsDark(palette) ? BrandPalette.Default.Dark : BrandPalette.Default.Light;
        Assert.Equal((shared.Success, shared.Warning, shared.Danger), (c.Success, c.Warning, c.Danger));
    }

    [Theory]
    [MemberData(nameof(AllPalettes))]
    public void EveryPalette_DefinesEveryRoleAsAnOpaqueColour(ResolvedPalette palette)
    {
        BrandThemeColors colors = AppearancePalettes.Colors(palette);
        var roles = typeof(BrandThemeColors).GetProperties().Where(p => p.PropertyType == typeof(AccentRgb)).ToList();
        Assert.Equal(16, roles.Count);
        Assert.All(roles, role => Assert.Equal(0xFF, ((AccentRgb)role.GetValue(colors)!).A));
    }

    [Theory]
    [MemberData(nameof(AllPalettes))]
    public void EveryPalette_IsReadable(ResolvedPalette palette)
    {
        BrandThemeColors c = AppearancePalettes.Colors(palette);
        AtLeast(7.0, c.Text, c.Canvas, "text on canvas");
        AtLeast(7.0, c.Text, c.Surface, "text on surface");
        AtLeast(4.5, c.TextMuted, c.Canvas, "muted text on canvas");
        AtLeast(4.5, c.TextMuted, c.Surface, "muted text on surface");
        AtLeast(4.5, c.Link, c.Canvas, "accent text on canvas");
        AtLeast(4.5, c.Link, c.Surface, "accent text on surface");
        AtLeast(4.5, c.OnAccent, c.Accent, "glyph on accent");

        // The control bar: its glass over the brightest possible frame, and its accent on the glass itself.
        AccentRgb white = new(0xFF, 0xFF, 0xFF, 0xFF);
        AccentRgb glass = AppearancePalettes.OscGlass(palette);
        AtLeast(4.5, white, Over(glass.WithAlpha(0xC8), white), "control bar text over a white frame");
        AtLeast(4.5, AppearancePalettes.Accent(Showing(palette)).OverVideo, glass, "accent on the control bar");
    }

    [Theory]
    [InlineData(ResolvedPalette.BeFeastLight, "38BDF8")]
    [InlineData(ResolvedPalette.BeFeastDark, "38BDF8")]
    [InlineData(ResolvedPalette.Riviera, "59A1A4")]
    [InlineData(ResolvedPalette.AzureLight, "599EDC")]
    [InlineData(ResolvedPalette.Scope, "FFD2B2")]
    public void OverVideoAccent_FollowsTheActivePalette_NotThePairedDarkOne(ResolvedPalette active, string expected)
    {
        AccentRgb accent = AppearancePalettes.Accent(Showing(active)).OverVideo;
        Assert.Equal(expected, $"{accent.R:X2}{accent.G:X2}{accent.B:X2}");
    }

    [Fact]
    public void BeFeast_PaintsExactlyWhatItDidBeforePalettes()
    {
        foreach (bool systemDark in new[] { false, true })
        {
            ResolvedAppearance appearance = AppearancePalettes.Resolve(new AppSettings(), systemDark);
            Assert.Equal(AccentPalette.Brand, AppearancePalettes.Accent(appearance));
            foreach (bool dark in new[] { false, true })
                Assert.Equal(BrandPalette.Default.ThemedBrushes(dark), AppearancePalettes.Pair(appearance).ThemedBrushes(dark));
            Assert.Equal(0, AppearancePalettes.WindowTint(appearance.Active).A); // Mica stays visible
            Assert.Equal(new AccentRgb(0xFF, 0x16, 0x16, 0x19), AppearancePalettes.OscGlass(appearance.Active));
        }
    }

    [Fact]
    public void Scope_ColoursTheControlBarAndTheSharedListSelection()
    {
        ResolvedAppearance appearance = Showing(ResolvedPalette.Scope);
        BrandThemeColors scope = AppearancePalettes.Colors(ResolvedPalette.Scope);

        Assert.Equal(scope.Surface, AppearancePalettes.OscGlass(appearance.Active));
        Assert.Equal(scope.BorderSubtle, AppearancePalettes.OscBorder(appearance.Active));
        Assert.Equal(scope.Accent.WithAlpha(0x1F), AppearancePalettes.Accent(appearance).ListSelected);
        Assert.Equal(scope.Canvas, AppearancePalettes.WindowTint(appearance.Active));
        Assert.Equal(scope.Surface, AppearancePalettes.Pair(appearance).ThemedBrushes(dark: true)["OkSurfaceCardBrush"]);
    }

    [Theory]
    [InlineData(ResolvedPalette.BeFeastLight)]
    [InlineData(ResolvedPalette.Riviera)]
    [InlineData(ResolvedPalette.AzureLight)]
    public void PosterPlaceholder_KeepsOriginalLightGradientsForLightPalettes(ResolvedPalette palette)
    {
        var expected = new[]
        {
            ("E7EEF4", "CFDCE8"),
            ("E6EEEB", "CEDED7"),
            ("EFE9E2", "DBD0C4"),
            ("EAEAF2", "D3D3E4"),
            ("EDEAE6", "D8D0C6"),
        };

        for (int i = 0; i < expected.Length; i++)
        {
            var (start, end) = AppearancePalettes.PosterPlaceholder(palette, i);
            Assert.Equal(expected[i].Item1, $"{start.R:X2}{start.G:X2}{start.B:X2}");
            Assert.Equal(expected[i].Item2, $"{end.R:X2}{end.G:X2}{end.B:X2}");
        }
        // Wraps cleanly for negative and large indices.
        Assert.Equal(
            AppearancePalettes.PosterPlaceholder(palette, 4),
            AppearancePalettes.PosterPlaceholder(palette, -1));
        Assert.Equal(
            AppearancePalettes.PosterPlaceholder(palette, 2),
            AppearancePalettes.PosterPlaceholder(palette, 7));
    }

    [Theory]
    [InlineData(ResolvedPalette.BeFeastDark)]
    [InlineData(ResolvedPalette.Scope)]
    public void PosterPlaceholder_UsesDarkPaletteSurfacesForDarkPalettes(ResolvedPalette palette)
    {
        var seen = new HashSet<(AccentRgb, AccentRgb)>();
        for (int i = 0; i < AppearancePalettes.PosterPlaceholderCount; i++)
        {
            var (start, end) = AppearancePalettes.PosterPlaceholder(palette, i);
            Assert.Equal(0xFF, start.A);
            Assert.Equal(0xFF, end.A);
            Assert.False(start.IsLight, $"slot {i} start should be dark in {palette}");
            Assert.False(end.IsLight, $"slot {i} end should be dark in {palette}");
            seen.Add((start, end));
        }
        Assert.Equal(AppearancePalettes.PosterPlaceholderCount, seen.Count);

        // Dark palettes follow their own surface family (Scope plum != BeFeast Dark navy).
        Assert.NotEqual(
            AppearancePalettes.PosterPlaceholder(ResolvedPalette.BeFeastDark, 0),
            AppearancePalettes.PosterPlaceholder(ResolvedPalette.Scope, 0));
    }

    [Theory]
    [MemberData(nameof(AllPalettes))]
    public void WinUiAccentBrushes_FollowsActivePaletteWithReadableOnAccentText(ResolvedPalette palette)
    {
        bool dark = AppearancePalettes.IsDark(palette);
        AccentPalette accent = AppearancePalettes.Accent(Showing(palette));
        Dictionary<string, AccentRgb> brushes = accent.WinUiAccentBrushes(dark)
            .ToDictionary(entry => entry.Key, entry => entry.Color);

        BrandThemeColors expected = AppearancePalettes.Colors(palette);
        Assert.Equal(expected.Accent, brushes["AccentFillColorDefaultBrush"]);
        Assert.Equal(expected.Accent, brushes["TextControlBorderBrushFocused"]);
        Assert.Equal(expected.Accent, brushes["ToggleSwitchFillOn"]);
        Assert.Equal(expected.Accent, brushes["CheckBoxCheckBackgroundFillChecked"]);
        Assert.Equal(expected.Accent, brushes["RadioButtonOuterEllipseCheckedStroke"]);
        Assert.Equal(expected.Accent, brushes["AccentButtonBackground"]);
        Assert.Equal(expected.Accent, brushes["SelectorBarItemPillFill"]);
        Assert.Equal(expected.Accent, brushes["ListViewItemSelectionIndicatorBrush"]);
        Assert.Equal(expected.Accent, brushes["ToggleButtonBackgroundChecked"]);
        Assert.Equal(expected.Accent, brushes["SliderTrackValueFill"]);
        Assert.Equal(expected.Accent, brushes["SliderThumbBackground"]);
        Assert.Equal(expected.Accent, brushes["ProgressBarForeground"]);
        Assert.Equal(expected.Accent, brushes["ProgressRingForegroundThemeBrush"]);
        Assert.Equal(expected.Accent, brushes["ComboBoxItemPillFillBrush"]);
        AssertReadableSelection(brushes, palette.ToString());
        Assert.Equal(expected.OnAccent, brushes["ToggleButtonForegroundChecked"]);
        Assert.Equal(expected.Link, brushes["HyperlinkButtonForeground"]);
        Assert.Equal(expected.OnAccent, brushes["TextOnAccentFillColorPrimaryBrush"]);
        Assert.Equal(expected.OnAccent, brushes["ToggleSwitchKnobFillOn"]);
        Assert.Equal(expected.OnAccent, brushes["CheckBoxCheckGlyphForegroundChecked"]);
        Assert.Equal(expected.OnAccent, brushes["RadioButtonCheckGlyphFill"]);
        Assert.Equal(expected.OnAccent, brushes["AccentButtonForeground"]);
        Assert.Equal(expected.Link, brushes["AccentTextFillColorPrimaryBrush"]);
        AssertReadableUnderThePointer(brushes, dark ? expected.Canvas : new AccentRgb(0xFF, 0xFF, 0xFF, 0xFF), palette.ToString());
        Assert.Equal(expected.Accent.WithAlpha(0xCC), brushes["AccentFillColorTertiaryBrush"]);
        Assert.Equal(expected.OnAccent.WithAlpha(0xB3), brushes["TextOnAccentFillColorSecondaryBrush"]);
        AtLeast(4.5, brushes["TextOnAccentFillColorPrimaryBrush"], brushes["AccentFillColorDefaultBrush"],
            $"WinUI on-accent text in {palette}");
    }

    [Fact]
    public void WinUiAccentBrushes_FollowsWindowsSystemAccentWhenSourceIsSystem()
    {
        AccentRgb sysBase = new(0xFF, 0xD1, 0x34, 0x38);
        AccentRgb sysDark1 = new(0xFF, 0xB0, 0x26, 0x2A);
        AccentRgb sysDark2 = new(0xFF, 0x8C, 0x1A, 0x1E);
        AccentRgb sysDark3 = new(0xFF, 0x5C, 0x0F, 0x12);
        AccentRgb sysLight1 = new(0xFF, 0xE8, 0x5D, 0x60);
        AccentRgb sysLight2 = new(0xFF, 0xF5, 0x8A, 0x8C);
        AccentRgb sysLight3 = new(0xFF, 0xFF, 0xB8, 0xB9);

        AccentPalette sys = AccentPalette.FromSystem(sysBase, sysDark1, sysDark2, sysDark3, sysLight1, sysLight2, sysLight3);
        var light = sys.WinUiAccentBrushes(dark: false).ToDictionary(e => e.Key, e => e.Color);
        var dark = sys.WinUiAccentBrushes(dark: true).ToDictionary(e => e.Key, e => e.Color);

        Assert.Equal(sysBase, light["AccentFillColorDefaultBrush"]);
        Assert.Equal(sysBase, light["TextControlBorderBrushFocused"]);
        Assert.Equal(sysLight2, dark["AccentFillColorDefaultBrush"]);
        Assert.Equal(sysLight2, dark["TextControlBorderBrushFocused"]);
        Assert.Equal(sysDark3, dark["TextOnAccentFillColorPrimaryBrush"]);
        AssertReadableSelection(light, "light");
        AssertReadableSelection(dark, "dark");
        AssertReadableUnderThePointer(light, new AccentRgb(0xFF, 0xFF, 0xFF, 0xFF), "light");
        Assert.Equal(sysBase, light["TextControlSelectionHighlightColor"]); // dark enough as it is
    }

    [Fact]
    public void WinUiAccentBrushes_UnderThePointerIsNoPalerThanASystemAccentThatIsPaleItself()
    {
        AccentRgb orange = new(0xFF, 0xF7, 0x63, 0x0C), any = new(0xFF, 0x80, 0x80, 0x80), white = new(0xFF, 0xFF, 0xFF, 0xFF);
        AccentPalette sys = AccentPalette.FromSystem(orange, any, any, any, any, any, any);
        var light = sys.WinUiAccentBrushes(dark: false).ToDictionary(e => e.Key, e => e.Color);
        Assert.Equal(white, light["AccentButtonForeground"]);

        AccentRgb shown = Over(light["AccentButtonBackgroundPointerOver"], white);

        // As readable as at rest, and not a jump to another colour.
        AtLeast(Contrast(white, orange), white, shown, "a pale accent under the pointer");
        Assert.InRange(Contrast(white, shown), 0, Contrast(white, orange) + 0.2);
    }

    /// <summary>Under the pointer a tenth of the window shows through the accent, and its text stays readable.</summary>
    private static void AssertReadableUnderThePointer(Dictionary<string, AccentRgb> brushes, AccentRgb window, string what)
    {
        foreach (string key in new[]
            { "AccentFillColorSecondaryBrush", "AccentButtonBackgroundPointerOver", "ToggleButtonBackgroundCheckedPointerOver" })
        {
            Assert.Equal(0xE6, brushes[key].A);
            AtLeast(4.5, brushes["AccentButtonForegroundPointerOver"], Over(brushes[key], window), $"{key} in {what}");
        }
    }

    /// <summary>Windows writes selected text in white, whatever the colour behind it.</summary>
    private static void AssertReadableSelection(Dictionary<string, AccentRgb> brushes, string what)
    {
        foreach (string key in new[] { "AccentFillColorSelectedTextBackgroundBrush", "TextControlSelectionHighlightColor" })
        {
            Assert.Equal(0xFF, brushes[key].A);
            AtLeast(4.5, new AccentRgb(0xFF, 0xFF, 0xFF, 0xFF), brushes[key], $"{key} in {what}");
        }
    }

    /// <summary>The appearance in which <paramref name="active"/> is on screen.</summary>
    private static ResolvedAppearance Showing(ResolvedPalette active)
    {
        var settings = new AppSettings();
        AppearancePalettes.Select(settings, active switch
        {
            ResolvedPalette.Riviera => AppearancePalette.Riviera,
            ResolvedPalette.AzureLight => AppearancePalette.AzureLight,
            ResolvedPalette.Scope => AppearancePalette.Scope,
            _ => AppearancePalette.BeFeast,
        });
        ResolvedAppearance shown = AppearancePalettes.Resolve(settings, systemDark: active == ResolvedPalette.BeFeastDark);
        Assert.Equal(active, shown.Active);
        return shown;
    }

    private static AccentRgb Over(AccentRgb top, AccentRgb bottom)
    {
        byte Mix(byte t, byte b) => (byte)Math.Round((t * top.A + b * (255 - top.A)) / 255.0);
        return new AccentRgb(0xFF, Mix(top.R, bottom.R), Mix(top.G, bottom.G), Mix(top.B, bottom.B));
    }

    private static void AtLeast(double minimum, AccentRgb foreground, AccentRgb background, string what)
    {
        double ratio = Contrast(foreground, background);
        Assert.True(ratio >= minimum, $"{what}: {ratio:F2}:1, expected at least {minimum}:1");
    }

    private static double Contrast(AccentRgb foreground, AccentRgb background)
    {
        // WCAG 2 contrast ratio.
        static double Luminance(AccentRgb c)
        {
            static double Linear(byte channel)
            {
                double v = channel / 255.0;
                return v <= 0.03928 ? v / 12.92 : Math.Pow((v + 0.055) / 1.055, 2.4);
            }
            return 0.2126 * Linear(c.R) + 0.7152 * Linear(c.G) + 0.0722 * Linear(c.B);
        }
        double a = Luminance(foreground), b = Luminance(background);
        return (Math.Max(a, b) + 0.05) / (Math.Min(a, b) + 0.05);
    }
}
