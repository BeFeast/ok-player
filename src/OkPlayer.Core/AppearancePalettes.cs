namespace OkPlayer.App.Services;

/// <summary>The palette choices of Settings → Appearance, shared by every shell as
/// <c>appearance.palette</c> in settings.json.</summary>
public enum AppearancePalette { BeFeast, Riviera, AzureLight, Scope, Auto }

/// <summary>The Light/Dark/System switch (<c>appearance.theme</c>). It picks the side of the BeFeast palette;
/// the other palettes are light or dark by themselves.</summary>
public enum AppearanceMode { Light, Dark, Auto }

/// <summary>A concrete set of colours to paint with.</summary>
public enum ResolvedPalette { BeFeastLight, BeFeastDark, Riviera, AzureLight, Scope }

/// <summary>What the settings mean right now: the palette of the Light and of the Dark resource dictionary,
/// and the one that is active. With <paramref name="FollowsSystem"/> the shell leaves the choice between the
/// two dictionaries to Windows, so a system light/dark switch applies without any work here.</summary>
public sealed record ResolvedAppearance(
    ResolvedPalette Light, ResolvedPalette Dark, ResolvedPalette Active, bool FollowsSystem);

/// <summary>Resolves the persisted appearance choice and holds the colours of the named palettes. The rules and
/// the setting strings mirror <c>okp-core</c> (<c>AppearancePalette</c>, <c>resolve_appearance</c>,
/// <c>set_appearance_palette</c>), so a settings file means the same in every shell.</summary>
public static class AppearancePalettes
{
    /// <summary>Read an <c>appearance.palette</c> value. Missing and unknown values are BeFeast, the look of
    /// every settings file written before palettes existed.</summary>
    public static AppearancePalette Parse(string? value) => value?.Trim().ToLowerInvariant() switch
    {
        "riviera" => AppearancePalette.Riviera,
        "azurelight" or "azure light" or "azure_light" or "azure" => AppearancePalette.AzureLight,
        "scope" => AppearancePalette.Scope,
        "auto" => AppearancePalette.Auto,
        _ => AppearancePalette.BeFeast,
    };

    /// <summary>Read an <c>appearance.theme</c> value. Anything but Light/Dark ("Auto", "System", missing)
    /// follows Windows.</summary>
    public static AppearanceMode ParseMode(string? value) => value?.Trim().ToLowerInvariant() switch
    {
        "light" => AppearanceMode.Light,
        "dark" => AppearanceMode.Dark,
        _ => AppearanceMode.Auto,
    };

    /// <summary>Record a palette choice. Picking a named palette also remembers it as Auto's light or dark
    /// side; a light one brings Scope along as the dark side unless a dark side was already chosen.</summary>
    public static void Select(AppSettings settings, AppearancePalette palette)
    {
        settings.Palette = palette.ToString();
        switch (palette)
        {
            case AppearancePalette.BeFeast:
                settings.LightPalette = settings.DarkPalette = nameof(AppearancePalette.BeFeast);
                break;
            case AppearancePalette.Riviera:
            case AppearancePalette.AzureLight:
                settings.LightPalette = palette.ToString();
                if (settings.DarkPalette is null or nameof(AppearancePalette.BeFeast))
                    settings.DarkPalette = nameof(AppearancePalette.Scope);
                break;
            case AppearancePalette.Scope:
                settings.DarkPalette = nameof(AppearancePalette.Scope);
                break;
        }
    }

    public static ResolvedAppearance Resolve(AppSettings settings, bool systemDark)
    {
        ResolvedPalette light = Parse(settings.LightPalette) switch
        {
            AppearancePalette.Riviera => ResolvedPalette.Riviera,
            AppearancePalette.AzureLight => ResolvedPalette.AzureLight,
            _ => ResolvedPalette.BeFeastLight,
        };
        ResolvedPalette dark = Parse(settings.DarkPalette) == AppearancePalette.Scope
            ? ResolvedPalette.Scope
            : ResolvedPalette.BeFeastDark;

        switch (Parse(settings.Palette))
        {
            case AppearancePalette.Riviera:
                return new(ResolvedPalette.Riviera, dark, ResolvedPalette.Riviera, FollowsSystem: false);
            case AppearancePalette.AzureLight:
                return new(ResolvedPalette.AzureLight, dark, ResolvedPalette.AzureLight, FollowsSystem: false);
            case AppearancePalette.Scope:
                return new(light, ResolvedPalette.Scope, ResolvedPalette.Scope, FollowsSystem: false);
            case AppearancePalette.Auto:
                return new(light, dark, systemDark ? dark : light, FollowsSystem: true);
            default:
                AppearanceMode mode = ParseMode(settings.Theme);
                bool isDark = mode == AppearanceMode.Dark || (mode == AppearanceMode.Auto && systemDark);
                return new(ResolvedPalette.BeFeastLight, ResolvedPalette.BeFeastDark,
                    isDark ? ResolvedPalette.BeFeastDark : ResolvedPalette.BeFeastLight,
                    FollowsSystem: mode == AppearanceMode.Auto);
        }
    }

