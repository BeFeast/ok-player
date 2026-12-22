#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use okp_test_fixtures::unique_temp_dir;

#[test]
fn independent_xvfb_processes_are_reaped_before_the_next_session() {
    let root = unique_temp_dir("okp-isolated-xvfb-sequence");
    let fixture = XvfbFixture::new(root.path());

    assert_success(&fixture.run("first"));
    assert_success(&fixture.run("second"));

    let pids = fs::read_to_string(root.path().join("xvfb-pids"))
        .expect("fake Xvfb process IDs should be recorded");
    let pids = pids.lines().collect::<Vec<_>>();
    assert_eq!(pids.len(), 2);
    assert_ne!(pids[0], pids[1], "each invocation needs a fresh process");
    for pid in pids {
        let status = Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .expect("process liveness probe should run");
        assert!(!status.success(), "Xvfb process {pid} was not reaped");
    }

    assert_clean_evidence(&fixture.evidence("first"));
    assert_clean_evidence(&fixture.evidence("second"));
}

#[test]
fn main_window_fit_session_has_one_multiscreen_manager_and_two_supervisors() {
    let script = include_str!("../../../../scripts/smoke-linux-main-window.sh");
    assert_eq!(
        script.matches("xfwm4 --sm-client-disable").count(),
        2,
        "the script needs one Xfwm for idle smoke and one for the fit session"
    );
    assert!(script.contains("wait_for_window_manager \"$PRIMARY_DISPLAY\" primary"));
    assert!(script.contains("wait_for_window_manager \"$SECONDARY_DISPLAY\" secondary"));
    assert!(script.contains("run-linux-isolated-xvfb-session.sh"));
    assert!(script.contains("run-linux-isolated-dbus-session.sh"));
    assert!(
        script
            .contains("__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json")
    );
    assert!(!script.contains("-extension GLX"));
    assert!(script.contains("XDG_CACHE_HOME=\"$OUT_DIR/fit-cache\""));
    assert!(script.contains("XDG_RUNTIME_DIR=\"$OUT_DIR/fit-runtime\""));
    assert!(script.contains("xdg_runtime_mode=%s\\naccessibility_disabled=true"));
    assert!(script.contains("org.a11y.Bus"));
    assert!(script.contains("org.a11y.atspi.Registry"));
    assert!(script.contains("assert_logged_fit_containment"));
    assert!(script.contains("logged_monitor_workarea_containment=pass"));

    let close = script
        .split_once("close_app() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nquit_app()"))
        .map(|(body, _)| body)
        .expect("main-window close helper");
    assert!(close.contains("route=ewmh-close-window"));
    assert!(close.contains("\"$X11_CLOSE_REQUEST\" \"$window_id\""));
    assert!(close.contains("result=already-gone"));
    assert!(close.contains("\"$X11_CLOSE_REQUEST\" --probe \"$window_id\""));
    assert!(close.contains("close_status == 3"));
    assert!(close.contains("probe_status == 3"));
    assert!(!close.contains("xdotool getwindowgeometry"));
    assert!(!close.contains("xdotool key"));
    assert!(!close.contains("xdotool click"));
    assert!(!close.contains("xdotool windowclose"));

    assert!(script.contains("scripts/send-x11-close-request.c"));
    assert!(script.contains("pkg-config --cflags --libs x11"));
    assert!(script.contains("\"$CC_BIN\" -Wall -Wextra -Werror \"$X11_CLOSE_REQUEST_SOURCE\""));

    let close_request = include_str!("../../../../scripts/send-x11-close-request.c");
    assert!(close_request.contains("_NET_CLOSE_WINDOW"));
    assert!(close_request.contains("RootWindowOfScreen(attributes.screen)"));
    assert!(close_request.contains("SubstructureRedirectMask | SubstructureNotifyMask"));
    assert!(close_request.contains("XSendEvent"));
    assert!(close_request.contains("XSetErrorHandler(record_x11_error)"));
    // Both halves of XGetWindowAttributes must count as "gone": the second round
    // trip fails with BadDrawable, not BadWindow, when the window dies mid-call.
    assert!(close_request.contains("code == BadWindow || code == BadDrawable"));
    assert!(close_request.contains("window_gone_error(x11_error_code)"));
    assert!(close_request.contains("strcmp(argv[1], \"--probe\")"));
}

