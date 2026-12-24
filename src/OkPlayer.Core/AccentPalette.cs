namespace OkPlayer.App.Services;

/// <summary>An ARGB colour as plain bytes, so the accent math stays in the engine-agnostic Core (no
/// WinUI <c>Windows.UI.Color</c> dependency). The App layer converts to/from <c>Color</c>.</summary>
public readonly record struct AccentRgb(byte A, byte R, byte G, byte B)
{
    public AccentRgb WithAlpha(byte a) => this with { A = a };

    // Rec.601 luma; "light" accents need a dark glyph on top, dark ones a white glyph.
    public bool IsLight => 0.299 * R + 0.587 * G + 0.114 * B >= 140;

    /// <summary>This colour, darkened as far as white text on it needs (WCAG 4.5:1).</summary>
    public AccentRgb UnderWhiteText()
    {
        AccentRgb darker = this;
        for (int percent = 99; darker.UnderWhite < 4.5; percent--)
            darker = Darker(percent);
        return darker;
    }

    /// <summary>This colour as a control under the pointer has it: a tenth of the window shows through. When the
    /// window is white, that is darkened as far as white text on it needs (4.5:1, or what this colour gives at rest
    /// when that is less).</summary>
    public AccentRgb HoveredOnWhite()
    {
        double wanted = Math.Min(4.5, UnderWhite);
        AccentRgb hovered = WithAlpha(0xE6);
        for (int percent = 99; hovered.OnWhite().UnderWhite < wanted; percent--)
            hovered = Darker(percent).WithAlpha(0xE6);
        return hovered;
    }

    private AccentRgb Darker(int percent) =>
        new(A, (byte)(R * percent / 100), (byte)(G * percent / 100), (byte)(B * percent / 100));

    private AccentRgb OnWhite()
    {
        double part = A / 255.0;
        byte Mix(byte channel) => (byte)Math.Round(channel * part + 255 * (1 - part));
        return new(0xFF, Mix(R), Mix(G), Mix(B));
    }

    /// <summary>The contrast of white text on this colour (WCAG).</summary>
    private double UnderWhite => 1.05 / (Luminance + 0.05);

    private double Luminance
    {
        get
        {
            static double Linear(byte value) =>
                value / 255.0 is var part && part <= 0.04045 ? part / 12.92 : Math.Pow((part + 0.055) / 1.055, 2.4);
            return 0.2126 * Linear(R) + 0.7152 * Linear(G) + 0.0722 * Linear(B);
        }
    }
}

