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
/// The brand's status colours, for a theme that names none.
struct Status {
    success: Rgb8,
    warning: Rgb8,
    danger: Rgb8,
    info: Rgb8,
}

const LIGHT_STATUS: Status = Status {
    success: [0x19, 0x74, 0x46],
    warning: [0x85, 0x57, 0x00],
    danger: [0xB5, 0x2D, 0x48],
    info: [0x08, 0x6C, 0x97],
};
const DARK_STATUS: Status = Status {
    success: [0x4A, 0xDE, 0x80],
    warning: [0xFB, 0xBF, 0x24],
    danger: [0xFB, 0x71, 0x85],
    info: [0x38, 0xBD, 0xF8],
};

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
        let named = |key: &str| values.get(key).and_then(|value| parse_hex(value));
        // Older releases number the terminal colours instead of naming them.
        let color = |key: &str| {
            named(key).or_else(|| {
                named(match key {
                    "selection" => "selection_background",
                    "red" => "color1",
                    "green" => "color2",
                    "yellow" => "color3",
                    "cyan" => "color6",
                    _ => return None,
                })
            })
        };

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
        let brand = if dark { DARK_STATUS } else { LIGHT_STATUS };
        let status = |key: &str, fallback: Rgb8| {
            readable(color(key).unwrap_or(fallback), &surfaces, SMALL_TEXT)
        };
        // A dark window writes `link` on buttons and rows tinted with the accent.
        let tinted = mix(canvas, accent, if dark { 0.2 } else { 0.0 });
        // Some themes paint every slot in one hue; delete and error must still look red.
        let danger = color("red")
            .filter(|&[red, green, blue]| {
                i16::from(red) > i16::from(green) + 40 && i16::from(red) > i16::from(blue) + 20
            })
            .unwrap_or(brand.danger);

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
            on_accent: ink_on(accent, canvas),
            selected,
            link: readable(
                accent,
                &[canvas, surface, surface_raised, selected, tinted],
                SMALL_TEXT,
            ),
            success: status("green", brand.success),
            warning: status("yellow", brand.warning),
            danger: readable(danger, &surfaces, SMALL_TEXT),
            info: status("cyan", brand.info),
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

