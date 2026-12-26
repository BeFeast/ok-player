#![cfg(target_os = "linux")]

use okp_test_fixtures::write_executable;
use std::fs;
use std::os::unix::fs::symlink;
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
fn main_window_sessions_are_private_and_start_no_player_over_a_held_name() {
    let idle = run_smoke(
        "smoke-linux-main-window.sh",
        "session-only",
        &[("OKP_MAIN_WINDOW_IDLE_ONLY", "1")],
    );
    idle.assert_session("1280x900x24 -nolisten tcp -noreset", &[":7.0"]);

    let fit = |fault| {
        let env = [("OKP_MAIN_WINDOW_FIT_ONLY", "1"), ("CC", "cc")];
        run_smoke("smoke-linux-main-window.sh", fault, &env)
    };
    let screens = "1280x900x24 -screen 1 1024x768x24 -nolisten tcp -noreset";
    let held = fit("names-held");
    assert_ne!(held.status, Some(0));
    held.assert_session(screens, &[":7.0"]);
    assert!(held.calls("player").is_empty());
    let out = held.root.path().join("out");
    assert_eq!(
        held.calls("dbus-names"),
        [format!(
            "cache={0}/fit-cache runtime={0}/fit-runtime com.befeast.okplayer \
             org.mpris.MediaPlayer2.okplayer org.a11y.Bus org.a11y.atspi.Registry",
            out.display()
        )]
    );
    let evidence = held.read("fit-evidence.txt");
    assert!(evidence.contains("xdg_runtime_mode=700\naccessibility_disabled=true\n"));
    let ready = held.read("fit-lifecycle.log");
    assert!(ready.contains("display=:7.0 label=primary"), "{ready}");
    assert!(ready.contains("display=:7.1 label=secondary"), "{ready}");
    let compiler = held.calls("cc").join("\n");
    assert!(
        compiler.starts_with("-Wall -Wextra -Werror ")
            && compiler.contains("/scripts/send-x11-close-request.c -o ")
            && compiler.ends_with(" -lX11"),
        "{compiler}"
    );

    let one_screen = fit("wm-primary-only");
    assert_ne!(one_screen.status, Some(0));
    assert!(one_screen.calls("dbus-names").is_empty());
}

#[test]
fn fitted_window_must_stay_inside_its_workarea_and_monitor() {
    let script = include_str!("../../../../scripts/smoke-linux-main-window.sh");
    let end = "\nwait_for_log() {";
    let helpers = shell_section(script, "fit_log_rect() {", end, "containment");
    for (workarea, window, contained) in [
        ("1024x700+1280,0", "960x540+1300,20", true),
        ("1024x700+1280,0", "960x540+1200,20", false),
        ("1024x700+1280,0", "960x540+1300,200", false),
        ("1024x700+1280,0", "960x540+1400,20", false),
        ("1024x800+1280,0", "960x540+1300,20", false),
    ] {
        let probe = format!(
            "rg() {{ grep -E \"$@\"; }}\n{helpers}\nassert_logged_fit_containment \"$LOG\" fit"
        );
        let root = unique_temp_dir("okp-fit-containment");
        let log = root.path().join("app.log");
        fs::write(
            &log,
            format!(
                "window fit request: video=1x1 monitor_geometry=1024x768+1280,0 \
                 workarea={workarea} window={window}\n"
            ),
        )
        .unwrap();
        let output = Command::new("bash")
            .args(["-euo", "pipefail", "-c", &probe])
            .env("LOG", &log)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), contained, "{workarea} {window}");
    }
}

#[test]
fn main_window_close_asks_the_window_manager_once_and_never_types() {
    let script = include_str!("../../../../scripts/smoke-linux-main-window.sh");
    let close = shell_section(script, "close_app() {", "\nquit_app()", "close helper");
    let root = unique_temp_dir("okp-close-route");
    let probe = format!(
        r#"set -euo pipefail
OUT_DIR={out}
X11_CLOSE_REQUEST=request
request() {{ echo "request $*" >>"$OUT_DIR/calls"; [[ "$1" != --probe ]] || return 3; }}
xdotool() {{ echo "xdotool $*" >>"$OUT_DIR/calls"; }}
finish_app_shutdown() {{ cat "$OUT_DIR/calls"; echo "finish $1"; }}
{close}
close_app 4194310
"#,
        out = root.path().display()
    );
    assert_eq!(
        run_probe(&probe, "close route"),
        "request 4194310\nrequest --probe 4194310\nfinish last_window_close\n"
    );
}

