//! The BeFeast brand palette shared by every OK Player shell (#791).
//!
//! `brand/palette.json` at the repository root is the one source of the
//! application's colours. It is embedded at build time and turned into GTK
//! `@define-color` entries for the stylesheet, plus Cairo colours for the few
//! surfaces drawn by hand. The shell keeps no hex copies of these values.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

use okp_core::desktop_theme::{DesktopTheme, ink_on, mix, readable};
use okp_core::settings::{ResolvedAppearance, ResolvedPalette};
use serde::Deserialize;

const PALETTE_JSON: &str = include_str!("../../../../brand/palette.json");

/// Semantic roles every scheme of the palette defines, in stylesheet order.
pub(crate) const ROLES: [&str; 16] = [
    "canvas",
    "surface",
    "surfaceRaised",
    "text",
    "textMuted",
    "border",
    "borderSubtle",
    "accent",
    "onAccent",
    "selected",
    "focus",
    "link",
    "success",
    "warning",
    "danger",
    "info",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scheme {
    Light,
    Dark,
}

impl Scheme {
    #[cfg(test)]
    pub(crate) const ALL: [Scheme; 2] = [Scheme::Light, Scheme::Dark];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Scheme::Light => "light",
            Scheme::Dark => "dark",
        }
    }
}

#[derive(Deserialize)]
struct PaletteFile {
    light: BTreeMap<String, String>,
    dark: BTreeMap<String, String>,
}

/// One colour, as the 8-bit channels `#RRGGBB` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rgb {
    pub(crate) red: u8,
    pub(crate) green: u8,
    pub(crate) blue: u8,
}

impl Rgb {
    fn parse(hex: &str) -> Option<Self> {
        let digits = hex.strip_prefix('#')?;
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
        Some(Self {
            red: channel(0)?,
            green: channel(2)?,
            blue: channel(4)?,
        })
    }

    /// Channels scaled to `0.0..=1.0` for Cairo.
    pub(crate) fn unit(self) -> (f64, f64, f64) {
        (
            f64::from(self.red) / 255.0,
            f64::from(self.green) / 255.0,
            f64::from(self.blue) / 255.0,
        )
    }

    /// Six-digit `#RRGGBB` string for Pango markup.
    pub(crate) fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.red, self.green, self.blue)
    }
}

impl From<[u8; 3]> for Rgb {
    fn from([red, green, blue]: [u8; 3]) -> Self {
        Self { red, green, blue }
    }
}

impl From<Rgb> for [u8; 3] {
    fn from(rgb: Rgb) -> Self {
        [rgb.red, rgb.green, rgb.blue]
    }
}

struct Palette {
    light: BTreeMap<&'static str, Rgb>,
    dark: BTreeMap<&'static str, Rgb>,
}

static PALETTE: LazyLock<Palette> = LazyLock::new(|| parse(PALETTE_JSON));

fn parse(json: &str) -> Palette {
    let file: PaletteFile =
        serde_json::from_str(json).expect("brand/palette.json must be valid palette JSON");
    let scheme = |name: &str, values: &BTreeMap<String, String>| {
        ROLES
            .iter()
            .map(|&role| {
                let hex = values
                    .get(role)
                    .unwrap_or_else(|| panic!("brand/palette.json {name} lacks `{role}`"));
                let rgb = Rgb::parse(hex).unwrap_or_else(|| {
                    panic!("brand/palette.json {name}.{role} is not #RRGGBB: {hex}")
                });
                (role, rgb)
            })
            .collect::<BTreeMap<_, _>>()
    };
    Palette {
        light: scheme("light", &file.light),
        dark: scheme("dark", &file.dark),
    }
}

/// The colour a scheme assigns to a semantic role from [`ROLES`] in the default BeFeast palette.
pub(crate) fn color(scheme: Scheme, role: &str) -> Rgb {
    let values = match scheme {
        Scheme::Light => &PALETTE.light,
        Scheme::Dark => &PALETTE.dark,
    };
    *values
        .get(role)
        .unwrap_or_else(|| panic!("unknown palette role `{role}`"))
}

const fn rgb(hex: u32) -> Rgb {
    Rgb {
        red: ((hex >> 16) & 0xFF) as u8,
        green: ((hex >> 8) & 0xFF) as u8,
        blue: (hex & 0xFF) as u8,
    }
}