/// <summary>The full set of accent colours the app's brushes need, per theme — derived once here so the
/// (visual, untestable) brush mutation in the App layer is a thin mapping. Each theme has a fill accent, a
/// readable accent-text colour, a secondary accent text, the glyph colour on a filled accent, and a single
/// "over video" accent for the seek bar / A–B region.</summary>
public sealed record AccentPalette(
    AccentRgb AccentLight, AccentRgb TextLight, AccentRgb SecondaryLight, AccentRgb OnAccentLight,
    AccentRgb AccentDark, AccentRgb TextDark, AccentRgb SecondaryDark, AccentRgb OnAccentDark,
    AccentRgb OverVideo)
{
    // Alpha bytes for the translucent accent brushes: selection fill ~12–15%, tint ~10–12%, A–B region ~16%.
    public AccentRgb SelectionFillLight => AccentLight.WithAlpha(0x1F);
    public AccentRgb TintLight => AccentLight.WithAlpha(0x1A);
    public AccentRgb SelectionFillDark => AccentDark.WithAlpha(0x26);
    public AccentRgb TintDark => AccentDark.WithAlpha(0x1F);
    public AccentRgb AbRegion => OverVideo.WithAlpha(0x29);
    public AccentRgb OverVideoTint => OverVideo.WithAlpha(0x1F);
    // List selection is theme-invariant (one brush for both themes), so it tints off the light accent unless
    // the active palette names another base.
    public AccentRgb? ListAccent { get; init; }
    public AccentRgb ListSelected => (ListAccent ?? AccentLight).WithAlpha(0x1F);
    public AccentRgb ListSelectedHover => (ListAccent ?? AccentLight).WithAlpha(0x29);

    /// <summary>WinUI 3 standard-control accent brush keys and their colours for Light or Dark theme
    /// dictionaries (HighContrast stays untouched on Windows system colours). Keeps ToggleSwitch, CheckBox,
    /// RadioButton, SelectorBar, focused TextBox/PasswordBox, and primary ContentDialog/AccentButton controls
    /// aligned with the active palette accent — or with the Windows system accent when built via
    /// <see cref="FromSystem"/>.</summary>
    public IEnumerable<(string Key, AccentRgb Color)> WinUiAccentBrushes(bool dark)
    {
        AccentRgb accent = dark ? AccentDark : AccentLight;
        AccentRgb accentPressed = accent.WithAlpha(0xCC);
        AccentRgb text = dark ? TextDark : TextLight;
        AccentRgb secondaryText = dark ? SecondaryDark : SecondaryLight;
        AccentRgb onAccent = dark ? OnAccentDark : OnAccentLight;
        AccentRgb accentHover = !dark && onAccent == White ? accent.HoveredOnWhite() : accent.WithAlpha(0xE6);
        AccentRgb onAccentPressed = onAccent.WithAlpha(0xB3);
        AccentRgb selectedText = accent.UnderWhiteText(); // Windows writes selected text in white on any colour

        // Base Fluent v2 accent tokens
        yield return ("AccentFillColorDefaultBrush", accent);
        yield return ("AccentFillColorSecondaryBrush", accentHover);
        yield return ("AccentFillColorTertiaryBrush", accentPressed);
        yield return ("AccentFillColorSelectedTextBackgroundBrush", selectedText);
        yield return ("AccentTextFillColorPrimaryBrush", text);
        yield return ("AccentTextFillColorSecondaryBrush", secondaryText);
        yield return ("AccentTextFillColorTertiaryBrush", text.WithAlpha(0xCC));
        yield return ("TextOnAccentFillColorPrimaryBrush", onAccent);
        yield return ("TextOnAccentFillColorSecondaryBrush", onAccentPressed);
        yield return ("TextControlBorderBrushFocused", accent);

        // Control-specific WinUI 3 brushes (XamlControlsResources resolves their defaults via StaticResource
        // inside its own dictionary, so overriding only AccentFillColorDefaultBrush in a sibling dictionary
        // leaves every control on Windows' accent unless its own ThemeResource brush keys are overridden too).
        yield return ("ToggleSwitchFillOn", accent);
        yield return ("ToggleSwitchFillOnPointerOver", accentHover);
        yield return ("ToggleSwitchFillOnPressed", accentPressed);
        yield return ("ToggleSwitchKnobFillOn", onAccent);
        yield return ("ToggleSwitchKnobFillOnPointerOver", onAccent);
        yield return ("ToggleSwitchKnobFillOnPressed", onAccentPressed);

        yield return ("CheckBoxCheckBackgroundFillChecked", accent);
        yield return ("CheckBoxCheckBackgroundFillCheckedPointerOver", accentHover);
        yield return ("CheckBoxCheckBackgroundFillCheckedPressed", accentPressed);
        yield return ("CheckBoxCheckBackgroundStrokeChecked", accent);
        yield return ("CheckBoxCheckBackgroundStrokeCheckedPointerOver", accentHover);
        yield return ("CheckBoxCheckBackgroundStrokeCheckedPressed", accentPressed);
        yield return ("CheckBoxCheckGlyphForegroundChecked", onAccent);
        yield return ("CheckBoxCheckGlyphForegroundCheckedPointerOver", onAccent);
        yield return ("CheckBoxCheckGlyphForegroundCheckedPressed", onAccentPressed);

        yield return ("RadioButtonOuterEllipseCheckedStroke", accent);
        yield return ("RadioButtonOuterEllipseCheckedStrokePointerOver", accentHover);
        yield return ("RadioButtonOuterEllipseCheckedStrokePressed", accentPressed);
        yield return ("RadioButtonOuterEllipseCheckedFill", accent);
        yield return ("RadioButtonOuterEllipseCheckedFillPointerOver", accentHover);
        yield return ("RadioButtonOuterEllipseCheckedFillPressed", accentPressed);
        yield return ("RadioButtonCheckGlyphFill", onAccent);
        yield return ("RadioButtonCheckGlyphFillPointerOver", onAccent);
        yield return ("RadioButtonCheckGlyphFillPressed", onAccentPressed);

        yield return ("AccentButtonBackground", accent);
        yield return ("AccentButtonBackgroundPointerOver", accentHover);
        yield return ("AccentButtonBackgroundPressed", accentPressed);
        yield return ("AccentButtonForeground", onAccent);
        yield return ("AccentButtonForegroundPointerOver", onAccent);
        yield return ("AccentButtonForegroundPressed", onAccentPressed);

        yield return ("ToggleButtonBackgroundChecked", accent);
        yield return ("ToggleButtonBackgroundCheckedPointerOver", accentHover);
        yield return ("ToggleButtonBackgroundCheckedPressed", accentPressed);
        yield return ("ToggleButtonForegroundChecked", onAccent);
        yield return ("ToggleButtonForegroundCheckedPointerOver", onAccent);
        yield return ("ToggleButtonForegroundCheckedPressed", onAccentPressed);

        yield return ("SliderTrackValueFill", accent);
        yield return ("SliderTrackValueFillPointerOver", accentHover);
        yield return ("SliderTrackValueFillPressed", accentPressed);
        yield return ("SliderThumbBackground", accent);
        yield return ("SliderThumbBackgroundPointerOver", accentHover);
        yield return ("SliderThumbBackgroundPressed", accentPressed);

        yield return ("HyperlinkButtonForeground", text);
        yield return ("HyperlinkButtonForegroundPointerOver", secondaryText);
        yield return ("HyperlinkButtonForegroundPressed", text.WithAlpha(0xCC));

        yield return ("ProgressBarForeground", accent);
        yield return ("ProgressRingForegroundThemeBrush", accent);
        yield return ("ComboBoxItemPillFillBrush", accent);
        yield return ("TextControlSelectionHighlightColor", selectedText);

        yield return ("SelectorBarItemPillFill", accent);
        yield return ("ListViewItemSelectionIndicatorBrush", accent);
        yield return ("ListViewItemSelectionIndicatorPointerOverBrush", accentHover);
        yield return ("ListViewItemSelectionIndicatorPressedBrush", accentPressed);
        yield return ("NavigationViewSelectionIndicatorForeground", accent);
    }

    private static readonly AccentRgb White = new(0xFF, 0xFF, 0xFF, 0xFF);
    private static readonly AccentRgb NearBlack = new(0xFF, 0x1A, 0x1A, 0x1A);

    /// <summary>The app's own accent, used whenever the accent source is not "System". Derived from the
    /// embedded <c>brand/palette.json</c>: royal-blue fills with a white glyph in both themes, the palette's
    /// link colour for accent text (cyan on dark surfaces, where royal-blue text would be too dim), and the
    /// cyan focus colour over the dark video plane.</summary>
    public static AccentPalette Brand { get; } = FromBrand(BrandPalette.Default);

    /// <summary>Map a <see cref="BrandPalette"/> onto the accent slots.</summary>
    public static AccentPalette FromBrand(BrandPalette brand)
        => new(
            AccentLight: brand.Light.Accent,
            TextLight: brand.Light.Link,
            SecondaryLight: brand.Light.Accent,
            OnAccentLight: brand.Light.OnAccent,
            AccentDark: brand.Dark.Accent,
            TextDark: brand.Dark.Link,
            SecondaryDark: brand.Dark.Link,
            OnAccentDark: brand.Dark.OnAccent,
            OverVideo: brand.Dark.Focus);

    /// <summary>Build a palette from the Windows system accent and its shade ramp (UISettings
    /// Accent + AccentDark1–3 / AccentLight1–3). Light theme: base accent, darker shades for readable
    /// text, a glyph colour chosen by the accent's luminance. Dark theme + over-video: a lighter shade.</summary>
    public static AccentPalette FromSystem(
        AccentRgb baseAccent, AccentRgb dark1, AccentRgb dark2, AccentRgb dark3,
        AccentRgb light1, AccentRgb light2, AccentRgb light3)
        => new(
            AccentLight: baseAccent,
            TextLight: dark2,
            SecondaryLight: dark1,
            OnAccentLight: baseAccent.IsLight ? NearBlack : White,
            AccentDark: light2,
            TextDark: light2,
            SecondaryDark: light2,
            OnAccentDark: dark3,
            OverVideo: light2);
}