/// The helper itself, linked against a fake Xlib that raises the error it is told to.
#[test]
fn close_request_reaches_the_root_window_and_knows_a_gone_window() {
    let root = unique_temp_dir("okp-close-request");
    let binary = root.path().join("close-request");
    let xlib = root.path().join("xlib.c");
    fs::write(&xlib, FAKE_XLIB).unwrap();
    // As the smoke script does: the headers may be outside the compiler's own folders.
    let flags = Command::new("pkg-config")
        .args(["--cflags", "x11"])
        .output()
        .expect("pkg-config should run");
    assert_success(&flags);
    let compiled = Command::new("cc")
        .args(String::from_utf8_lossy(&flags.stdout).split_whitespace())
        .arg(repository().join("scripts/send-x11-close-request.c"))
        .arg(&xlib)
        .arg("-o")
        .arg(&binary)
        .output()
        .expect("cc should run");
    assert_success(&compiled);
    let run = |args: &[&str], error: &str| {
        let mut command = Command::new(&binary);
        let output = command.args(args).env("X_ERROR", error).output().unwrap();
        let sent = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), sent)
    };
    // 1572864 is SubstructureRedirectMask | SubstructureNotifyMask.
    let request = "_NET_CLOSE_WINDOW window=66 to=77 mask=1572864\n".to_owned();
    assert_eq!(run(&["0x42"], "0"), (Some(0), request));
    assert_eq!(run(&["--probe", "0x42"], "0"), (Some(0), String::new()));
    // BadWindow, then BadDrawable: the window can die between the two round trips.
    for gone in ["3", "9"] {
        assert_eq!(run(&["0x42"], gone), (Some(3), String::new()));
        assert_eq!(run(&["--probe", "0x42"], gone), (Some(3), String::new()));
    }
    assert_eq!(run(&["0x42"], "10"), (Some(1), String::new()));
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
    for (name, width) in [
        ("narrow-width", 1280),
        ("fullscreen-chrome", 1280),
        ("compact-mode", 1280),
        ("window-drag", 1440),
    ] {
        let script = &format!("smoke-linux-{name}.sh");
        let stuck = run_smoke(script, "wm-never", &[]);
        assert_eq!(stuck.status, Some(75), "{script}: {}", stuck.stderr);
        stuck.assert_session(&format!("{width}x900x24 -nolisten tcp"), &[":7.0"]);
        assert!(stuck.calls("player").is_empty(), "{script}");

        let ready = run_smoke(script, "player-exits", &[]);
        assert_eq!(ready.calls("player").len(), 1, "{script}");
        if name != "window-drag" {
            assert_eq!(stuck.read("xfwm4-ready.txt"), "ready=false\n", "{script}");
            assert!(ready.read("xfwm4-ready.txt").ends_with("\nready=true\n"));
            let custom = [("OKP_SESSION_INFRA_EXIT_CODE", "83")];
            assert_eq!(run_smoke(script, "wm-never", &custom).status, Some(83));
        }
    }
}