/// Colour a resolved OK Player palette assigns to a semantic role.
/// Riviera, Azure Light, and Scope tokens match macOS OK Player III (1392.24).
pub(crate) fn palette_color(palette: ResolvedPalette, role: &str) -> Rgb {
    match palette {
        ResolvedPalette::BeFeastLight => color(Scheme::Light, role),
        ResolvedPalette::BeFeastDark => color(Scheme::Dark, role),
        ResolvedPalette::Riviera => match role {
            "canvas" => rgb(0xF9FCFB),
            "surface" => rgb(0xF4F9F8),
            "surfaceRaised" => rgb(0xE7F3F1),
            "text" => rgb(0x102E3A),
            "textMuted" => rgb(0x526971),
            "border" => rgb(0x688C8F),
            "borderSubtle" => rgb(0xB9D6D7),
            "accent" => rgb(0x006F73),
            "onAccent" => rgb(0xFFFFFF),
            "selected" => rgb(0xDFEEEE),
            "focus" => rgb(0x147C7B),
            "link" => rgb(0x065B61),
            "info" => rgb(0x106369),
            _ => color(Scheme::Light, role),
        },
        ResolvedPalette::AzureLight => match role {
            "canvas" => rgb(0xF1F7FF),
            "surface" => rgb(0xF8FBFF),
            "surfaceRaised" | "onAccent" => rgb(0xFFFFFF),
            "text" => rgb(0x102C4C),
            "textMuted" => rgb(0x405D7B),
            "border" => rgb(0x607FA0),
            "borderSubtle" => rgb(0xC5DCF3),
            "accent" => rgb(0x006AC9),
            "selected" => rgb(0xD7EBFF),
            "focus" => rgb(0x0066BD),
            "link" => rgb(0x0059AE),
            "info" => rgb(0x27496D),
            _ => color(Scheme::Light, role),
        },
        ResolvedPalette::Scope => match role {
            "canvas" => rgb(0x23152F),
            "surface" => rgb(0x2E233B),
            "surfaceRaised" => rgb(0x413750),
            "text" => rgb(0xFFF8F4),
            "textMuted" => rgb(0xE6D9ED),
            "border" => rgb(0x9D89A6),
            "borderSubtle" => rgb(0x52415E),
            "accent" => rgb(0xFFD2B2),
            "onAccent" => rgb(0x351A20),
            "selected" => rgb(0x52415E),
            "focus" => rgb(0xFFB381),
            "link" => rgb(0xFFE7D4),
            "info" => rgb(0xF1C9F3),
            _ => color(Scheme::Dark, role),
        },
        ResolvedPalette::DesktopLight => desktop_color(Scheme::Light, role),
        ResolvedPalette::DesktopDark => desktop_color(Scheme::Dark, role),
    }
}

thread_local! {
    /// Styles and drawings belong to the GTK thread, so the theme does too.
    static DESKTOP_THEME: RefCell<Option<DesktopTheme>> = const { RefCell::new(None) };
}

pub(crate) fn set_desktop_theme(theme: Option<DesktopTheme>) {
    DESKTOP_THEME.set(theme);
}

pub(crate) fn desktop_theme() -> Option<DesktopTheme> {
    DESKTOP_THEME.with_borrow(Clone::clone)
}

fn desktop_color(scheme: Scheme, role: &str) -> Rgb {
    DESKTOP_THEME
        .with_borrow(|theme| theme.as_ref().and_then(|theme| theme_role(theme, role)))
        .map_or_else(|| color(scheme, role), Rgb::from)
}

fn theme_role(theme: &DesktopTheme, role: &str) -> Option<[u8; 3]> {
    Some(match role {
        "canvas" => theme.canvas,
        "surface" => theme.surface,
        "surfaceRaised" => theme.surface_raised,
        "text" => theme.text,
        "textMuted" => theme.text_muted,
        "border" => theme.border,
        "borderSubtle" => theme.border_subtle,
        "accent" | "focus" => theme.accent,
        "onAccent" => theme.on_accent,
        "selected" => theme.selected,
        "link" => theme.link,
        "success" => theme.success,
        "warning" => theme.warning,
        "danger" => theme.danger,
        "info" => theme.info,
        _ => return None,
    })
}

fn encode_palette(palette: ResolvedPalette) -> u8 {
    match palette {
        ResolvedPalette::BeFeastLight => 0,
        ResolvedPalette::BeFeastDark => 1,
        ResolvedPalette::Riviera => 2,
        ResolvedPalette::AzureLight => 3,
        ResolvedPalette::Scope => 4,
        ResolvedPalette::DesktopLight => 5,
        ResolvedPalette::DesktopDark => 6,
    }
}