    public static bool IsDark(ResolvedPalette palette)
        => palette is ResolvedPalette.BeFeastDark or ResolvedPalette.Scope;

    public static bool IsBeFeast(ResolvedPalette palette)
        => palette is ResolvedPalette.BeFeastLight or ResolvedPalette.BeFeastDark;

    public static string DisplayName(ResolvedPalette palette) => palette switch
    {
        ResolvedPalette.Riviera => "Riviera",
        ResolvedPalette.AzureLight => "Azure Light",
        ResolvedPalette.Scope => "Scope",
        _ => "BeFeast",
    };

    public static string AccentLabel(ResolvedPalette palette) => palette switch
    {
        ResolvedPalette.Riviera => "Riviera teal",
        ResolvedPalette.AzureLight => "Azure blue",
        ResolvedPalette.Scope => "Scope apricot",
        _ => "OK Player blue",
    };

    public static BrandThemeColors Colors(ResolvedPalette palette) => palette switch
    {
        ResolvedPalette.BeFeastLight => BrandPalette.Default.Light,
        ResolvedPalette.BeFeastDark => BrandPalette.Default.Dark,
        ResolvedPalette.Riviera => Riviera,
        ResolvedPalette.AzureLight => AzureLight,
        ResolvedPalette.Scope => Scope,
        _ => throw new ArgumentOutOfRangeException(nameof(palette), palette, null),
    };

    /// <summary>The colours of the Light and Dark resource dictionaries for <paramref name="appearance"/>.</summary>
    public static BrandPalette Pair(ResolvedAppearance appearance)
        => new(DisplayName(appearance.Active), Colors(appearance.Light), Colors(appearance.Dark));

    /// <summary>The palette's own accent slots. What sits on the video, and the one list-selection brush both
    /// dictionaries share, follow the active palette rather than the paired dark one.</summary>
    public static AccentPalette Accent(ResolvedAppearance appearance)
        => AccentPalette.FromBrand(Pair(appearance)) with
        {
            OverVideo = OverVideoAccent(appearance.Active),
            ListAccent = appearance.Active == ResolvedPalette.Scope ? Scope.Accent : null,
        };

    /// <summary>The window's own canvas: BeFeast leaves the Mica backdrop visible, the named palettes paint
    /// their canvas over it.</summary>
    public static AccentRgb WindowTint(ResolvedPalette palette)
        => Colors(palette).Canvas.WithAlpha(IsBeFeast(palette) ? (byte)0x00 : (byte)0xFF);

    /// <summary>The control bar's glass over the video: neutral dark in every palette but Scope, which has its
    /// own dark surface.</summary>
    public static AccentRgb OscGlass(ResolvedPalette active)
        => active == ResolvedPalette.Scope ? Scope.Surface : NeutralGlass;

    public static AccentRgb OscBorder(ResolvedPalette active)
        => active == ResolvedPalette.Scope ? Scope.BorderSubtle : new AccentRgb(0x24, 0xFF, 0xFF, 0xFF);

    /// <summary>Number of rotating placeholder gradients for media cards without a poster.</summary>
    public const int PosterPlaceholderCount = 5;

    /// <summary>Rotating placeholder gradient for a card without a poster. Light palettes keep the original soft
    /// light gradients; dark palettes derive subtle dark gradients from the active palette's surfaces so a
    /// missing-poster thumbnail never flashes near-white on a dark canvas.</summary>
    public static (AccentRgb Start, AccentRgb End) PosterPlaceholder(ResolvedPalette palette, int index)
    {
        int slot = ((index % PosterPlaceholderCount) + PosterPlaceholderCount) % PosterPlaceholderCount;
        if (!IsDark(palette))
            return LightPosterGradients[slot];

        BrandThemeColors c = Colors(palette);
        return slot switch
        {
            0 => (c.SurfaceRaised, c.Surface),
            1 => (Blend(c.SurfaceRaised, c.BorderSubtle, 0.25), Blend(c.Surface, c.Canvas, 0.35)),
            2 => (Blend(c.SurfaceRaised, c.Selected, 0.35), c.Surface),
            3 => (Blend(c.Surface, c.BorderSubtle, 0.30), Blend(c.Surface, c.Canvas, 0.50)),
            _ => (Blend(c.SurfaceRaised, c.Info, 0.14), Blend(c.Surface, c.Selected, 0.25)),
        };
    }