#[test]
fn main_window_close_accepts_only_an_already_gone_retry_failure() {
    let script = include_str!("../../../../scripts/smoke-linux-main-window.sh");
    let window_state = script
        .split_once("x11_window_state() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nclose_app()"))
        .map(|(body, _)| format!("x11_window_state() {{{body}\n}}"))
        .expect("X11 window-state helper");
    let close = script
        .split_once("close_app() {")
        .and_then(|(_, tail)| tail.split_once("\n}\n\nquit_app()"))
        .map(|(body, _)| format!("close_app() {{{body}\n}}"))
        .expect("main-window close helper");
    let root = unique_temp_dir("okp-close-dispatch-race");
    let probe = format!(
        r#"set -euo pipefail
{window_state}
{close}
OUT_DIR={out}
app_pid=123
X11_CLOSE_REQUEST=send_close
dispatches=0
probes=0
send_close() {{
  if [[ "$1" == "--probe" ]]; then
    probes=$((probes + 1))
    return 0
  fi
  dispatches=$((dispatches + 1))
  if (( dispatches == 1 )); then
    return 0
  fi
  return 3
}}
finish_app_shutdown() {{
  printf 'dispatches=%s probes=%s finish=%s\n' "$dispatches" "$probes" "$1"
}}
close_app 4194310
"#,
        window_state = window_state,
        out = root.path().display()
    );
    let output = Command::new("bash")
        .args(["-c", &probe])
        .output()
        .expect("close race probe should run");
    assert_success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "dispatches=2 probes=1 finish=last_window_close\n"
    );

    let dispatch_failure_probe = format!(
        r#"set -euo pipefail
{window_state}
{close}
OUT_DIR={out}
app_pid=123
X11_CLOSE_REQUEST=send_close
send_close() {{ return 1; }}
finish_app_shutdown() {{ return 0; }}
if close_app 4194310; then
  exit 1
fi
printf 'dispatch-operational-failure=rejected\n'
"#,
        out = root.path().display()
    );
    let rejection = Command::new("bash")
        .args(["-c", &dispatch_failure_probe])
        .output()
        .expect("dispatch failure rejection probe should run");
    assert_success(&rejection);
    assert_eq!(
        String::from_utf8_lossy(&rejection.stdout),
        "dispatch-operational-failure=rejected\n"
    );

    let probe_failure_probe = format!(
        r#"set -euo pipefail
{close}
OUT_DIR={out}
app_pid=123
X11_CLOSE_REQUEST=send_close
send_close() {{
  if [[ "$1" == "--probe" ]]; then
    return 1
  fi
  return 0
}}
finish_app_shutdown() {{ return 0; }}
if close_app 4194310; then
  exit 1
fi
printf 'probe-operational-failure=rejected\n'
"#,
        out = root.path().display()
    );
    let probe_rejection = Command::new("bash")
        .args(["-c", &probe_failure_probe])
        .output()
        .expect("probe failure rejection probe should run");
    assert_success(&probe_rejection);
    assert_eq!(
        String::from_utf8_lossy(&probe_rejection.stdout),
        "probe-operational-failure=rejected\n"
    );

    let display_failure_probe = format!(
        r#"set -euo pipefail
{window_state}
{close}
OUT_DIR={out}
app_pid=123
X11_CLOSE_REQUEST=send_close
send_close() {{ return 1; }}
xwininfo() {{ return 1; }}
finish_app_shutdown() {{ return 0; }}
if close_app 4194310; then
  exit 1
fi
printf 'display-failure=rejected\n'
"#,
        window_state = window_state,
        out = root.path().display()
    );
    let display_failure = Command::new("bash")
        .args(["-c", &display_failure_probe])
        .output()
        .expect("display failure probe should run");
    assert_success(&display_failure);
    assert_eq!(
        String::from_utf8_lossy(&display_failure.stdout),
        "display-failure=rejected\n"
    );
}