#[test]
fn player_window_drag_smoke_covers_survival_cancel_and_recovery() {
    // Drags 1-3 are the video surface, the cancelled one and the one after it, for which the
    // smoke comes back from Home; 4 is the top bar of Home.
    for (fault, complaint) in [
        ("", ""),
        // The window manager takes the pointer late, and the button is still down.
        ("late-1", ""),
        ("late-3", ""),
        // Escape during the drag is the window manager's, and the one after it the player's.
        ("escape-stays", "Escape did not put the window back"),
        ("escape-leaks", "also took the viewer to Home"),
        (
            "dies-on-escape",
            "did not get to this point: Escape with no drag opens Home",
        ),
        ("stays-1", "video-surface-drag did not move the window"),
        (
            "stays-2",
            "the drag to be cancelled did not move the window",
        ),
        ("stays-3", "post-cancel-drag did not move the window"),
        ("stays-4", "dragging the top bar of Home did not move"),
        ("no-way-back", "Home is still shown after"),
        ("lost-1", "video-surface-drag sequence 1 did not"),
        ("lost-2", "Escape-cancelled drag sequence 2 did not"),
        ("lost-3", "post-cancel-drag sequence 3 did not"),
        ("no-begin-3", "post-cancel-drag did not begin"),
        ("no-end", "expected at least one GTK end/cancel edge"),
        ("crash", "player exited during compositor-cancel"),
        ("dies-in-4", "player exited during home-top-bar-drag"),
        ("panicked at x", "a fatal process diagnostic"),
        ("fatal runtime error: x", "a fatal process diagnostic"),
        ("Aborted", "a fatal process diagnostic"),
        ("core dumped", "a fatal process diagnostic"),
    ] {
        let run = run_smoke("smoke-linux-window-drag.sh", fault, &[]);
        let passed = run.status == Some(0);
        assert_eq!(passed, complaint.is_empty(), "{fault}: {}", run.stderr);
        assert!(run.stderr.contains(complaint), "{fault}: {}", run.stderr);
        let results = run.root.path().join("out/results.txt");
        assert_eq!(results.exists(), passed, "{fault}");
        if passed {
            let results = run.read("results.txt");
            let (measured, verdicts): (Vec<_>, Vec<_>) = results
                .lines()
                .partition(|line| line.contains("_ms=") || line.contains("_clicks="));
            let measured: Vec<_> = measured
                .iter()
                .map(|line| line.split_once('=').unwrap())
                .collect();
            assert_eq!(
                measured.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
                [
                    "video_surface_drag_moved_after_ms",
                    "cancelled_drag_moved_after_ms",
                    "return_to_video_clicks",
                    "post_cancel_drag_moved_after_ms",
                    "home_top_bar_moved_after_ms",
                ],
                "{fault}"
            );
            assert!(
                measured.iter().all(|(_, number)| {
                    number.parse::<u64>().is_ok_and(|number| number <= 10_000)
                })
            );
            assert_eq!(
                verdicts.join(" "),
                "video_surface_handoff_survival=pass video_surface_drag_handoff=observed \
                 compositor_cancel_survival=pass compositor_cancel_drag_handoff=observed \
                 compositor_cancel_window_returned=observed \
                 compositor_cancel_kept_the_film=observed plain_escape_opened_home=observed \
                 post_cancel_drag=pass post_cancel_drag_handoff=observed \
                 fresh_drag_begin_boundaries=observed gtk_completion_edge=observed \
                 video_surface_window_moved=observed \
                 home_top_bar_drag_survival=pass home_top_bar_window_moved=observed \
                 fatal_diagnostics=absent"
            );
        }
    }
}

