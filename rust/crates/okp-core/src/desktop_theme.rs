//! An OK Player palette built from the colours of the active desktop theme.
//!
//! Omarchy publishes the active theme as a flat `colors.toml` (`accent = "#1e66f5"`).
//! Themes are written for terminals, so their colours are a starting point only: every
//! role is moved towards black or white until it reads on the surfaces it is used on.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 8-bit red, green, blue.
pub type Rgb8 = [u8; 3];

const WHITE: Rgb8 = [255, 255, 255];
const BLACK: Rgb8 = [0, 0, 0];
const LIGHT_DANGER: Rgb8 = [0xB5, 0x2D, 0x48];
const DARK_DANGER: Rgb8 = [0xFB, 0x71, 0x85];

/// Contrast wanted from body text, secondary text and marks such as a progress line.
const TEXT: f64 = 7.0;
const SMALL_TEXT: f64 = 4.5;
const MARK: f64 = 3.0;

/// The semantic colours of the shell, derived from one desktop theme.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesktopTheme {
    /// Name to show, for example `Catppuccin Latte`.
    pub name: Option<String>,
    pub dark: bool,
    pub canvas: Rgb8,
    pub surface: Rgb8,
    pub surface_raised: Rgb8,
    pub sidebar: Rgb8,
    pub text: Rgb8,
    pub text_muted: Rgb8,
    pub border: Rgb8,
    pub border_subtle: Rgb8,
    pub accent: Rgb8,
    pub on_accent: Rgb8,
    pub selected: Rgb8,
    pub link: Rgb8,
    pub success: Rgb8,
    pub warning: Rgb8,
    pub danger: Rgb8,
    pub info: Rgb8,
}

impl DesktopTheme {
    /// Reads the theme Omarchy marks as current. `current` is the directory that holds
    /// `theme/` and `theme.name`.
    pub fn load_omarchy(current: &Path) -> Option<Self> {
        let colors = std::fs::read_to_string(current.join("theme/colors.toml")).ok()?;
        let mut theme = Self::from_omarchy_colors(&colors)?;
        theme.name = std::fs::read_to_string(current.join("theme.name"))
            .ok()
            .or_else(|| {
                // Older releases link `theme` to the directory of the chosen theme.
                let target = std::fs::read_link(current.join("theme")).ok()?;
                Some(target.file_name()?.to_str()?.to_owned())
            })
            .and_then(|name| display_name(&name));
        Some(theme)
    }

    /// `None` unless the text names a background, a foreground and an accent.
    pub fn from_omarchy_colors(text: &str) -> Option<Self> {
        let values = flat_strings(text);
        let color = |key: &str| values.get(key).and_then(|value| parse_hex(value));

        let canvas = color("background")?;
        let foreground = color("foreground")?;
        let theme_accent = color("accent")?;
        // The background decides: a `mode` that contradicts it would leave light text on
        // a light window.
        let dark = luminance(canvas) < 0.18;

        let text = readable(foreground, &[canvas], TEXT);
        let surface = if dark {
            mix(canvas, text, 0.04)
        } else {
            mix(canvas, WHITE, 0.5)
        };
        let surface_raised = mix(canvas, text, 0.09);
        let selected = {
            let wanted = color("selection").unwrap_or_else(|| mix(canvas, text, 0.16));
            (0..=10)
                .map(|step| mix(wanted, canvas, f64::from(step) / 10.0))
                .find(|&fill| contrast(text, fill) >= SMALL_TEXT)
                .unwrap_or(canvas)
        };
        let surfaces = [canvas, surface, surface_raised, selected];

        let muted = color("light_foreground")
            .filter(|&candidate| contrast(candidate, canvas) < contrast(text, canvas) * 0.9)
            .unwrap_or_else(|| mix(text, canvas, 0.28));
        // A light window also uses the accent for small text, a dark one uses `link`.
        let accent = readable(
            theme_accent,
            &[canvas],
            if dark { MARK } else { SMALL_TEXT },
        );
        let on_accent = [WHITE, canvas, BLACK]
            .into_iter()
            .find(|&ink| contrast(ink, accent) >= SMALL_TEXT)
            .unwrap_or(BLACK);
        let status = |key: &str| readable(color(key).unwrap_or(text), &surfaces, SMALL_TEXT);
        // Some themes paint every slot in one hue; delete and error must still look red.
        let danger = color("red")
            .filter(|&[red, green, blue]| {
                i16::from(red) > i16::from(green) + 40 && i16::from(red) > i16::from(blue) + 20
            })
            .unwrap_or(if dark { DARK_DANGER } else { LIGHT_DANGER });

        Some(Self {
            name: None,
            dark,
            canvas,
            surface,
            surface_raised,
            sidebar: mix(canvas, text, 0.05),
            text,
            text_muted: readable(muted, &surfaces, SMALL_TEXT),
            border: readable(mix(canvas, text, 0.5), &[canvas], MARK),
            border_subtle: mix(canvas, text, 0.18),
            accent,
            on_accent,
            selected,
            link: readable(accent, &surfaces, SMALL_TEXT),
            success: status("green"),
            warning: status("yellow"),
            danger: readable(danger, &surfaces, SMALL_TEXT),
            info: status("cyan"),
        })
    }
}