#[test]
fn portability_media_smokes_use_isolated_sessions_and_wait_for_xfwm() {
    for script in [
        include_str!("../../../../scripts/smoke-linux-narrow-width.sh"),
        include_str!("../../../../scripts/smoke-linux-fullscreen-chrome.sh"),
        include_str!("../../../../scripts/smoke-linux-compact-mode.sh"),
    ] {
        assert!(script.contains("run-linux-isolated-dbus-session.sh"));
        assert!(script.contains("run-linux-isolated-xvfb-session.sh"));
        assert!(
            script.find("run-linux-isolated-xvfb-session.sh")
                < script.find("run-linux-isolated-dbus-session.sh"),
            "Xvfb must establish DISPLAY before D-Bus activation inherits the environment"
        );
        assert!(script.contains("_NET_SUPPORTING_WM_CHECK"));
        assert!(script.contains("xfwm4-ready.txt"));
        assert!(script.contains("OKP_SESSION_INFRA_EXIT_CODE:-75"));
        assert!(
            script.contains(
                "__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json"
            )
        );
        assert!(!script.contains("-extension GLX"));
        assert!(!script.contains("xvfb-run "));
        assert!(!script.contains("dbus-run-session -- bash"));
    }
}

#[test]
fn player_window_drag_smoke_covers_survival_cancel_and_recovery() {
    let script = include_str!("../../../../scripts/smoke-linux-window-drag.sh");
    assert!(script.contains("run-linux-isolated-xvfb-session.sh"));
    assert!(script.contains("run-linux-isolated-dbus-session.sh"));
    assert!(
        script
            .contains("__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json")
    );
    assert!(script.contains("_NET_SUPPORTING_WM_CHECK"));
    assert!(script.contains("video-surface-drag"));
    assert!(script.contains("compositor-cancel"));
    assert!(script.contains("post-cancel-drag"));
    assert!(script.contains("idle-canvas-drag"));
    assert!(script.contains("begin_drag_sequence"));
    assert!(script.contains("wait_for_drag_sequence_handoff"));
    assert!(script.contains("$0 == \"interaction: player-window-move sequence=\" expected"));
    assert!(
        script
            .matches("idle_sequence=\"$(begin_drag_sequence")
            .count()
            >= 2
    );
    assert!(!script.contains("idle_previous_handoffs"));
    assert!(!script.contains("idle_completions="));
    assert!(script.contains("video_surface_drag_handoff=observed"));
    assert!(script.contains("compositor_cancel_drag_handoff=observed"));
    assert!(script.contains("post_cancel_drag_handoff=observed"));
    assert!(script.contains("fresh_drag_begin_boundaries=observed"));
    assert!(script.contains("gtk_completion_edge=observed"));
    assert!(script.contains("idle_canvas_drag_handoff=observed"));
    assert!(script.contains("kill -0 \"$app_pid\""));
    assert!(script.contains("expected all three playback-surface move handoffs"));
    assert!(script.contains("panicked at|fatal runtime error|Aborted|core dumped"));
}

