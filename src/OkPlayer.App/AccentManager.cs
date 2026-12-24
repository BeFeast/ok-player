using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using OkPlayer.App.Services;
using Windows.Foundation;
using Windows.UI;
using Windows.UI.ViewManagement;

namespace OkPlayer.App;

/// <summary>Applies the chosen palette and accent to the design-system brushes at runtime. The surface/text
/// family comes from the palette picked in Settings (<see cref="AppearancePalettes"/>).
/// When <c>AccentSource == "System"</c> the accent follows the Windows personalization accent (and
/// live-updates when the user changes it); otherwise it is the palette's own. Works by mutating the shared
/// <see cref="SolidColorBrush"/> instances in place — the <c>Ok*</c> accent brushes live in
/// <c>ThemeDictionaries</c>, so changing each instance's <c>.Color</c> propagates to every
/// <c>{ThemeResource}</c> consumer without rebinding. The colour derivation is the pure, unit-tested
/// <see cref="AccentPalette"/>; this layer is just the WinUI glue.</summary>
internal static class AccentManager
{
    private static readonly UISettings _ui = new();
    private static DispatcherQueue? _dispatcher;
    private static LinearGradientBrush[]? _posterPlaceholders;

    /// <summary>Fill the palette brushes, wire the live-update path and apply the current accent once. Call
    /// on the UI thread at startup, after the app resources exist and before the first window: the palette
    /// brushes carry no Color in XAML.</summary>
    public static void Initialize()
    {
        _dispatcher = DispatcherQueue.GetForCurrentThread();
        // The OS accent and light/dark mode can change while we run (Settings → Personalization). This fires off-thread.
        _ui.ColorValuesChanged += OnSystemColorsChanged;
        Apply();
    }

    /// <summary>The appearance the current settings resolve to, with Windows' own light/dark mode.</summary>
    public static ResolvedAppearance Appearance
        => AppearancePalettes.Resolve(App.Settings.Current, _ui.GetColorValue(UIColorType.Background).R < 0x80);

    /// <summary>The current palette's own accent, whatever the accent source is.</summary>
    public static AccentPalette PaletteAccent => AppearancePalettes.Accent(Appearance);

    /// <summary>The active accent colour for the currently visible theme side (respects <c>AccentSource == "System"</c>).</summary>
    public static Color ActiveAccentColor
    {
        get
        {
            ResolvedAppearance appearance = Appearance;
            AccentPalette p = App.Settings.Current.AccentSource == "System"
                ? FromSystem()
                : AppearancePalettes.Accent(appearance);
            return ToColor(AppearancePalettes.IsDark(appearance.Active) ? p.AccentDark : p.AccentLight);
        }
    }

    /// <summary>The <see cref="ElementTheme"/> a window root must request: the active palette's side, or
    /// Default while the appearance follows Windows.</summary>
    public static ElementTheme RequestedTheme
    {
        get
        {
            var appearance = Appearance;
            if (appearance.FollowsSystem)
                return ElementTheme.Default;
            return AppearancePalettes.IsDark(appearance.Active) ? ElementTheme.Dark : ElementTheme.Light;
        }
    }

    /// <summary>The non-accent brushes: surfaces, text, strokes, error, the window canvas and the control
    /// bar's glass.</summary>
    private static void ApplySurfaces(ResolvedAppearance appearance)
    {
        BrandPalette pair = AppearancePalettes.Pair(appearance);
        foreach (var (key, color) in pair.ThemedBrushes(dark: false))
            if (FindThemed(key, "Light") is { } b) b.Color = ToColor(color);
        foreach (var (key, color) in pair.ThemedBrushes(dark: true))
            if (FindThemed(key, "Dark") is { } b) b.Color = ToColor(color);
        SetThemed("OkWindowTintBrush",
            AppearancePalettes.WindowTint(appearance.Light), AppearancePalettes.WindowTint(appearance.Dark));

        AccentRgb glass = AppearancePalettes.OscGlass(appearance.Active);
        SetFlat("OkOscFillBrush", glass.WithAlpha(0xC8));
        SetFlat("OkOscCapsuleBrush", glass.WithAlpha(0xE6));
        SetFlat("OkOscBorderBrush", AppearancePalettes.OscBorder(appearance.Active));
    }

    private static void OnSystemColorsChanged(UISettings sender, object args)
        => _dispatcher?.TryEnqueue(Apply);

    /// <summary>Push the current palette and accent into the brush instances. Idempotent; safe to call on
    /// every <c>Settings.Changed</c>.</summary>
    public static void Apply()
    {
        ResolvedAppearance appearance = Appearance;
        ApplySurfaces(appearance);
        AccentPalette p = App.Settings.Current.AccentSource == "System"
            ? FromSystem()
            : AppearancePalettes.Accent(appearance);

        SetThemed("OkAccentBrush", p.AccentLight, p.AccentDark);
        SetThemed("OkAccentTextBrush", p.TextLight, p.TextDark);
        SetThemed("OkAccentSecondaryTextBrush", p.SecondaryLight, p.SecondaryDark);
        SetThemed("OkAccentRailBrush", p.AccentLight, p.AccentDark);
        SetThemed("OkAccentSelectionFillBrush", p.SelectionFillLight, p.SelectionFillDark);
        SetThemed("OkAccentTintBrush", p.TintLight, p.TintDark);
        SetThemed("OkOnAccentBrush", p.OnAccentLight, p.OnAccentDark);

        foreach (var (key, color) in p.WinUiAccentBrushes(dark: false))
            if (FindThemed(key, "Light") is { } b) b.Color = ToColor(color);
        foreach (var (key, color) in p.WinUiAccentBrushes(dark: true))
            if (FindThemed(key, "Dark") is { } b) b.Color = ToColor(color);

        ApplyPosterPlaceholders(appearance.Active);

        // Over-video accents are theme-invariant (they sit on the dark video plane) — one bright shade.
        SetFlat("OkSeekFillBrush", p.OverVideo);
        SetFlat("OkOverVideoAccentBrush", p.OverVideo);
        SetFlat("OkAbRegionBrush", p.AbRegion);
        SetFlat("OkOverVideoAccentTintBrush", p.OverVideoTint);
        SetFlat("OkAccentListSelectedBrush", p.ListSelected);
        SetFlat("OkAccentListSelectedHoverBrush", p.ListSelectedHover);
    }