fn decode_palette(value: u8) -> ResolvedPalette {
    match value {
        0 => ResolvedPalette::BeFeastLight,
        2 => ResolvedPalette::Riviera,
        3 => ResolvedPalette::AzureLight,
        4 => ResolvedPalette::Scope,
        5 => ResolvedPalette::DesktopLight,
        6 => ResolvedPalette::DesktopDark,
        _ => ResolvedPalette::BeFeastDark,
    }
}

static ACTIVE_LIGHT_PALETTE: AtomicU8 = AtomicU8::new(0); // BeFeastLight
static ACTIVE_DARK_PALETTE: AtomicU8 = AtomicU8::new(1); // BeFeastDark
static ACTIVE_PALETTE: AtomicU8 = AtomicU8::new(1); // BeFeastDark

pub(crate) fn set_active_appearance(appearance: ResolvedAppearance) {
    ACTIVE_LIGHT_PALETTE.store(encode_palette(appearance.light_palette), Ordering::Relaxed);
    ACTIVE_DARK_PALETTE.store(encode_palette(appearance.dark_palette), Ordering::Relaxed);
    ACTIVE_PALETTE.store(encode_palette(appearance.active), Ordering::Relaxed);
}

pub(crate) fn active_palette() -> ResolvedPalette {
    decode_palette(ACTIVE_PALETTE.load(Ordering::Relaxed))
}

/// Colour for Cairo drawings matching the current active resolved palette (Light or Dark).
pub(crate) fn active_surface_color(role: &str) -> Rgb {
    palette_color(active_palette(), role)
}

/// The GTK colour name the stylesheet uses for a role, e.g. `surfaceRaised`
/// in the dark scheme becomes `okp_dark_surface_raised`.
pub(crate) fn css_color_name(scheme: Scheme, role: &str) -> String {
    let mut name = format!("okp_{}_", scheme.key());
    for character in role.chars() {
        if character.is_ascii_uppercase() {
            name.push('_');
            name.push(character.to_ascii_lowercase());
        } else {
            name.push(character);
        }
    }
    name
}

/// `@define-color` entries for every role of both schemes (default BeFeast).
pub(crate) fn css_definitions() -> String {
    css_definitions_for(
        ResolvedPalette::BeFeastLight,
        ResolvedPalette::BeFeastDark,
        ResolvedPalette::BeFeastDark,
    )
}

/// The video stage is dark glass in every palette, so the transport stays legible on any
/// frame. Its accent is the active palette's, never the paired dark palette's: Riviera's
/// stage is teal and Azure Light's blue, not Scope's peach. This is the accent for thin
/// marks on that glass (checkmarks, underlines, a delay readout): the accent itself where
/// it is already a light colour (Scope), the dark scheme's link for BeFeast dark, and the
/// accent lifted 35 % towards white for a light palette, whose accent is too deep to read
/// on #111219 (Riviera #59A1A4 6.28:1, Azure Light #599EDC 6.54:1).
pub(crate) fn stage_accent_fg(active: ResolvedPalette) -> Rgb {
    match active {
        ResolvedPalette::Scope => palette_color(active, "accent"),
        ResolvedPalette::BeFeastDark => palette_color(active, "link"),
        ResolvedPalette::BeFeastLight | ResolvedPalette::Riviera | ResolvedPalette::AzureLight => {
            mix_toward_white(palette_color(active, "accent"), 0.35)
        }
        // Any hue can arrive here, so lift it as far as the glass needs.
        ResolvedPalette::DesktopLight | ResolvedPalette::DesktopDark => {
            readable(palette_color(active, "accent").into(), &[STAGE_GLASS], 4.5).into()
        }
    }
}

/// The cinema glass, opaque: `cinema_drawer_bg` without its alpha.
const STAGE_GLASS: [u8; 3] = [0x11, 0x12, 0x19];

/// Fills on the stage glass: the played part of the timeline, the Play button. A light
/// desktop theme may bring an accent as dark as the glass; the other palettes do not.
pub(crate) fn stage_accent(active: ResolvedPalette) -> Rgb {
    let accent = palette_color(active, "accent");
    match active {
        ResolvedPalette::DesktopLight | ResolvedPalette::DesktopDark => {
            readable(accent.into(), &[STAGE_GLASS], 3.0).into()
        }
        _ => accent,
    }
}

fn stage_on_accent(active: ResolvedPalette) -> Rgb {
    match active {
        ResolvedPalette::DesktopLight | ResolvedPalette::DesktopDark => ink_on(
            stage_accent(active).into(),
            palette_color(active, "canvas").into(),
        )
        .into(),
        _ => palette_color(active, "onAccent"),
    }
}