#[test]
fn window_regression_runner_dispatches_drag_and_fit_with_bound_evidence() {
    let script = include_str!("../../../../scripts/run-linux-window-regression-smokes.sh");
    assert!(script.contains("smoke-linux-window-drag.sh"));
    assert!(script.contains("run-linux-window-fit-series.sh"));
    assert!(script.contains("non_osc_window_drag"));
    assert!(script.contains("single_monitor_window_fit"));
    assert!(script.contains("window-drag/results.txt"));
    assert!(script.contains("window-fit/series-evidence.txt"));
    assert!(script.contains("compositor_cancel_survival=pass"));
    assert!(script.contains("fatal_diagnostics=absent"));
    assert!(script.contains("completed_consecutive_runs=3"));
    assert!(script.contains("logged_monitor_workarea_containment=pass"));
    assert!(script.contains("session_bus_teardown=clean"));
    assert!(script.contains("xvfb_teardown=clean"));
    assert!(script.contains("window-fit/run-{1,2,3}/fit-xvfb-evidence.txt"));
    assert!(script.contains("OKP_WINDOW_REGRESSION_SOURCE_SHA must identify the tested candidate"));
    assert!(script.contains("source_sha=$SOURCE_SHA"));
    assert!(script.contains("Output directory already exists"));
    assert!(script.contains("sha256sum"));
    assert!(script.contains("if (( failed != 0 ))"));
}

#[test]
fn night_gui_runs_headless_window_regressions_before_the_live_seat_gate() {
    let host = include_str!("../../../../scripts/ok-player-night-gui-host.sh");
    let candidate = host
        .find("run_hook A candidate_install")
        .expect("candidate preparation should be present");
    let headless = host
        .find("run_action A headless_window_regressions")
        .expect("headless window regressions should be present");
    let seat = host
        .find("\nrun_seat_check\n")
        .expect("the live graphical seat gate should be present");
    assert!(candidate < headless && headless < seat);
    assert!(host.contains("probe-host"));

    let controller = include_str!("../../../../scripts/ok-player-night-gui-qa.sh");
    assert!(controller.contains("probe-host"));
    assert!(controller.contains("local LC_ALL=C"));
    assert!(controller.contains("${value,,}"));
    assert!(controller.contains("[[ -v OKP_QA_HOSTS ]]"));
    assert!(controller.contains("OKP_QA_HOSTS must contain at least one host alias"));

    let lease = include_str!("../../../../scripts/ok-player-qa-lease.sh");
    assert!(lease.contains("local LC_ALL=C"));
    assert!(lease.contains("${value,,}"));
}