    private static AccentPalette FromSystem()
    {
        AccentRgb C(UIColorType t) { var c = _ui.GetColorValue(t); return new AccentRgb(c.A, c.R, c.G, c.B); }
        return AccentPalette.FromSystem(
            C(UIColorType.Accent),
            C(UIColorType.AccentDark1), C(UIColorType.AccentDark2), C(UIColorType.AccentDark3),
            C(UIColorType.AccentLight1), C(UIColorType.AccentLight2), C(UIColorType.AccentLight3));
    }

    private static void SetThemed(string key, AccentRgb light, AccentRgb dark)
    {
        if (FindThemed(key, "Light") is { } l) l.Color = ToColor(light);
        if (FindThemed(key, "Dark") is { } d) d.Color = ToColor(dark);
    }

    private static void SetFlat(string key, AccentRgb rgb)
    {
        if (FindFlat(Application.Current.Resources, key) is { } b) b.Color = ToColor(rgb);
    }

    internal static Color ToColor(AccentRgb c) => Color.FromArgb(c.A, c.R, c.G, c.B);

    // ---- brush lookup (the Ok* accent brushes live in ThemeDictionaries; over-video ones are flat) ----

    /// <summary>The live over-video accent brush, for visuals built in code: it recolours with the palette.</summary>
    internal static Brush OverVideoAccentBrush
        => FindFlat(Application.Current.Resources, "OkOverVideoAccentBrush")
            ?? new SolidColorBrush(ToColor(PaletteAccent.OverVideo));

    /// <summary>The live themed <c>Ok*</c> brush for <paramref name="theme"/>, or null for any other key.</summary>
    internal static Brush? ThemedBrush(string key, ElementTheme theme)
        => FindThemed(key, theme == ElementTheme.Dark ? "Dark" : "Light");

    /// <summary>Live placeholder gradient for a media card without a poster. Shared across Home and History;
    /// its stops update in place when the active palette changes.</summary>
    internal static Brush PosterPlaceholderBrush(int index)
    {
        EnsurePosterPlaceholders(Appearance.Active);
        int count = _posterPlaceholders!.Length;
        int slot = ((index % count) + count) % count;
        return _posterPlaceholders[slot];
    }

    private static void EnsurePosterPlaceholders(ResolvedPalette active)
    {
        if (_posterPlaceholders is not null)
            return;
        _posterPlaceholders = new LinearGradientBrush[AppearancePalettes.PosterPlaceholderCount];
        for (int i = 0; i < _posterPlaceholders.Length; i++)
        {
            var (start, end) = AppearancePalettes.PosterPlaceholder(active, i);
            _posterPlaceholders[i] = new LinearGradientBrush
            {
                StartPoint = new Point(0.1, 0),
                EndPoint = new Point(0.9, 1),
                GradientStops =
                {
                    new GradientStop { Color = ToColor(start), Offset = 0 },
                    new GradientStop { Color = ToColor(end), Offset = 1 },
                },
            };
        }
    }

    private static void ApplyPosterPlaceholders(ResolvedPalette active)
    {
        if (_posterPlaceholders is null)
            return;
        for (int i = 0; i < _posterPlaceholders.Length; i++)
        {
            var (start, end) = AppearancePalettes.PosterPlaceholder(active, i);
            _posterPlaceholders[i].GradientStops[0].Color = ToColor(start);
            _posterPlaceholders[i].GradientStops[1].Color = ToColor(end);
        }
    }

    private static SolidColorBrush? FindThemed(string key, string themeKey)
    {
        foreach (var md in Application.Current.Resources.MergedDictionaries)
            if (FindThemedIn(md, key, themeKey) is { } b)
                return b;
        return null;
    }

    private static SolidColorBrush? FindThemedIn(ResourceDictionary dict, string key, string themeKey)
    {
        if (dict.ThemeDictionaries.TryGetValue(themeKey, out var themeObj) && themeObj is ResourceDictionary themed
            && themed.TryGetValue(key, out var v) && v is SolidColorBrush b)
            return b;
        foreach (var md in dict.MergedDictionaries)
            if (FindThemedIn(md, key, themeKey) is { } found)
                return found;
        return null;
    }

    private static SolidColorBrush? FindFlat(ResourceDictionary dict, string key)
    {
        if (dict.TryGetValue(key, out var v) && v is SolidColorBrush b)
            return b;
        foreach (var md in dict.MergedDictionaries)
            if (FindFlat(md, key) is { } found)
                return found;
        return null;
    }
}