/// Small text in the accent on a dark window. Only a desktop theme needs a colour of its
/// own here: its accent is adjusted for fills and marks, not for text.
fn dark_accent_text(dark: ResolvedPalette) -> Rgb {
    let role = if dark == ResolvedPalette::DesktopDark {
        "link"
    } else {
        "accent"
    };
    palette_color(dark, role)
}

/// Ink on the stage glass: the active palette's own text where it is a dark palette, the
/// neutral dark scheme's otherwise (a light palette's text is navy).
pub(crate) fn stage_ink(active: ResolvedPalette, role: &str) -> Rgb {
    if active.is_dark() {
        palette_color(active, role)
    } else {
        color(Scheme::Dark, role)
    }
}

/// The stage colour for a role, for the surfaces drawn by hand (timeline, volume, lyrics).
pub(crate) fn active_stage_color(role: &str) -> Rgb {
    let active = active_palette();
    match role {
        "accent" => stage_accent(active),
        "onAccent" => stage_on_accent(active),
        "accentFg" => stage_accent_fg(active),
        _ => stage_ink(active, role),
    }
}

fn mix_toward_white(rgb: Rgb, amount: f64) -> Rgb {
    let lift = |channel: u8| {
        let value = f64::from(channel);
        (value + (255.0 - value) * amount).round().clamp(0.0, 255.0) as u8
    };
    Rgb {
        red: lift(rgb.red),
        green: lift(rgb.green),
        blue: lift(rgb.blue),
    }
}

/// The five `@okp_stage_*` colours for the active palette. Surface and border are the
/// palette's own only in Scope; elsewhere the neutral cinema glass the transport sits on.
fn stage_css_for(active: ResolvedPalette) -> String {
    let (surface, border) = if active == ResolvedPalette::Scope {
        ("@okp_dark_surface", "@okp_dark_border_subtle")
    } else {
        (
            "@okp_dark_cinema_drawer_bg",
            "@okp_dark_cinema_glass_border",
        )
    };
    let mut css = String::new();
    let _ = writeln!(css, "        @define-color okp_stage_surface {surface};");
    let _ = writeln!(css, "        @define-color okp_stage_border {border};");
    for (name, rgb) in [
        ("okp_stage_accent", stage_accent(active)),
        ("okp_stage_on_accent", stage_on_accent(active)),
        ("okp_stage_accent_fg", stage_accent_fg(active)),
    ] {
        let _ = writeln!(css, "        @define-color {name} {};", rgb.hex());
    }
    css
}

/// `@define-color` entries for a light/dark palette pair, and the stage colours of the
/// palette that is active.
pub(crate) fn css_definitions_for(
    light_palette: ResolvedPalette,
    dark_palette: ResolvedPalette,
    active: ResolvedPalette,
) -> String {
    let mut css = String::from("\n        /* Generated from brand/palette.json (palette.rs). */\n");
    for (scheme, palette) in [(Scheme::Light, light_palette), (Scheme::Dark, dark_palette)] {
        for role in ROLES {
            let rgb = palette_color(palette, role);
            let _ = writeln!(
                css,
                "        @define-color {} #{:02X}{:02X}{:02X};",
                css_color_name(scheme, role),
                rgb.red,
                rgb.green,
                rgb.blue
            );
        }
    }
    let _ = writeln!(
        css,
        "        @define-color okp_dark_accent_fg {};",
        dark_accent_text(dark_palette).hex()
    );
    css.push_str(&shell_surface_css_for(light_palette, dark_palette));
    css.push_str(&stage_css_for(active));
    css
}