#[test]
fn narrow_width_portability_capture_uses_a_long_lived_dark_fixture() {
    let narrow = include_str!("../../../../scripts/smoke-linux-narrow-width.sh");
    // The fixture has to outlast the readiness wait and the bounded re-captures, in
    // the smoke's own default and in the caller that hands it a clip of its own.
    assert!(narrow.contains("FIXTURE=\"${3:-}\""));
    assert!(narrow.contains("color=c=0x101010:s=640x360:r=2:d=120"));
    let portability = include_str!("../../../../scripts/verify-linux-package-portability.sh");
    assert!(portability.contains("\"$scratch/dark.mkv\""));
    assert!(portability.contains("color=c=0x101010:s=640x360:r=2:d=120"));

    // Readiness is a condition the shell publishes (#690), not a sleep, and it is
    // exercised here rather than read: the helpers below are the smoke's own text,
    // driven over a synthetic record.
    let helpers = shell_section(
        narrow,
        "geometry_field() {",
        "\n\n# Load the fixture clip",
        "narrow-width geometry helpers",
    );
    let root = unique_temp_dir("okp-narrow-width-readiness");
    let readiness = format!(
        r#"set -euo pipefail
OUT_DIR={out}
mkdir -p "$OUT_DIR"
NARROW_WIDTH=480
app_pid=$$
sleep() {{ return 0; }}
xdotool() {{ return 0; }}
{helpers}

# One published record: the window line, the welcome plane whose targetability
# distinguishes playback from the idle canvas, and whichever chrome planes are
# mapped at that moment.
record() {{
  local seq="$1" width="$2" welcome_interactive="$3"
  shift 3
  printf 'interaction: geometry part=window reason=resize seq=%s w=%s.0 h=540.0\n' \
    "$seq" "$width" >>"$OUT_DIR/app.log"
  printf 'interaction: geometry part=welcome reason=resize seq=%s w=%s.0 h=540.0 interactive=%s\n' \
    "$seq" "$width" "$welcome_interactive" >>"$OUT_DIR/app.log"
  local plane
  for plane in "$@"; do
    printf 'interaction: geometry part=%s reason=resize seq=%s w=316.0 h=220.0 interactive=1\n' \
      "$plane" "$seq" >>"$OUT_DIR/app.log"
  done
}}
verdict() {{ if "$1"; then printf '%s=yes\n' "$2"; else printf '%s=no\n' "$2"; fi; }}
always_false() {{ return 1; }}

: >"$OUT_DIR/app.log"
verdict window_is_mapped mapped_before_any_record
record 1 1120 0 osc side-panel
verdict window_is_mapped mapped_after_first_record
verdict narrow_chrome_is_laid_out narrow_while_wide
# The chrome planes stop being published once they unmap, so the newest record has
# to own them - an older seq is a stale rectangle, not a surface on screen. Each is
# required on its own, so neither can stand in for the other.
record 2 480 0
verdict narrow_chrome_is_laid_out narrow_without_current_chrome
record 3 480 0 side-panel
verdict narrow_chrome_is_laid_out narrow_without_current_osc
record 4 480 0 osc
verdict narrow_chrome_is_laid_out narrow_without_current_panel
record 5 480 0 osc side-panel
verdict narrow_chrome_is_laid_out narrow_with_current_chrome
verdict playback_surface_is_live playback_live
# Playback ended: the welcome canvas is targetable again, so the OSC assertions
# would be reading the wrong surface.
record 6 480 1 osc side-panel
verdict playback_surface_is_live playback_after_idle_return
verdict narrow_chrome_is_laid_out narrow_after_idle_return
record 7 480 0 osc side-panel

# Settling, observed over a record that is still moving: the shell keeps
# republishing while the wait runs, and pauses in the middle long enough to look
# finished. A wait that returns on the first agreeing pair reports the seq from
# that pause; the real one holds out for the last record.
sleep_calls=0
sleep() {{
  sleep_calls=$((sleep_calls + 1))
  case "$sleep_calls" in
    1|2|3) record $((7 + sleep_calls)) 480 0 osc side-panel ;;
    6) record 20 480 0 osc side-panel ;;
  esac
  return 0
}}
settled_line="$(wait_for_geometry settled narrow_chrome_is_laid_out 60)"
printf 'settled_at=%s\n' "${{settled_line##*seq=}}"
sleep() {{ return 0; }}
if wait_for_geometry never always_false 3 >/dev/null 2>&1; then
  printf 'gives_up=no\n'
else
  printf 'gives_up=yes\n'