    private static AccentRgb Blend(AccentRgb a, AccentRgb b, double t)
    {
        byte Mix(byte x, byte y) => (byte)Math.Round(x + (y - x) * t, MidpointRounding.AwayFromZero);
        return new AccentRgb(0xFF, Mix(a.R, b.R), Mix(a.G, b.G), Mix(a.B, b.B));
    }

    private static readonly (AccentRgb Start, AccentRgb End)[] LightPosterGradients =
    {
        (Hex("#E7EEF4"), Hex("#CFDCE8")),
        (Hex("#E6EEEB"), Hex("#CEDED7")),
        (Hex("#EFE9E2"), Hex("#DBD0C4")),
        (Hex("#EAEAF2"), Hex("#D3D3E4")),
        (Hex("#EDEAE6"), Hex("#D8D0C6")),
    };

    // The accents of the light palettes are too deep to read on the glass, so they are lifted 35 % to white.
    private static AccentRgb OverVideoAccent(ResolvedPalette active) => active switch
    {
        ResolvedPalette.Riviera or ResolvedPalette.AzureLight => TowardWhite(Colors(active).Accent, 0.35),
        ResolvedPalette.Scope => Scope.Accent,
        _ => BrandPalette.Default.Dark.Focus,
    };

    private static AccentRgb TowardWhite(AccentRgb c, double amount)
    {
        byte Lift(byte channel) => (byte)Math.Round(channel + (255 - channel) * amount, MidpointRounding.AwayFromZero);
        return new AccentRgb(c.A, Lift(c.R), Lift(c.G), Lift(c.B));
    }

    private static readonly AccentRgb NeutralGlass = new(0xFF, 0x16, 0x16, 0x19);

    private static AccentRgb Hex(string hex) => BrandPalette.ParseHex(hex);

    // The named palettes, with the values the macOS and Linux shells use. They define no status colours of
    // their own: those stay the shared ones of brand/palette.json.
    private static readonly BrandThemeColors Riviera = BrandPalette.Default.Light with
    {
        Canvas = Hex("#F9FCFB"), Surface = Hex("#F4F9F8"), SurfaceRaised = Hex("#E7F3F1"),
        Text = Hex("#102E3A"), TextMuted = Hex("#526971"), Border = Hex("#688C8F"), BorderSubtle = Hex("#B9D6D7"),
        Accent = Hex("#006F73"), OnAccent = Hex("#FFFFFF"), Selected = Hex("#DFEEEE"),
        Focus = Hex("#147C7B"), Link = Hex("#065B61"), Info = Hex("#106369"),
    };

    private static readonly BrandThemeColors AzureLight = BrandPalette.Default.Light with
    {
        Canvas = Hex("#F1F7FF"), Surface = Hex("#F8FBFF"), SurfaceRaised = Hex("#FFFFFF"),
        Text = Hex("#102C4C"), TextMuted = Hex("#405D7B"), Border = Hex("#607FA0"), BorderSubtle = Hex("#C5DCF3"),
        Accent = Hex("#006AC9"), OnAccent = Hex("#FFFFFF"), Selected = Hex("#D7EBFF"),
        Focus = Hex("#0066BD"), Link = Hex("#0059AE"), Info = Hex("#27496D"),
    };

    private static readonly BrandThemeColors Scope = BrandPalette.Default.Dark with
    {
        Canvas = Hex("#23152F"), Surface = Hex("#2E233B"), SurfaceRaised = Hex("#413750"),
        Text = Hex("#FFF8F4"), TextMuted = Hex("#E6D9ED"), Border = Hex("#9D89A6"), BorderSubtle = Hex("#52415E"),
        Accent = Hex("#FFD2B2"), OnAccent = Hex("#351A20"), Selected = Hex("#52415E"),
        Focus = Hex("#FFB381"), Link = Hex("#FFE7D4"), Info = Hex("#F1C9F3"),
    };
}