/// The window surfaces of a desktop theme. The glass over a video stays the neutral one.
fn desktop_surfaces(theme: &DesktopTheme) -> Vec<(&'static str, String)> {
    let hex = |color: [u8; 3]| Rgb::from(color).hex();
    let glass =
        |[red, green, blue]: [u8; 3], alpha: f64| format!("rgba({red}, {green}, {blue}, {alpha})");
    let (canvas, text, accent) = (theme.canvas, theme.text, theme.accent);
    let sidebar_ink = readable(theme.text_muted, &[theme.sidebar, theme.selected], 4.5);
    let mut surfaces = vec![
        ("sidebar_top", hex(theme.sidebar)),
        ("sidebar_mid", hex(theme.sidebar)),
        ("sidebar_bottom", hex(theme.sidebar)),
        ("sidebar_border", glass(text, 0.10)),
        ("sidebar_ink", hex(sidebar_ink)),
        ("sidebar_active_bg", hex(theme.selected)),
        ("hero_art_a", hex(mix(canvas, accent, 0.14))),
        ("hero_art_b", hex(mix(canvas, accent, 0.28))),
        ("hero_art_c", hex(mix(canvas, accent, 0.06))),
        ("osc_pill_bg", glass(accent, 0.12)),
        ("footer_pill_bg", hex(theme.surface_raised)),
    ];
    // Over a video the dark shell keeps the neutral glass of every dark palette.
    let bars = if theme.dark {
        [
            ("capsule_bg", glass(STAGE_GLASS, 0.90)),
            ("osc_glass_bg", glass(STAGE_GLASS, 0.95)),
            ("drawer_glass_bg", glass(STAGE_GLASS, 0.96)),
        ]
    } else {
        [
            ("capsule_bg", glass(canvas, 0.94)),
            ("osc_glass_bg", glass(canvas, 0.96)),
            ("drawer_glass_bg", glass(canvas, 0.97)),
        ]
    };
    surfaces.extend(bars);
    let rim = if theme.dark {
        glass([255; 3], 0.09)
    } else {
        glass(text, 0.11)
    };
    surfaces.push(("capsule_border", rim.clone()));
    surfaces.push(("osc_glass_border", rim));
    surfaces
}