#[test]
fn narrow_width_portability_capture_uses_a_long_lived_dark_fixture() {
    let narrow = include_str!("../../../../scripts/smoke-linux-narrow-width.sh");
    // The fixture has to outlast the readiness wait and the bounded re-captures, in
    // the smoke's own default and in the caller that hands it a clip of its own.
    let clip = "-i color=c=0x101010:s=640x360:r=2:d=120 ";
    let smoke = run_smoke("smoke-linux-narrow-width.sh", "player-exits", &[]);
    assert!(smoke.calls("ffmpeg").join("\n").contains(clip));
    assert!(smoke.calls("player")[0].ends_with("/out/dark.mkv"));
    let given = run_smoke(
        "smoke-linux-narrow-width.sh Cargo.toml",
        "player-exits",
        &[],
    );
    assert!(given.calls("player")[0].ends_with(" Cargo.toml"));
    let portability = include_str!("../../../../scripts/verify-linux-package-portability.sh");
    let lane = shell_section(portability, "run_narrow_width_smoke() {", "\n}\n", "lane");
    let clips = shell_section(portability, "ffmpeg -hide", "\n\nAPP_ROOT", "fixtures");
    let observed = run_probe(
        &format!(
            "set -eu; scratch=S; OKP_SMOKE_OUTPUT_DIR=O\nffmpeg() {{ echo \"$*\"; }}\n\
             narrow() {{ echo \"narrow $*\"; }}\n{}\n}}\n{clips}\nrun_narrow_width_smoke B",
            lane.replace("/workspace/scripts/smoke-linux-narrow-width.sh", "narrow")
        ),
        "portability narrow-width lane",
    );
    let dark = observed.lines().find(|line| line.ends_with(" S/dark.mkv"));
    assert!(dark.is_some_and(|line| line.contains(clip)), "{observed}");
    assert!(observed.ends_with("narrow B O S/dark.mkv\n"), "{observed}");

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
    let run = run_smoke("smoke-linux-fullscreen-chrome.sh", "", &[]);
    assert_eq!(run.status, Some(0), "{}", run.stderr);
    let out = run.root.path().join("out");
    let capture = |name| format!("-window 4194310 {}/fullscreen-{name}.png", out.display());
    assert_eq!(run.calls("import"), [capture("playing"), capture("paused")]);
    let devices = out.join("no-dri-devices");
    let player = run.calls("player").join("\n");
    let sandbox = format!("flatpak=com.befeast.okplayer dri={} ", devices.display());
    assert!(player.starts_with(&sandbox), "{player}");
    assert_eq!(fs::read_dir(devices).unwrap().count(), 0);

    let hardware = run_smoke("smoke-linux-fullscreen-chrome.sh", "hardware", &[]);
    assert_eq!(hardware.status, Some(1));
    assert!(hardware.stderr.contains("package-bound software renderer"));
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

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

struct SmokeRun {
    root: tempfile::TempDir,
    status: Option<i32>,
    stderr: String,
}

/// Run a whole smoke script against a fake desktop and player. `smoke` is the script and its
/// arguments after the player and the output directory; `fault` is what goes wrong there.
fn run_smoke(smoke: &str, fault: &str, env: &[(&str, &str)]) -> SmokeRun {
    let mut words = smoke.split(' ');
    let script = words.next().unwrap();
    let root = unique_temp_dir("okp-fake-desktop");
    let path = root.path();
    let media = path.join("tests/OkPlayer.IntegrationTests/fixtures");
    for dir in [&path.join("bin"), &path.join("scripts"), &media] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(media.join("subtest.mkv"), "").unwrap();
    symlink(repository().join("brand"), path.join("brand")).unwrap();
    let text = fs::read(repository().join("scripts").join(script)).unwrap();
    write_executable(&path.join("scripts").join(script), text);
    write_executable(&path.join("fake"), FAKE_DESKTOP);
    for name in FAKE_COMMANDS.split_whitespace() {
        symlink("../fake", path.join(name)).unwrap();
    }
    let output = Command::new(path.join("scripts").join(script))
        .args([path.join("bin/player"), path.join("out")])
        .args(words)
        .env_remove("DISPLAY")
        .env_remove("OKP_SESSION_INFRA_EXIT_CODE")
        .env("PATH", format!("{}/bin:/usr/bin:/bin", path.display()))
        .env("WORLD", path)
        .env("FAULT", fault)
        .envs(env.iter().copied())
        .output()
        .expect("smoke should run");
    SmokeRun {
        status: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        root,
    }
}

impl SmokeRun {
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root.path().join("out").join(name)).expect("smoke evidence")
    }

    fn calls(&self, command: &str) -> Vec<String> {
        let calls = fs::read_to_string(self.root.path().join("calls")).unwrap();
        let prefix = format!("{command} ");
        let matching = calls.lines().filter_map(|line| line.strip_prefix(&prefix));
        matching.map(str::to_owned).collect()
    }

    /// One Xvfb with Mesa's EGL and GLX left on, one bus inside it, one Xfwm.
    fn assert_session(&self, screens: &str, managers: &[&str]) {
        let egl = "egl=/usr/share/glvnd/egl_vendor.d/50_mesa.json";
        assert_eq!(self.calls("xvfb"), [format!("{egl} -screen 0 {screens}")]);
        assert_eq!(self.calls("dbus"), ["display=:7.0"]);
        let managers: Vec<_> = managers
            .iter()
            .map(|display| format!("{display} --sm-client-disable"))
            .collect();
        assert_eq!(self.calls("xfwm4"), managers);
        assert!(self.calls("unisolated").is_empty());
    }
}

const FAKE_COMMANDS: &str = "bin/xfwm4 bin/xprop bin/xdotool bin/xwininfo bin/import bin/magick
    bin/rg bin/sleep bin/ffmpeg bin/ffprobe bin/Xvfb bin/xauth bin/gdbus bin/flock bin/mcookie
    bin/xvfb-run bin/dbus-run-session bin/cc bin/pkg-config bin/player
    scripts/run-linux-isolated-xvfb-session.sh scripts/run-linux-isolated-dbus-session.sh
    scripts/wait-for-x11-app-clear.sh scripts/wait-for-dbus-names-clear.sh
    scripts/generate-linux-acceptance-media.sh scripts/make-linux-long-video-fixture.sh";

