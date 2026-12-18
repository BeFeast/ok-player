//! The BeFeast brand palette shared by every OK Player shell (#791).
//!
//! `brand/palette.json` at the repository root is the one source of the
//! application's colours. It is embedded at build time and turned into GTK
//! `@define-color` entries for the stylesheet, plus Cairo colours for the few
//! surfaces drawn by hand. The shell keeps no hex copies of these values.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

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
    }
}

fn encode_palette(palette: ResolvedPalette) -> u8 {
    match palette {
        ResolvedPalette::BeFeastLight => 0,
        ResolvedPalette::BeFeastDark => 1,
        ResolvedPalette::Riviera => 2,
        ResolvedPalette::AzureLight => 3,
        ResolvedPalette::Scope => 4,
    }
}

fn decode_palette(value: u8) -> ResolvedPalette {
    match value {
        0 => ResolvedPalette::BeFeastLight,
        2 => ResolvedPalette::Riviera,
        3 => ResolvedPalette::AzureLight,
        4 => ResolvedPalette::Scope,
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
    css_definitions_for(ResolvedPalette::BeFeastLight, ResolvedPalette::BeFeastDark)
}

/// The GTK colour name of a role in the palette that is active right now, e.g.
/// `onAccent` becomes `okp_active_on_accent`.
pub(crate) fn css_active_color_name(role: &str) -> String {
    css_color_name(Scheme::Light, role).replacen("okp_light_", "okp_active_", 1)
}

/// `@define-color okp_active_<role>` entries for the palette the window shows now.
///
/// Light and dark roles keep the pair a palette was chosen with (Azure Light pairs with
/// Scope, Scope with the last light palette), so a rule that names one scheme outright
/// paints the other palette's accent whenever the active one is from the opposite side.
/// Surfaces that follow the window - the shared side panel, the transport, History
/// thumbnails - name these instead.
pub(crate) fn css_active_definitions(active: ResolvedPalette) -> String {
    let mut css = String::new();
    for role in ROLES {
        let rgb = palette_color(active, role);
        let _ = writeln!(
            css,
            "        @define-color {} #{:02X}{:02X}{:02X};",
            css_active_color_name(role),
            rgb.red,
            rgb.green,
            rgb.blue
        );
    }
    css
}

/// `@define-color` entries for a specific light/dark palette pair.
pub(crate) fn css_definitions_for(
    light_palette: ResolvedPalette,
    dark_palette: ResolvedPalette,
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

        let css = css_definitions_for(ResolvedPalette::AzureLight, ResolvedPalette::Scope);
        assert!(css.contains("@define-color okp_light_canvas #F1F7FF;"));
        assert!(css.contains("@define-color okp_light_accent #006AC9;"));
        assert!(css.contains("@define-color okp_dark_canvas #23152F;"));
        assert!(css.contains("@define-color okp_dark_accent #FFD2B2;"));
    }

    #[test]
    fn active_roles_follow_the_palette_on_screen_not_its_pair() {
        // Scope keeps BeFeast Light as its light pair and Azure Light keeps Scope as its
        // dark pair; the active roles must still be the palette on screen.
        let scope = css_active_definitions(ResolvedPalette::Scope);
        assert!(scope.contains("@define-color okp_active_accent #FFD2B2;"));
        assert!(scope.contains("@define-color okp_active_on_accent #351A20;"));
        assert!(!scope.contains("#2563EB"));

        let riviera = css_active_definitions(ResolvedPalette::Riviera);
        assert!(riviera.contains("@define-color okp_active_accent #006F73;"));

        let azure = css_active_definitions(ResolvedPalette::AzureLight);
        assert!(azure.contains("@define-color okp_active_accent #006AC9;"));
        assert!(!azure.contains("#FFD2B2"));

        assert_eq!(
            css_active_color_name("surfaceRaised"),
            "okp_active_surface_raised"
        );
    }
}
