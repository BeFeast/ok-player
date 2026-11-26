//! Strict line parsing for editable mpv snippets. Unlike the Windows key-value
//! importer, the editor rejects a malformed line instead of skipping it.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMpvConfigError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for RawMpvConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Line {}: {}", self.line, self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMpvOption {
    pub line: usize,
    pub name: String,
    pub value: String,
}

const PROTECTED_MPV_OPTIONS: &[&str] = &[
    "config",
    "terminal",
    "idle",
    "force-window",
    "vo",
    "wayland-embed-display",
    "wayland-embed-parent",
    "wayland-embed-size",
    "wayland-embed-scale",
    "wayland-embed-presentation-log",
    // Re-enabling this would let mpv start a toplevel move it cannot own while
    // the video plane is embedded, dereferencing a NULL xdg_toplevel and killing
    // the process (#627). The host shell owns window dragging.
    "window-dragging",
];

// Session settings accept only specific tuning options. Profiles, file paths,
// filters, list mutation aliases, scripts, input bindings and external tools
// must never reach libmpv from a settings snippet.
pub const SUPPORTED_ADVANCED_OPTIONS: &[&str] = &[
    "audio-pitch-correction",
    "cache",
    "cache-pause",
    "cache-pause-wait",
    "cscale",
    "deband",
    "deband-grain",
    "deband-iterations",
    "deband-range",
    "deband-threshold",
    "demuxer-max-back-bytes",
    "demuxer-max-bytes",
    "dscale",
    "hwdec",
    "scale",
];

/// Startup options outrank app defaults. Debanding is changed on the running
/// engine too, so it is omitted when comparing startup settings.
pub fn startup_options(options: &[RawMpvOption]) -> Vec<(String, String)> {
    options
        .iter()
        .filter(|option| option.name != "deband")
        .map(|option| (option.name.clone(), option.value.clone()))
        .collect()
}

pub fn parse_advanced_mpv_config(text: &str) -> Result<Vec<RawMpvOption>, RawMpvConfigError> {
    parse(text, true)
}

/// The existing GTK escape hatch retains its option policy.
pub fn parse_raw_mpv_config(text: &str) -> Result<Vec<(String, String)>, RawMpvConfigError> {
    Ok(parse(text, false)?
        .into_iter()
        .map(|option| (option.name, option.value))
        .collect())
}

fn parse(text: &str, restricted: bool) -> Result<Vec<RawMpvOption>, RawMpvConfigError> {
    let mut options = Vec::new();

    for (index, line) in text.lines().enumerate() {
        let line_number = index + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }

        let option = trimmed.strip_prefix("--").unwrap_or(trimmed);
        let Some((name, value)) = option.split_once('=') else {
            return Err(raw_mpv_config_error(
                line_number,
                "Use key=value syntax, one option per line.",
            ));
        };
        let name = name.trim();
        let value = value.trim();

        if name.is_empty() {
            return Err(raw_mpv_config_error(line_number, "Option name is empty."));
        }
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(raw_mpv_config_error(
                line_number,
                "Option names can use letters, numbers, hyphen, or underscore.",
            ));
        }
        if name.contains('\0') || value.contains('\0') {
            return Err(raw_mpv_config_error(
                line_number,
                "NUL bytes are not valid in mpv options.",
            ));
        }
        if PROTECTED_MPV_OPTIONS
            .iter()
            .any(|protected| name.eq_ignore_ascii_case(protected))
            || crate::subtitle_style::is_managed_option(name)
        {
            return Err(raw_mpv_config_error(
                line_number,
                &format!("{name} is managed by OK Player."),
            ));
        }

        let name = if restricted {
            let name = name.to_ascii_lowercase();
            if !SUPPORTED_ADVANCED_OPTIONS.contains(&name.as_str()) {
                return Err(raw_mpv_config_error(
                    line_number,
                    &format!("{name} is not supported in Advanced Settings."),
                ));
            }
            name
        } else {
            name.to_owned()
        };
        options.push(RawMpvOption {
            line: line_number,
            name,
            value: value.to_owned(),
        });
    }

    Ok(options)
}

fn raw_mpv_config_error(line: usize, message: &str) -> RawMpvConfigError {
    RawMpvConfigError {
        line,
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_snippets_keep_line_numbers_and_filter_startup_options() {
        let options = parse_advanced_mpv_config(
            "# notes\r\n--SCALE = spline36\r\n
deband=yes
scale=bilinear",
        )
        .unwrap();
        assert_eq!(
            options.iter().map(|option| option.line).collect::<Vec<_>>(),
            [2, 4, 5]
        );
        assert_eq!(
            startup_options(&options),
            [
                ("scale".into(), "spline36".into()),
                ("scale".into(), "bilinear".into()),
            ]
        );
    }

    #[test]
    fn session_snippets_reject_shell_conflicts_and_indirect_execution() {
        for option in [
            "VO=gpu",
            "sub-scale=2",
            "audio-device=auto",
            "input-conf=custom",
            "include=custom",
            "profile=custom",
            "script=custom",
            "--scripts-append=custom",
            "script-opts=ytdl_hook-ytdl_path=custom",
            "vf=lavfi=[movie=custom]",
            "glsl-shaders=custom",
            "load-scripts=yes",
            "af=ladspa=custom",
        ] {
            let text = format!("deband=yes\n{option}");
            assert_eq!(
                parse_advanced_mpv_config(&text).unwrap_err().line,
                2,
                "{option}"
            );
        }
    }
}