fi
"#,
        out = root.path().display()
    );
    let observed = run_probe(&readiness, "narrow-width readiness probe");
    assert_eq!(
        observed,
        "mapped_before_any_record=no\n\
         mapped_after_first_record=yes\n\
         narrow_while_wide=no\n\
         narrow_without_current_chrome=no\n\
         narrow_without_current_osc=no\n\
         narrow_without_current_panel=no\n\
         narrow_with_current_chrome=yes\n\
         playback_live=yes\n\
         playback_after_idle_return=no\n\
         narrow_after_idle_return=no\n\
         settled_at=20\n\
         gives_up=yes\n"
    );

    // The capture loop itself: a rejected capture is re-taken, every attempt is kept,
    // and a defect that never satisfies the assertions exhausts the bound and fails.
    let capture_loop = shell_section(
        narrow,
        ": >\"$OUT_DIR/capture-attempts.txt\"",
        "\necho \"narrow floor:",
        "narrow-width capture loop",
    );
    // The ceiling the probe drives is the one the script declares.
    let bound = shell_section(narrow, "CAPTURE_ATTEMPTS=", "\n", "capture attempt bound")
        .trim_start_matches("CAPTURE_ATTEMPTS=")
        .parse::<u32>()
        .expect("capture attempt bound should be a number");
    assert_eq!(bound, 15, "the retry stays a small, deliberate bound");

    let retried = unique_temp_dir("okp-narrow-width-capture-retry");
    let output = run_capture_probe(&capture_loop, retried.path(), bound, 2);
    assert!(
        output.status.success(),
        "a capture the assertions accept should end the loop: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(evaluation_count(retried.path()), 3);
    assert_eq!(kept_captures(retried.path()), 3);
    assert_eq!(
        fs::read_to_string(retried.path().join("narrow.png")).expect("accepted capture"),
        "capture 3\n",
        "the accepted attempt is the one published as narrow.png"
    );
    let attempts = fs::read_to_string(retried.path().join("capture-attempts.txt"))
        .expect("attempt ledger should be written");
    assert_eq!(attempts.matches("rejected:").count(), 2);
    assert_eq!(attempts.matches("accepted").count(), 1);

    let exhausted = unique_temp_dir("okp-narrow-width-capture-exhausted");
    let output = run_capture_probe(&capture_loop, exhausted.path(), bound, u32::MAX);
    assert!(
        !output.status.success(),
        "a defect must not be waited away by the retry"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("failed on every one of {bound} captures")),
        "the failure names the bound it exhausted: {stderr}"
    );
    assert!(
        stderr.contains("OSC surface lacks contrast at narrow width"),
        "the failure carries every rejection: {stderr}"
    );
    assert_eq!(evaluation_count(exhausted.path()), bound);
    assert_eq!(kept_captures(exhausted.path()), bound as usize);
    assert!(
        exhausted.path().join("narrow.png").exists(),
        "a failure still ships an image, not only a number"
    );
}

/// A named region of a shell script, so a probe drives the shipped text rather than
/// a paraphrase of it that can drift.
fn shell_section(script: &str, start: &str, end: &str, what: &str) -> String {
    let (_, tail) = script
        .split_once(start)
        .unwrap_or_else(|| panic!("{what}: start anchor not found"));
    let (body, _) = tail
        .split_once(end)
        .unwrap_or_else(|| panic!("{what}: end anchor not found"));
    format!("{start}{body}")
}

fn run_probe(script: &str, what: &str) -> String {
    let output = Command::new("bash")
        .args(["-c", script])
        .output()
        .unwrap_or_else(|error| panic!("{what} should run: {error}"));
    assert!(
        output.status.success(),
        "{what} should succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Drive the capture loop with a stubbed screenshot and a stubbed acceptance that
/// rejects its first `rejections` calls.
fn run_capture_probe(capture_loop: &str, out_dir: &Path, bound: u32, rejections: u32) -> Output {
    let script = format!(
        r#"set -euo pipefail
OUT_DIR={out}
mkdir -p "$OUT_DIR"
CAPTURE_ATTEMPTS={bound}
CAPTURE_RETRY_DELAY=0
window_id=17
REJECTIONS={rejections}
printf '0' >"$OUT_DIR/evaluations"
sleep() {{ return 0; }}
playback_surface_is_live() {{ return 0; }}
import() {{ printf 'capture %s\n' "$(( $(cat "$OUT_DIR/evaluations") + 1 ))" >"$3"; }}
# Command substitution runs this in a subshell, so the count lives in a file.
evaluate_capture() {{
  local calls
  calls=$(( $(cat "$OUT_DIR/evaluations") + 1 ))
  printf '%s' "$calls" >"$OUT_DIR/evaluations"
  if (( calls <= REJECTIONS )); then
    echo "OSC surface lacks contrast at narrow width: mean=0"
    return 1
  fi
  printf 'osc-mean=0.0747 osc-left=1 osc-panel=0.9 panel=0.99\n'
}}
{capture_loop}
"#,
        out = out_dir.display()
    );
    Command::new("bash")
        .args(["-c", &script])
        .output()
        .expect("capture loop probe should run")
}

fn evaluation_count(out_dir: &Path) -> u32 {
    fs::read_to_string(out_dir.join("evaluations"))
        .expect("evaluation counter should be written")
        .trim()
        .parse()
        .expect("evaluation counter should be a number")
}

fn kept_captures(out_dir: &Path) -> usize {
    fs::read_dir(out_dir)
        .expect("probe output directory should exist")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("narrow-attempt-")
        })
        .count()
}

