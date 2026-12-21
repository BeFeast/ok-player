//! Line parsing for editable mpv snippets. Unlike the Windows key-value
//! importer, the editor rejects a malformed line instead of skipping it. The
//! Linux startup path screens line by line instead: a refused line is reported
//! and skipped while the rest of the saved snippet still applies (#770).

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
        if let Some(option) = parse_line(index + 1, line, restricted)? {
            options.push(option);
        }
    }
    Ok(options)
}

/// What the startup path made of a saved snippet: the options handed to the
/// engine, and every line that was left out with its reason.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawMpvConfigReport {
    pub applied: Vec<RawMpvOption>,
    pub rejected: Vec<RawMpvConfigError>,
}

impl RawMpvConfigReport {
    pub fn options(&self) -> Vec<(String, String)> {
        self.applied
            .iter()
            .map(|option| (option.name.clone(), option.value.clone()))
            .collect()
    }

    /// One application-log line per outcome. Values stay out of the log: a
    /// snippet may carry file paths (`log-file=...`).
    pub fn log_lines(&self) -> Vec<String> {
        if self.applied.is_empty() && self.rejected.is_empty() {
            return Vec::new();
        }
        let names = self
            .applied
            .iter()
            .map(|option| option.name.as_str())
            .collect::<Vec<_>>();
        let mut lines = vec![format!(
            "Custom mpv.conf: applied {} option(s){}{}",
            names.len(),
            if names.is_empty() { "" } else { ": " },
            names.join(", ")
        )];
        lines.extend(
            self.rejected
                .iter()
                .map(|error| format!("Custom mpv.conf: dropped {error}")),
        );
        lines
    }

    /// The detailed message for the mpv.conf editor, or `None` when every line
    /// was accepted.
    pub fn status_text(&self) -> Option<String> {
        if self.rejected.is_empty() {
            return None;
        }
        let reasons = self
            .rejected
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        Some(if self.applied.is_empty() {
            format!("No mpv.conf option was applied. {reasons}")
        } else {
            format!(
                "Applied {} mpv.conf option(s); skipped {}. {reasons}",
                self.applied.len(),
                self.rejected.len()
            )
        })
    }

    /// A short toast, or `None` when every line was accepted.
    pub fn user_notice(&self) -> Option<String> {
        match (self.rejected.len(), self.applied.is_empty()) {
            (0, _) => None,
            (1, false) => Some(format!(
                "mpv.conf: skipped line {}; other options applied",
                self.rejected[0].line
            )),
            (count, false) => Some(format!(
                "mpv.conf: skipped {count} lines; other options applied"
            )),
            (_, true) => Some("mpv.conf: no option could be applied".to_owned()),
        }
    }
}

/// Parse the GTK escape hatch line by line for engine startup. A line the
/// policy refuses, or one `engine` refuses, is reported and skipped; the rest
/// of the snippet still applies (#770).
pub fn screen_raw_mpv_config(
    text: &str,
    mut engine: impl FnMut(&RawMpvOption) -> Result<(), String>,
) -> RawMpvConfigReport {
    let mut report = RawMpvConfigReport::default();
    for (index, line) in text.lines().enumerate() {
        match parse_line(index + 1, line, false) {
            Ok(None) => {}
            Ok(Some(option)) => match engine(&option) {
                Ok(()) => report.applied.push(option),
                Err(message) => report
                    .rejected
                    .push(raw_mpv_config_error(option.line, &message)),
            },
            Err(error) => report.rejected.push(error),
        }
    }
    report
}

fn parse_line(
    line_number: usize,
    line: &str,
    restricted: bool,
) -> Result<Option<RawMpvOption>, RawMpvConfigError> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
        return Ok(None);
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
    Ok(Some(RawMpvOption {
        line: line_number,
        name,
        value: value.to_owned(),
    }))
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

    fn engine_rejecting(
        names: &'static [&'static str],
    ) -> impl FnMut(&RawMpvOption) -> Result<(), String> {
        move |option| {
            if names.contains(&option.name.as_str()) {
                Err(format!("libmpv rejected {} (invalid value).", option.name))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn startup_screen_applies_an_all_valid_block_without_a_notice() {
        let report = screen_raw_mpv_config(
            "# diagnostics\nlog-file=/home/someone/okp.log\nmsg-level=all=v",
            engine_rejecting(&[]),
        );
        assert_eq!(
            report.options(),
            [
                ("log-file".into(), "/home/someone/okp.log".into()),
                ("msg-level".into(), "all=v".into()),
            ]
        );
        assert!(report.rejected.is_empty());
        assert_eq!(report.user_notice(), None);
        assert_eq!(report.status_text(), None);
        assert_eq!(
            report.log_lines(),
            ["Custom mpv.conf: applied 2 option(s): log-file, msg-level"]
        );
    }

    #[test]
    fn startup_screen_keeps_valid_options_when_one_is_rejected() {
        let report = screen_raw_mpv_config(
            "log-file=/home/someone/okp.log\nmsg-level=all=v\nvf=format=colormatrix=bt601\nbad line\nvo=gpu",
            engine_rejecting(&["vf"]),
        );
        assert_eq!(
            report.options(),
            [
                ("log-file".into(), "/home/someone/okp.log".into()),
                ("msg-level".into(), "all=v".into()),
            ]
        );
        assert_eq!(
            report
                .rejected
                .iter()
                .map(|error| error.line)
                .collect::<Vec<_>>(),
            [3, 4, 5]
        );
        let status = report.status_text().expect("rejections are reported");
        assert!(status.contains("Line 3: libmpv rejected vf"), "{status}");
        assert!(
            status.contains("Line 5: vo is managed by OK Player."),
            "{status}"
        );
        assert_eq!(
            report.user_notice().as_deref(),
            Some("mpv.conf: skipped 3 lines; other options applied")
        );
        let log = report.log_lines();
        assert_eq!(
            log[0],
            "Custom mpv.conf: applied 2 option(s): log-file, msg-level"
        );
        assert!(log[1].starts_with("Custom mpv.conf: dropped Line 3: libmpv rejected vf"));
        assert_eq!(log.len(), 4);
        // Values (here a private path) never reach the log or the user text.
        assert!(
            !log.iter()
                .chain([&status])
                .any(|line| line.contains("someone")),
            "{log:?}"
        );
    }

    #[test]
    fn startup_screen_reports_an_all_invalid_block() {
        let report =
            screen_raw_mpv_config("vf=nope\nwindow-dragging=yes", engine_rejecting(&["vf"]));
        assert!(report.applied.is_empty());
        assert_eq!(report.rejected.len(), 2);
        assert_eq!(
            report.user_notice().as_deref(),
            Some("mpv.conf: no option could be applied")
        );
        assert!(
            report
                .status_text()
                .unwrap()
                .starts_with("No mpv.conf option was applied. Line 1: libmpv rejected vf")
        );
        assert_eq!(
            report.log_lines()[0],
            "Custom mpv.conf: applied 0 option(s)"
        );
    }

    #[test]
    fn startup_screen_names_a_single_skipped_line() {
        let report = screen_raw_mpv_config("cache=yes\nvf=nope", engine_rejecting(&["vf"]));
        assert_eq!(
            report.user_notice().as_deref(),
            Some("mpv.conf: skipped line 2; other options applied")
        );
    }
}