/// Where Omarchy keeps the current theme, newest layout first.
pub fn omarchy_current_dirs(home: &Path) -> [PathBuf; 2] {
    [
        home.join(".local/state/omarchy/current"),
        home.join(".config/omarchy/current"),
    ]
}

/// Share `amount` of `to` in `from`.
pub fn mix(from: Rgb8, to: Rgb8, amount: f64) -> Rgb8 {
    std::array::from_fn(|at| {
        let (from, to) = (f64::from(from[at]), f64::from(to[at]));
        (from + (to - from) * amount).round().clamp(0.0, 255.0) as u8
    })
}

/// WCAG contrast ratio of two opaque colours.
pub fn contrast(a: Rgb8, b: Rgb8) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `color`, moved towards black or white only as far as `ratio` on every surface needs.
pub fn readable(color: Rgb8, surfaces: &[Rgb8], ratio: f64) -> Rgb8 {
    let worst = |candidate: Rgb8| {
        surfaces
            .iter()
            .map(|&surface| contrast(candidate, surface))
            .fold(f64::INFINITY, f64::min)
    };
    let pole = if worst(WHITE) >= worst(BLACK) {
        WHITE
    } else {
        BLACK
    };
    (0..=50)
        .map(|step| mix(color, pole, f64::from(step) / 50.0))
        .find(|&candidate| worst(candidate) >= ratio)
        .unwrap_or(pole)
}

fn luminance(color: Rgb8) -> f64 {
    let [red, green, blue] = color.map(|channel| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.03928 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

/// Top-level `key = "value"` lines. Omarchy writes nothing else into `colors.toml`.
fn flat_strings(text: &str) -> BTreeMap<&str, &str> {
    text.lines()
        .take_while(|line| !line.trim_start().starts_with('['))
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let value = value.trim();
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            let value = value[1..].split(quote).next()?;
            Some((key.trim(), value))
        })
        .collect()
}

fn parse_hex(value: &str) -> Option<Rgb8> {
    let digits = value.trim().strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    let [_, red, green, blue] = value.to_be_bytes();
    Some([red, green, blue])
}

/// `tokyo-night` becomes `Tokyo Night`.
fn display_name(folder: &str) -> Option<String> {
    let words: Vec<String> = folder
        .split(|c: char| c == '-' || c == '_' || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut letters = word.chars();
            letters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(letters).collect()
            })
        })
        .collect();
    (!words.is_empty()).then(|| words.join(" ").chars().take(48).collect())
}