#[test]
fn chapters_panel_smoke_reaims_after_fit_to_video() {
    let smoke = include_str!("../../../../scripts/smoke-linux-chapters-panel.sh");
    assert!(
        smoke.contains("chapters-detect-0"),
        "the smoke should aim at the published Detect row geometry"
    );
    assert!(smoke.contains("wait_for_fitted_window"));
    assert!(smoke.contains("detect_click_point"));
    assert!(!smoke.contains("width - 170"));

    let window_rs = include_str!("../../../../rust/crates/okp-linux-gtk/src/window.rs");
    assert!(
        window_rs.contains("prefix: \"chapters-detect\"")
            && window_rs.contains("css_class: \"okp-detect-row\"")
    );

    let probe = r#"set -euo pipefail
OUT_DIR=${1:?}
mkdir -p "$OUT_DIR"
PLAIN_LOG="$OUT_DIR/plain.log"
cat >"$PLAIN_LOG" <<'GEO'
interaction: geometry part=window reason=map seq=1 w=1120.0 h=680.0
interaction: geometry part=side-panel reason=map seq=1 local-x=804.0 local-y=44.0 w=316.0 h=556.0 interactive=1
interaction: geometry part=chapters-detect-0 reason=map seq=1 local-x=816.0 local-y=200.0 w=292.0 h=52.0 interactive=1
interaction: geometry part=window reason=resize seq=2 w=640.0 h=360.0
interaction: geometry part=side-panel reason=resize seq=2 local-x=324.0 local-y=44.0 w=316.0 h=236.0 interactive=1
interaction: geometry part=chapters-detect-0 reason=resize seq=2 local-x=336.0 local-y=200.0 w=292.0 h=52.0 interactive=1
GEO

detect_click_point() {
  python3 - "$PLAIN_LOG" <<'PY'
import sys
log = sys.argv[1]
window_seq = ""
planes = {}
for line in open(log, encoding="utf-8", errors="replace"):
    if not line.startswith("interaction: geometry "):
        continue
    tokens = dict(item.split("=", 1) for item in line.split()[2:] if "=" in item)
    part = tokens.get("part")
    if not part:
        continue
    seq = tokens.get("seq", "")
    if part == "window" and seq:
        window_seq = seq
        planes[part] = tokens
    elif window_seq and seq == window_seq:
        planes[part] = tokens
row = planes["chapters-detect-0"]
x = float(row["local-x"]); y = float(row["local-y"])
w = float(row["w"]); h = float(row["h"])
print(round(x + w / 2), round(y + h / 2))
PY
}

stale_width=1120
stale_x=$((stale_width - 170))
point="$(detect_click_point)"
read -r aim_x aim_y <<<"$point"
if [[ "$stale_x" -eq "$aim_x" ]]; then
  echo "stale_and_fresh_agree=x=$aim_x"
  exit 2
fi
if [[ "$aim_x" -lt 324 || "$aim_x" -gt 616 ]]; then
  echo "aim_outside_panel=x=$aim_x"
  exit 3
fi
printf 'stale_x=%s aim_x=%s aim_y=%s\n' "$stale_x" "$aim_x" "$aim_y"
"#;

    let root = unique_temp_dir("okp-chapters-panel-fit-aim");
    let observed = run_probe(
        &probe.replace("${1:?}", &format!("\"{}\"", root.path().display())),
        "chapters panel fit aim probe",
    );
    assert_eq!(observed.trim(), "stale_x=950 aim_x=482 aim_y=226");
}