const FAKE_DESKTOP: &str = r#"#!/usr/bin/env bash
set -euo pipefail
log() { printf '%s\n' "$*" >>"$WORLD/calls"; }
name="${0##*/}"
case "$name" in
  run-linux-isolated-xvfb-session.sh)
    log "xvfb egl=${__EGL_VENDOR_LIBRARY_FILENAMES:-} $3"
    export DISPLAY=:7.0
    exec "${@:4}" ;;
  run-linux-isolated-dbus-session.sh) log "dbus display=${DISPLAY:-}"; exec "${@:2}" ;;
  xvfb-run|dbus-run-session) log "unisolated $name" ;;
  wait-for-x11-app-clear.sh) : >"$2" ;;
  wait-for-dbus-names-clear.sh)
    : >"$1"
    log "dbus-names cache=$XDG_CACHE_HOME runtime=$XDG_RUNTIME_DIR ${*:2}"
    [[ "$FAULT" != names-held ]] ;;
  xfwm4) log "xfwm4 $DISPLAY $*"; exec /bin/sleep 30 ;;
  xprop)
    for _ in {1..500}; do grep -q '^xfwm4 ' "$WORLD/calls" && break; /bin/sleep 0.01; done
    [[ "$FAULT" != wm-never && "$FAULT$DISPLAY" != wm-primary-only:7.1 &&
      "$*" == '-root _NET_SUPPORTING_WM_CHECK' ]] && echo 'WM_CHECK: window id # 0x2000' ;;
  pkg-config) [[ "$*" != *--libs* ]] || echo -lX11 ;;
  cc) log "cc $*" ;;
  make-linux-long-video-fixture.sh) mkdir -p "$(dirname "$1")"; : >"$1" ;;
  import|ffmpeg) log "$name $*"; : >"${!#}" ;;
  magick) [[ "$*" == *playing* ]] && echo 0 || echo 1 ;;
  xwininfo)
    printf '  Absolute upper-left X:  %s\n' "$(cat "$WORLD/left" 2>/dev/null || echo 0)"
    printf '  Width: 1280\n  Height: 900\n  Map State: IsViewable\n' ;;
  rg) exec grep -E "$@" ;;
  sleep)
    # Short sleeps are polls; a long one waits for the player to come up, or for the window
    # manager where the test looks no further.
    [[ "$1" == 0.05 ]] && exit 0
    [[ "$1" == 0.* ]] && exec /bin/sleep 0.02
    up=player; [[ "$FAULT" == session-only ]] && up=xfwm4
    for _ in {1..3000}; do grep -q "^$up " "$WORLD/calls" && break; /bin/sleep 0.01; done ;;
  player)
    [[ "$FAULT" =~ panicked|fatal|Aborted|dumped ]] && echo "$FAULT"
    mode=software-no-dri; [[ "$FAULT" == hardware ]] && mode=hardware
    echo "Renderer policy: mode=$mode flatpak=true dri-accessible=false backend=libmpv-software hwdec=no render-api=sw gsk-renderer=cairo"
    echo 'Software renderer: backend=libmpv-software format=bgr0 scene-renderer=cairo'
    echo 'interaction: geometry part=idle-footer-0 local-x=0.0 local-y=0.0 w=1280.0 h=56.0'
    echo 'interaction: geometry part=idle-footer-button-0 local-x=900.0 local-y=8.0 w=40.0 h=40.0'
    if [[ -n "${OKP_DEBUG_PLAYLIST_SMOKE:-}" ]]; then
      echo 'interaction: geometry part=welcome interactive=0'
      echo 'playlist-smoke: file-loaded'
    fi
    readlink "/proc/$$/fd/1" >"$WORLD/app-log"
    echo "$PPID" >"$WORLD/app-pid"
    log "player flatpak=${FLATPAK_ID:-} dri=${OKP_TEST_DRI_DEVICE_ROOT:-} $*"
    [[ "$FAULT" == player-exits ]] && { rm "$WORLD/app-log"; exit 1; }
    exec >/dev/null 2>&1
    trap 'rm -f "$WORLD/app-log"; exit 0' TERM
    for _ in {1..3000}; do /bin/sleep 0.02; done ;;
  xdotool)
    [[ -s "$WORLD/app-log" ]] || { [[ "$1" != search ]]; exit; }
    die() {
      pid="$(<"$WORLD/app-pid")"
      kill "$pid"
      while kill -0 "$pid" 2>/dev/null; do /bin/sleep 0.01; done
    }
    event() { echo "interaction: player-window-move$1" >>"$(<"$WORLD/app-log")"; }
    drag="$(cat "$WORLD/drag" 2>/dev/null || echo 0)"
    case "$*" in
      search*) echo 4194310 ;;
      *mousedown*)
        drag=$((drag + 1))
        echo "$drag" >"$WORLD/drag"
        : >"$WORLD/held"
        [[ "$FAULT" == "no-begin-$drag" ]] || event "-begin sequence=$drag" ;;
      mousemove_relative*)
        [[ "$FAULT" == "lost-$drag" || -e "$WORLD/on-home" || -e "$WORLD/moving-$drag" ]] ||
          event " sequence=$drag"
        echo step >>"$WORLD/moving-$drag"
        # The window follows what the player has handed over, and only while the button is down.
        [[ "$FAULT" == "lost-$drag" || "$FAULT" == "stays-$drag" || -e "$WORLD/on-home" ]] && exit 0
        [[ "$FAULT" == "late-$drag" && "$(wc -l <"$WORLD/moving-$drag")" -lt 6 ]] && exit 0
        echo "$((drag * 90))" >"$WORLD/left" ;;
      mouseup*)
        rm -f "$WORLD/held"
        [[ "$FAULT" == no-end ]] || event "-end sequence=$drag"
        [[ "$FAULT" != "dies-in-$drag" ]] || die ;;
      *Escape*)
        [[ "$FAULT" != crash ]] || { die; exit; }
        # xdotool lets the button go first when it is told to clear the modifiers.
        [[ "$*" != *--clearmodifiers* ]] || rm -f "$WORLD/held"
        if [[ -e "$WORLD/held" ]]; then
          [[ "$FAULT" == escape-stays ]] || echo "$(((drag - 1) * 90))" >"$WORLD/left"
          [[ "$FAULT" == escape-leaks ]] || exit 0
        fi
        [[ "$FAULT" != dies-on-escape ]] || { die; exit; }
        : >"$WORLD/on-home"
        actions='geometry part=idle-actions-0 local-x=150.0 local-y=300.0 w=300.0 h=40.0'
        echo "interaction: $actions" >>"$(<"$WORLD/app-log")"
        echo 'interaction: geometry part=welcome interactive=1' >>"$(<"$WORLD/app-log")" ;;
      'mousemove --window 4194310 180 320 click 1')
        [[ "$FAULT" != no-way-back ]] || exit 0
        rm "$WORLD/on-home"
        echo 'interaction: geometry part=welcome interactive=0' >>"$(<"$WORLD/app-log")" ;;
    esac ;;
esac
"#;

const FAKE_XLIB: &str = r#"#include <X11/Xlib.h>
#include <stdio.h>
#include <stdlib.h>
static Screen screen = {.root = 77};
static XErrorHandler handler;
static const char *atom;
Display *XOpenDisplay(const char *name) { return (Display *)&screen; }
int XCloseDisplay(Display *display) { return 0; }
int XSync(Display *display, Bool discard) { return 0; }
XErrorHandler XSetErrorHandler(XErrorHandler next) { handler = next; return NULL; }
Atom XInternAtom(Display *display, const char *name, Bool existing) { atom = name; return 1; }
Status XGetWindowAttributes(Display *display, Window window, XWindowAttributes *out) {
    XErrorEvent error = {.error_code = atoi(getenv("X_ERROR"))};
    out->screen = &screen;
    if (error.error_code) handler(display, &error);
    return !error.error_code;
}
Status XSendEvent(Display *display, Window to, Bool propagate, long mask, XEvent *event) {
    printf("%s window=%lu to=%lu mask=%ld\n", atom, event->xclient.window, to, mask);
    return 1;
}
"#;