fn shell_surface_css_for(light_palette: ResolvedPalette, dark_palette: ResolvedPalette) -> String {
    let light = match light_palette {
        ResolvedPalette::AzureLight => [
            ("sidebar_top", "#EAF3FD"),
            ("sidebar_mid", "#EAF3FD"),
            ("sidebar_bottom", "#EAF3FD"),
            ("sidebar_border", "rgba(16, 44, 76, 0.09)"),
            ("sidebar_ink", "#315172"),
            ("sidebar_active_bg", "#D7EBFF"),
            ("capsule_bg", "rgba(244, 248, 253, 0.94)"),
            ("capsule_border", "rgba(16, 44, 76, 0.11)"),
            ("hero_art_a", "#DCEEFF"),
            ("hero_art_b", "#B8DAFC"),
            ("hero_art_c", "#E8F3FF"),
            ("osc_glass_bg", "rgba(244, 248, 253, 0.96)"),
            ("osc_glass_border", "rgba(16, 44, 76, 0.11)"),
            ("osc_pill_bg", "rgba(0, 106, 201, 0.10)"),
            ("drawer_glass_bg", "rgba(246, 250, 255, 0.97)"),
            ("footer_pill_bg", "#E3EEF9"),
            ("cinema_glass_bg", "rgba(15, 16, 22, 0.95)"),
            ("cinema_drawer_bg", "rgba(17, 18, 25, 0.96)"),
            ("cinema_glass_border", "rgba(255, 255, 255, 0.09)"),
            ("cinema_capsule_bg", "rgba(15, 16, 22, 0.90)"),
        ],
        ResolvedPalette::Riviera => [
            ("sidebar_top", "#EDF5F4"),
            ("sidebar_mid", "#EDF5F4"),
            ("sidebar_bottom", "#EDF5F4"),
            ("sidebar_border", "rgba(16, 46, 58, 0.09)"),
            ("sidebar_ink", "#2F515B"),
            ("sidebar_active_bg", "#D7ECEA"),
            ("capsule_bg", "rgba(247, 251, 250, 0.94)"),
            ("capsule_border", "rgba(16, 46, 58, 0.11)"),
            ("hero_art_a", "#DFEFE7"),
            ("hero_art_b", "#C5DFDA"),
            ("hero_art_c", "#EEF6F5"),
            ("osc_glass_bg", "rgba(247, 251, 250, 0.96)"),
            ("osc_glass_border", "rgba(16, 46, 58, 0.11)"),
            ("osc_pill_bg", "rgba(0, 111, 115, 0.10)"),
            ("drawer_glass_bg", "rgba(248, 252, 251, 0.97)"),
            ("footer_pill_bg", "#E2EEEC"),
            ("cinema_glass_bg", "rgba(15, 16, 22, 0.95)"),
            ("cinema_drawer_bg", "rgba(17, 18, 25, 0.96)"),
            ("cinema_glass_border", "rgba(255, 255, 255, 0.09)"),
            ("cinema_capsule_bg", "rgba(15, 16, 22, 0.90)"),
        ],
        _ => [
            ("sidebar_top", "#F1F5FA"),
            ("sidebar_mid", "#F1F5FA"),
            ("sidebar_bottom", "#F1F5FA"),
            ("sidebar_border", "rgba(15, 23, 42, 0.09)"),
            ("sidebar_ink", "#334155"),
            ("sidebar_active_bg", "#E2EBF8"),
            ("capsule_bg", "rgba(249, 251, 254, 0.94)"),
            ("capsule_border", "rgba(15, 23, 42, 0.11)"),
            ("hero_art_a", "#E3ECF8"),
            ("hero_art_b", "#CFDDF1"),
            ("hero_art_c", "#F1F5FB"),
            ("osc_glass_bg", "rgba(250, 252, 255, 0.96)"),
            ("osc_glass_border", "rgba(15, 23, 42, 0.11)"),
            ("osc_pill_bg", "rgba(37, 99, 235, 0.10)"),
            ("drawer_glass_bg", "rgba(250, 252, 255, 0.97)"),
            ("footer_pill_bg", "#E9EEF5"),
            ("cinema_glass_bg", "rgba(15, 16, 22, 0.95)"),
            ("cinema_drawer_bg", "rgba(17, 18, 25, 0.96)"),
            ("cinema_glass_border", "rgba(255, 255, 255, 0.09)"),
            ("cinema_capsule_bg", "rgba(15, 16, 22, 0.90)"),
        ],
    };
    let dark = match dark_palette {
        ResolvedPalette::Scope => [
            ("sidebar_top", "#271A34"),
            ("sidebar_mid", "#271A34"),
            ("sidebar_bottom", "#271A34"),
            ("sidebar_border", "rgba(255, 248, 244, 0.08)"),
            ("sidebar_ink", "#D7C9E2"),
            ("sidebar_active_bg", "rgba(255, 210, 178, 0.15)"),
            ("capsule_bg", "rgba(15, 16, 22, 0.90)"),
            ("capsule_border", "rgba(255, 255, 255, 0.09)"),
            ("hero_art_a", "#39234B"),
            ("hero_art_b", "#4D2A55"),
            ("hero_art_c", "#2B1939"),
            ("osc_glass_bg", "rgba(15, 16, 22, 0.95)"),
            ("osc_glass_border", "rgba(255, 255, 255, 0.09)"),
            ("osc_pill_bg", "rgba(255, 210, 178, 0.14)"),
            ("drawer_glass_bg", "rgba(17, 18, 25, 0.96)"),
            ("footer_pill_bg", "#352746"),
            ("cinema_glass_bg", "rgba(15, 16, 22, 0.95)"),
            ("cinema_drawer_bg", "rgba(17, 18, 25, 0.96)"),
            ("cinema_glass_border", "rgba(255, 255, 255, 0.09)"),
            ("cinema_capsule_bg", "rgba(15, 16, 22, 0.90)"),
        ],
        _ => [
            ("sidebar_top", "#0D1729"),
            ("sidebar_mid", "#0D1729"),
            ("sidebar_bottom", "#0D1729"),
            ("sidebar_border", "rgba(255, 255, 255, 0.08)"),
            ("sidebar_ink", "#CBD5E1"),
            ("sidebar_active_bg", "rgba(96, 165, 250, 0.16)"),
            ("capsule_bg", "rgba(15, 16, 22, 0.90)"),
            ("capsule_border", "rgba(255, 255, 255, 0.09)"),
            ("hero_art_a", "#122546"),
            ("hero_art_b", "#1B3662"),
            ("hero_art_c", "#0B162C"),
            ("osc_glass_bg", "rgba(15, 16, 22, 0.95)"),
            ("osc_glass_border", "rgba(255, 255, 255, 0.09)"),
            ("osc_pill_bg", "rgba(96, 165, 250, 0.14)"),
            ("drawer_glass_bg", "rgba(17, 18, 25, 0.96)"),
            ("footer_pill_bg", "#172744"),
            ("cinema_glass_bg", "rgba(15, 16, 22, 0.95)"),
            ("cinema_drawer_bg", "rgba(17, 18, 25, 0.96)"),
            ("cinema_glass_border", "rgba(255, 255, 255, 0.09)"),
            ("cinema_capsule_bg", "rgba(15, 16, 22, 0.90)"),
        ],
    };

    let mut css = String::new();
    for (prefix, pairs) in [("okp_light", light), ("okp_dark", dark)] {
        for (name, value) in pairs {
            let _ = writeln!(css, "        @define-color {prefix}_{name} {value};");
        }
    }
    // Later definitions win, so a desktop theme overrides the defaults written above.
    if let Some(theme) = desktop_theme() {
        let prefix = match (light_palette, dark_palette) {
            (ResolvedPalette::DesktopLight, _) => "okp_light",
            (_, ResolvedPalette::DesktopDark) => "okp_dark",
            _ => return css,
        };
        for (name, value) in desktop_surfaces(&theme) {
            let _ = writeln!(css, "        @define-color {prefix}_{name} {value};");
        }
    }
    css
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_in_palettes_match_macos_1392_24_tokens() {
        assert_eq!(
            palette_color(ResolvedPalette::Riviera, "canvas"),
            rgb(0xF9FCFB)
        );
        assert_eq!(
            palette_color(ResolvedPalette::Riviera, "accent"),
            rgb(0x006F73)
        );
        assert_eq!(
            palette_color(ResolvedPalette::AzureLight, "canvas"),
            rgb(0xF1F7FF)
        );
        assert_eq!(
            palette_color(ResolvedPalette::AzureLight, "accent"),
            rgb(0x006AC9)
        );
        assert_eq!(
            palette_color(ResolvedPalette::Scope, "canvas"),
            rgb(0x23152F)
        );
        assert_eq!(
            palette_color(ResolvedPalette::Scope, "accent"),
            rgb(0xFFD2B2)
        );
        assert_eq!(
            palette_color(ResolvedPalette::Scope, "onAccent"),
            rgb(0x351A20)
        );

        let css = css_definitions_for(
            ResolvedPalette::AzureLight,
            ResolvedPalette::Scope,
            ResolvedPalette::AzureLight,
        );
        assert!(css.contains("@define-color okp_light_canvas #F1F7FF;"));
        assert!(css.contains("@define-color okp_light_accent #006AC9;"));
        assert!(css.contains("@define-color okp_dark_canvas #23152F;"));
        assert!(css.contains("@define-color okp_dark_accent #FFD2B2;"));
    }

    /// WCAG relative luminance contrast of two opaque colours.
    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let luminance = |rgb: Rgb| {
            let lin = |c: u8| {
                let c = f64::from(c) / 255.0;
                if c <= 0.03928 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(rgb.red) + 0.7152 * lin(rgb.green) + 0.0722 * lin(rgb.blue)
        };
        let (hi, lo) = {
            let (x, y) = (luminance(a), luminance(b));
            if x > y { (x, y) } else { (y, x) }
        };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn the_video_stage_takes_the_active_palettes_accent_not_the_paired_dark_one() {
        // Riviera and Azure Light pair with Scope for dark mode. Over a video the chrome is
        // dark, and before R6 it took Scope's peach and aubergine with it.
        for (active, accent) in [
            (ResolvedPalette::Riviera, "#006F73"),
            (ResolvedPalette::AzureLight, "#006AC9"),
            (ResolvedPalette::Scope, "#FFD2B2"),
        ] {
            let css = css_definitions_for(active, ResolvedPalette::Scope, active);
            assert!(
                css.contains(&format!("@define-color okp_stage_accent {accent};")),
                "{active:?}: {css}"
            );
            let surface = if active == ResolvedPalette::Scope {
                "@okp_dark_surface;"
            } else {
                "@okp_dark_cinema_drawer_bg;"
            };
            assert!(css.contains(&format!("@define-color okp_stage_surface {surface}")));
        }
        assert_eq!(stage_accent_fg(ResolvedPalette::Riviera).hex(), "#59A1A4");
        assert_eq!(
            stage_accent_fg(ResolvedPalette::AzureLight).hex(),
            "#599EDC"
        );
        assert_eq!(stage_accent_fg(ResolvedPalette::Scope).hex(), "#FFD2B2");
    }

    #[test]
    fn stage_colours_read_on_the_cinema_glass_in_every_palette() {
        let glass = rgb(0x111219);
        for active in [
            ResolvedPalette::BeFeastLight,
            ResolvedPalette::BeFeastDark,
            ResolvedPalette::Riviera,
            ResolvedPalette::AzureLight,
            ResolvedPalette::Scope,
        ] {
            let fg = contrast(stage_accent_fg(active), glass);
            assert!(
                fg >= 4.5,
                "{active:?} stage accent fg {fg:.2}:1 on the glass"
            );
            let cta = contrast(
                palette_color(active, "onAccent"),
                palette_color(active, "accent"),
            );
            assert!(cta >= 4.5, "{active:?} on-accent {cta:.2}:1 on the accent");
            let ink = contrast(stage_ink(active, "text"), glass);
            assert!(ink >= 7.0, "{active:?} stage ink {ink:.2}:1");
        }
    }

    /// The value GTK uses for a colour name: the last definition wins.
    fn defined<'a>(css: &'a str, name: &str) -> &'a str {
        let prefix = format!("@define-color {name} ");
        css.lines()
            .filter_map(|line| line.trim().strip_prefix(prefix.as_str()))
            .next_back()
            .unwrap_or_else(|| panic!("{name} is not defined"))
            .trim_end_matches(';')
    }

    #[test]
    fn a_desktop_theme_colours_the_window_and_only_when_chosen() {
        let load = |background: &str, foreground: &str, accent: &str| {
            let theme = DesktopTheme::from_omarchy_colors(&format!(
                "background = \"{background}\"\nforeground = \"{foreground}\"\naccent = \"{accent}\""
            ));
            assert!(theme.is_some());
            set_desktop_theme(theme);
        };

        load("#1a1b26", "#a9b1d6", "#7aa2f7");
        let dark = css_definitions_for(
            ResolvedPalette::AzureLight,
            ResolvedPalette::DesktopDark,
            ResolvedPalette::DesktopDark,
        );
        assert_eq!(defined(&dark, "okp_dark_canvas"), "#1A1B26");
        assert_eq!(defined(&dark, "okp_dark_accent"), "#7AA2F7");
        assert_eq!(defined(&dark, "okp_stage_accent"), "#7AA2F7");
        assert_eq!(defined(&dark, "okp_light_canvas"), "#F1F7FF");
        assert_eq!(defined(&dark, "okp_light_sidebar_top"), "#EAF3FD");

        // A switch to a light theme changes the same palette without a new choice.
        load("#faf4ed", "#575279", "#56949f");
        let light = css_definitions_for(
            ResolvedPalette::DesktopLight,
            ResolvedPalette::Scope,
            ResolvedPalette::DesktopLight,
        );
        assert_eq!(defined(&light, "okp_light_canvas"), "#FAF4ED");
        assert_eq!(
            defined(&light, "okp_light_capsule_bg"),
            "rgba(250, 244, 237, 0.94)"
        );
        assert_ne!(defined(&light, "okp_light_sidebar_top"), "#F1F5FA");
        assert_eq!(defined(&light, "okp_dark_canvas"), "#23152F");
        let glass = contrast(
            stage_accent_fg(ResolvedPalette::DesktopLight),
            STAGE_GLASS.into(),
        );
        assert!(glass >= 4.5, "accent on the video glass {glass:.2}");

        // A light theme with a nearly black accent: the timeline and Play stay visible.
        for accent in ["#000000", "#061559"] {
            load("#fafafa", "#101010", accent);
            let active = ResolvedPalette::DesktopLight;
            let fill = contrast(stage_accent(active), STAGE_GLASS.into());
            assert!(fill >= 3.0, "{accent} on the video glass {fill:.2}");
            let label = contrast(stage_on_accent(active), stage_accent(active));
            assert!(label >= 4.5, "{accent} label on Play {label:.2}");
            let css = css_definitions_for(active, ResolvedPalette::Scope, active);
            assert_eq!(
                defined(&css, "okp_stage_accent"),
                stage_accent(active).hex()
            );
        }

        // Small accent text on a dark window uses the readable colour, fills keep theirs.
        load("#222222", "#c2c2b0", "#6a7242");
        let muddy = css_definitions_for(
            ResolvedPalette::AzureLight,
            ResolvedPalette::DesktopDark,
            ResolvedPalette::DesktopDark,
        );
        let canvas = palette_color(ResolvedPalette::DesktopDark, "canvas");
        let text = Rgb::parse(defined(&muddy, "okp_dark_accent_fg")).unwrap();
        assert!(contrast(text, canvas) >= 4.5);
        let fill = Rgb::parse(defined(&muddy, "okp_dark_accent")).unwrap();
        assert!(contrast(fill, canvas) < 4.5);

        // The other palettes ignore the desktop theme.
        let azure = css_definitions_for(
            ResolvedPalette::AzureLight,
            ResolvedPalette::Scope,
            ResolvedPalette::AzureLight,
        );
        assert_eq!(defined(&azure, "okp_light_sidebar_top"), "#EAF3FD");
        assert_eq!(defined(&azure, "okp_dark_accent_fg"), "#FFD2B2");
        assert_eq!(defined(&azure, "okp_stage_accent"), "#006AC9");
    }
}