#[test]
fn fullscreen_portability_capture_reads_the_application_toplevel() {
    let fullscreen = include_str!("../../../../scripts/smoke-linux-fullscreen-chrome.sh");
    assert_eq!(
        fullscreen.matches("import -window \"$window_id\"").count(),
        2
    );
    assert!(!fullscreen.contains("import -window root"));
    assert!(fullscreen.contains("FLATPAK_ID=com.befeast.okplayer"));
    assert!(fullscreen.contains("OKP_TEST_DRI_DEVICE_ROOT=\"$OUT_DIR/no-dri-devices\""));
    assert!(fullscreen.contains("mode=software-no-dri"));
    assert!(fullscreen.contains("backend=libmpv-software"));
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "isolated Xvfb session should pass: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_clean_evidence(evidence: &str) {
    assert!(evidence.contains("xvfb_ready=true"));
    assert!(evidence.contains("command_status=0"));
    assert!(evidence.contains("xvfb_alive_before_teardown=true"));
    assert!(evidence.contains("xvfb_teardown=clean"));
    assert!(evidence.contains("status=pass"));
}

struct XvfbFixture {
    root: PathBuf,
    fake_bin: PathBuf,
    script: PathBuf,
}

impl XvfbFixture {
    fn new(root: &Path) -> Self {
        let root = root.to_path_buf();
        let fake_bin = root.join("bin");
        fs::create_dir_all(&fake_bin).expect("fake bin should be created");
        write_executable(&fake_bin.join("Xvfb"), FAKE_XVFB);
        write_executable(&fake_bin.join("xauth"), "#!/usr/bin/env bash\nexit 0\n");
        write_executable(&fake_bin.join("xprop"), FAKE_XPROP);
        write_executable(
            &fake_bin.join("mcookie"),
            "#!/usr/bin/env bash\nprintf '0123456789abcdef0123456789abcdef\\n'\n",
        );
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join("scripts/run-linux-isolated-xvfb-session.sh");
        Self {
            root,
            fake_bin,
            script,
        }
    }

    fn run(&self, name: &str) -> Output {
        let server_args = ["-screen", "0", "640x480x24", "-nolisten", "tcp"].join(" ");
        Command::new("bash")
            .arg(&self.script)
            .arg(self.root.join(format!("{name}-evidence.txt")))
            .arg(self.root.join(format!("{name}-xvfb.log")))
            .arg(server_args)
            .arg("bash")
            .arg("-c")
            .arg("exit 0")
            .env("FAKE_XVFB_PIDS", self.root.join("xvfb-pids"))
            .env("OKP_XVFB_FIRST_SERVER_NUM", "700")
            .env("OKP_XVFB_LAST_SERVER_NUM", "700")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.fake_bin.display(),
                    std::env::var("PATH").expect("PATH should be set")
                ),
            )
            .output()
            .expect("isolated Xvfb wrapper should run")
    }

    fn evidence(&self, name: &str) -> String {
        fs::read_to_string(self.root.join(format!("{name}-evidence.txt")))
            .expect("Xvfb evidence should be captured")
    }
}

fn write_executable(path: &Path, contents: &str) {
    fs::write(path, contents).expect("fake executable should be written");
    let mut permissions = fs::metadata(path)
        .expect("fake executable metadata should be readable")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("fake executable should be executable");
}

/// Like the real one, it answers only once the server of this session is up. A probe that
/// always succeeds lets the wrapper reap a server that has not yet recorded its process ID.
const FAKE_XPROP: &str = r#"#!/usr/bin/env bash
set -euo pipefail
kill -0 "$(tail -n 1 "$FAKE_XVFB_PIDS")"
"#;

const FAKE_XVFB: &str = r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$BASHPID" >>"$FAKE_XVFB_PIDS"
while :; do
  sleep 1
done
"#;