/// The label colour for a control filled with `fill` in a window of colour `canvas`.
pub fn ink_on(fill: Rgb8, canvas: Rgb8) -> Rgb8 {
    [WHITE, canvas, BLACK]
        .into_iter()
        .find(|&ink| contrast(ink, fill) >= SMALL_TEXT)
        .unwrap_or(BLACK)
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

#[cfg(test)]
mod tests {
    use super::*;

    const LATTE: &str = r##"
mode = "light"
accent = "#1e66f5"
selection = "#ccd0da"
background = "#eff1f5"
foreground = "#4c4f69"
light_foreground = "#5c5f77"
red = "#d20f39"
yellow = "#df8e1d"
green = "#40a02b"
cyan = "#179299"
"##;
    const TOKYO: &str = r##"
mode = "dark"
accent = "#7aa2f7"
selection = "#292e42"
background = "#1a1b26"
foreground = "#a9b1d6"
light_foreground = "#b4bee6"
red = "#f7768e"
yellow = "#e0af68"
green = "#9ece6a"
cyan = "#449dab"
"##;
    /// Dim text, a muddy accent and no red at all.
    const HARSH: &str = r##"
accent = "#78824b"
selection = "#c0c0c0"
background = "#222222"
foreground = "#777777"
light_foreground = "#555555"
red = "#50f872"
yellow = "#333333"
green = "#2a2a2a"
cyan = "#222222"
"##;

    fn theme(colors: &str) -> DesktopTheme {
        DesktopTheme::from_omarchy_colors(colors).expect("a complete theme")
    }

    #[test]
    fn the_theme_supplies_background_and_accent() {
        let light = theme(LATTE);
        assert!(!light.dark);
        assert_eq!(light.canvas, [0xef, 0xf1, 0xf5]);
        let dark = theme(TOKYO);
        assert!(dark.dark);
        assert_eq!(dark.canvas, [0x1a, 0x1b, 0x26]);
        assert_eq!(dark.accent, [0x7a, 0xa2, 0xf7]);
        assert_eq!(dark.on_accent, dark.canvas);
    }

    #[test]
    fn text_and_controls_stay_readable_whatever_the_theme_says() {
        for (name, colors) in [("latte", LATTE), ("tokyo", TOKYO), ("harsh", HARSH)] {
            let theme = theme(colors);
            assert!(contrast(theme.text, theme.canvas) >= 7.0, "{name} text");
            assert!(
                contrast(theme.on_accent, theme.accent) >= 4.5,
                "{name} label on a filled button"
            );
            for (role, color) in [
                ("text", theme.text),
                ("muted", theme.text_muted),
                ("link", theme.link),
                ("success", theme.success),
                ("warning", theme.warning),
                ("danger", theme.danger),
                ("info", theme.info),
            ] {
                for surface in [
                    theme.canvas,
                    theme.surface,
                    theme.surface_raised,
                    theme.selected,
                ] {
                    let ratio = contrast(color, surface);
                    assert!(ratio >= 4.5, "{name} {role} {ratio:.2} on {surface:?}");
                }
            }
        }
    }

    /// A dark window writes `link`, not the accent, on its accent-tinted buttons and rows.
    #[test]
    fn small_accent_text_reads_on_an_accent_tint_in_a_dark_window() {
        for (name, colors) in [("tokyo", TOKYO), ("harsh", HARSH)] {
            let theme = theme(colors);
            let ratio = contrast(theme.link, mix(theme.canvas, theme.accent, 0.2));
            assert!(ratio >= 4.5, "{name} {ratio:.2}");
        }
    }

    #[test]
    fn a_theme_without_status_colours_still_tells_states_apart() {
        for (background, foreground) in [("#101010", "#eeeeee"), ("#fafafa", "#202020")] {
            let theme = theme(&format!(
                "background = \"{background}\"\nforeground = \"{foreground}\"\naccent = \"#808080\""
            ));
            let [red, green, blue] = theme.success;
            assert!(green > red && green > blue, "success {:?}", theme.success);
            let [red, green, blue] = theme.warning;
            assert!(red > blue && green > blue, "warning {:?}", theme.warning);
            let [red, green, blue] = theme.info;
            assert!(blue > red && blue > green, "info {:?}", theme.info);
            let [red, green, blue] = theme.danger;
            assert!(red > green && red > blue, "danger {:?}", theme.danger);
        }
    }

    #[test]
    fn an_older_theme_with_numbered_colours_gives_the_same_result() {
        let numbered = TOKYO
            .replace("selection =", "selection_background =")
            .replace("red =", "color1 =")
            .replace("green =", "color2 =")
            .replace("yellow =", "color3 =")
            .replace("cyan =", "color6 =");
        assert_ne!(numbered, TOKYO);
        assert_eq!(theme(&numbered), theme(TOKYO));
    }

    #[test]
    fn danger_is_red_even_when_the_theme_has_no_red() {
        let [red, green, blue] = theme(HARSH).danger;
        assert!(red > green && red > blue, "{red} {green} {blue}");
    }

    #[test]
    fn an_incomplete_or_broken_theme_is_not_offered() {
        assert_eq!(DesktopTheme::from_omarchy_colors(""), None);
        for broken in [
            LATTE.replace("accent", "other"),
            LATTE.replace("#eff1f5", "#eff1"),
            LATTE.replace("\"#4c4f69\"", "4"),
            format!("[colors]\n{LATTE}"),
        ] {
            assert_eq!(DesktopTheme::from_omarchy_colors(&broken), None, "{broken}");
        }
    }

    #[test]
    fn loading_follows_a_switch_and_reports_the_moment_without_a_theme() {
        let current = tempfile::tempdir().unwrap();
        let dir = current.path().join("theme");
        assert_eq!(DesktopTheme::load_omarchy(current.path()), None);

        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("colors.toml"), LATTE).unwrap();
        std::fs::write(current.path().join("theme.name"), "catppuccin-latte\n").unwrap();
        let light = DesktopTheme::load_omarchy(current.path()).unwrap();
        assert_eq!(light.name.as_deref(), Some("Catppuccin Latte"));
        assert!(!light.dark);

        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(DesktopTheme::load_omarchy(current.path()), None);

        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("colors.toml"), TOKYO).unwrap();
        std::fs::write(current.path().join("theme.name"), "tokyo-night\n").unwrap();
        let dark = DesktopTheme::load_omarchy(current.path()).unwrap();
        assert_eq!(dark.name.as_deref(), Some("Tokyo Night"));
        assert!(dark.dark);
    }
}
