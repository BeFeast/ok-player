use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use okp_core::project_health::{HealthStatus, ProjectHealthOutcome};
use okp_test_fixtures::unique_temp_dir;

#[test]
fn failed_fetch_bodies_reach_the_core_evaluator() {
    for failure in [
        "windows",
        "windows-candidate-manifest",
        "windows-candidate-feed",
        "candidate",
        "stable",
    ] {
        let output = run_live(failure);
        assert_ne!(
            output.status.code(),
            Some(2),
            "{failure} fetch must not become a collector startup failure: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let outcome: ProjectHealthOutcome =
            serde_json::from_slice(&output.stdout).expect("collector should emit outcome JSON");
        let (name, expected_blocking, expected_healthy, reason) = match failure {
            "windows" => (
                "windows-static-feed",
                true,
                false,
                "Windows static feed is unreachable",
            ),
            "candidate" => (
                "linux-candidate-delivery",
                true,
                false,
                "Linux candidate feed is unreachable",
            ),
            "windows-candidate-manifest" => (
                "windows-candidate-delivery",
                true,
                false,
                "Windows candidate identity manifest is unreachable",
            ),
            "windows-candidate-feed" => (
                "windows-candidate-delivery",
                true,
                false,
                "Windows candidate feed is unreachable",
            ),
            "stable" => (
                "linux-stable-release-cadence",
                false,
                true,
                "Stable Linux release query is unreachable",
            ),
            _ => unreachable!(),
        };
        let check = outcome
            .checks
            .iter()
            .find(|check| check.name == name)
            .expect("expected health check");
        assert_eq!(check.blocking, expected_blocking, "{failure}");
        assert_eq!(outcome.healthy, expected_healthy, "{failure}");
        assert!(
            check.summary.contains(reason)
                || check.details.iter().any(|detail| detail.contains(reason)),
            "{failure}: {check:?}"
        );
    }
}

#[test]
fn candidate_workflow_watchdog_reasons_survive_live_collection() {
    for (scenario, reason_code, reason) in [
        (
            "workflow-disabled",
            "candidate-workflow-inactive",
            "workflow state is disabled_manually",
        ),
        (
            "schedule-stale",
            "candidate-schedule-stale",
            "no completed schedule run within 7200s while main has advanced",
        ),
        (
            "candidate-failures",
            "candidate-builds-failing",
            "candidate builds failing: gate bundled-mpv (6 consecutive)",
        ),
    ] {
        let output = run_live(scenario);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{scenario}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let outcome: ProjectHealthOutcome =
            serde_json::from_slice(&output.stdout).expect("collector should emit outcome JSON");
        let candidate = outcome
            .checks
            .iter()
            .find(|check| check.name == "linux-candidate-delivery")
            .expect("candidate check");
        assert!(
            candidate
                .reason_codes
                .iter()
                .any(|code| code == reason_code)
        );
        assert!(
            candidate.summary.contains(reason)
                || candidate
                    .details
                    .iter()
                    .any(|detail| detail.contains(reason)),
            "{scenario}: {candidate:?}"
        );
    }
}

#[test]
fn active_current_main_candidate_run_survives_live_collection() {
    let output = run_live("candidate-active");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outcome: ProjectHealthOutcome =
        serde_json::from_slice(&output.stdout).expect("collector should emit outcome JSON");
    let candidate = outcome
        .checks
        .iter()
        .find(|check| check.name == "linux-candidate-delivery")
        .expect("candidate check");
    assert_eq!(candidate.status, HealthStatus::Warning);
    assert!(
        candidate
            .reason_codes
            .iter()
            .any(|code| code == "candidate-delivery-in-progress")
    );
    assert!(candidate.summary.contains("workflow_dispatch run"));
    assert!(candidate.summary.contains("in_progress"));
    assert!(candidate.summary.contains("7s into 5400s limit"));
}

#[test]
fn repeated_green_candidate_nondelivery_survives_live_collection() {
    let (output, gh_log) = run_live_with_gh_log("candidate-green-nondelivery");
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outcome: ProjectHealthOutcome =
        serde_json::from_slice(&output.stdout).expect("collector should emit outcome JSON");
    let candidate = outcome
        .checks
        .iter()
        .find(|check| check.name == "linux-candidate-delivery")
        .expect("candidate check");
    assert!(
        candidate
            .reason_codes
            .iter()
            .any(|code| code == "candidate-success-without-delivery")
    );
    assert!(
        candidate
            .reason_codes
            .iter()
            .any(|code| code == "candidate-repeated-success-without-delivery")
    );
    assert!(
        candidate
            .details
            .iter()
            .any(|detail| detail.contains("2 successful Linux Candidate runs within 7200s"))
    );
    let history_query = gh_log
        .lines()
        .find(|line| {
            line.contains("run list")
                && line.contains("--workflow Linux Candidate")
                && line.contains("--status success")
        })
        .expect("bounded successful Linux Candidate history query");
    assert!(history_query.contains("--limit 100"), "{history_query}");
    assert!(history_query.contains("conclusion"), "{history_query}");
    assert!(history_query.contains("createdAt"), "{history_query}");
    assert!(history_query.contains("updatedAt"), "{history_query}");
}

#[test]
fn windows_candidate_automatic_failure_history_is_filtered_and_merged_newest_first() {
    let (output, gh_log) = run_live_with_gh_log("windows-candidate-failures");
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outcome: ProjectHealthOutcome =
        serde_json::from_slice(&output.stdout).expect("collector should emit outcome JSON");
    let candidate = outcome
        .checks
        .iter()
        .find(|check| check.name == "windows-candidate-delivery")
        .expect("Windows candidate check");
    assert!(
        candidate
            .reason_codes
            .iter()
            .any(|code| code == "windows-candidate-builds-failing")
    );
    assert!(
        candidate.summary.contains(
            "Windows candidate builder failing at gate Run core unit tests (3 consecutive)"
        )
    );
    let windows_queries = gh_log
        .lines()
        .filter(|line| line.contains("run list") && line.contains("--workflow Windows Candidate"))
        .collect::<Vec<_>>();
    assert_eq!(windows_queries.len(), 2, "{gh_log}");
    assert!(
        windows_queries
            .iter()
            .any(|line| line.contains("--event push")),
        "{gh_log}"
    );
    assert!(
        windows_queries
            .iter()
            .any(|line| line.contains("--event schedule")),
        "{gh_log}"
    );
    assert!(
        windows_queries
            .iter()
            .all(|line| line.contains("--limit 100") && line.contains("--event ")),
        "{gh_log}"
    );
}

#[test]
fn source_main_ci_settling_survives_collection_and_remains_fail_safe() {
    for (scenario, expected_code, expected_status, reason) in [
        (
            "source-ci-settling",
            Some(0),
            HealthStatus::Warning,
            "source/main CI is settling",
        ),
        (
            "source-ci-empty",
            Some(0),
            HealthStatus::Warning,
            "source/main CI is settling",
        ),
        (
            "source-ci-event-missing",
            Some(0),
            HealthStatus::Warning,
            "source/main CI is settling",
        ),
        (
            "source-ci-overdue",
            Some(1),
            HealthStatus::Fail,
            "exceeding 900s grace",
        ),
        (
            "source-ci-failed",
            Some(1),
            HealthStatus::Fail,
            "CI is completed/failure",
        ),
    ] {
        let output = run_live(scenario);
        assert_eq!(
            output.status.code(),
            expected_code,
            "{scenario}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let outcome: ProjectHealthOutcome =
            serde_json::from_slice(&output.stdout).expect("collector should emit outcome JSON");
        let source = outcome
            .checks
            .iter()
            .find(|check| check.name == "source-main-ci")
            .expect("source/main check");
        assert_eq!(source.status, expected_status, "{scenario}");
        assert!(
            source.summary.contains(reason)
                || source.details.iter().any(|detail| detail.contains(reason)),
            "{scenario}: {source:?}"
        );
    }
}

#[test]
fn snapshot_mode_uses_a_prebuilt_release_evaluator_without_remote_commands() {
    let root = unique_temp_dir("okp-project-health-offline");
    let scripts = root.path().join("scripts");
    let fake_bin = root.path().join("bin");
    let target = root.path().join("rust/target/release");
    fs::create_dir_all(&scripts).expect("scripts directory should be created");
    fs::create_dir_all(&fake_bin).expect("fake bin should be created");
    fs::create_dir_all(&target).expect("target directory should be created");
    let copied_checker = scripts.join("check-project-outcome.sh");
    fs::copy(checker_path(), &copied_checker).expect("copy checker fixture");
    write_executable(&target.join("okp-candidate"), PREBUILT_EVALUATOR_WRAPPER);
    let marker = root.path().join("unexpected-command");
    for command in ["cargo", "gh", "curl"] {
        write_executable(&fake_bin.join(command), SENTINEL_COMMAND);
    }
    let snapshot = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/project_health/fresh-accepted-snapshot.json");

    let output = Command::new("bash")
        .arg(&copied_checker)
        .arg("--snapshot")
        .arg(&snapshot)
        .env_remove("OKP_PROJECT_HEALTH_BIN")
        .env("OKP_REAL_HEALTH_BIN", evaluator_path())
        .env("OKP_TEST_SENTINEL", &marker)
        .env("PATH", path_with(&fake_bin))
        .output()
        .expect("snapshot evaluation should run");
    assert_ne!(
        output.status.code(),
        Some(2),
        "snapshot evaluation should reach the evaluator: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outcome = serde_json::from_slice::<ProjectHealthOutcome>(&output.stdout)
        .expect("snapshot evaluation should emit outcome JSON");
    assert!(outcome.healthy, "fresh accepted snapshot should be healthy");
    assert!(
        !marker.exists(),
        "snapshot mode invoked a remote/bootstrap command"
    );
}

#[test]
fn snapshot_mode_reports_a_precise_local_evaluator_prerequisite() {
    let root = unique_temp_dir("okp-project-health-no-evaluator");
    let scripts = root.path().join("scripts");
    let fake_bin = root.path().join("bin");
    fs::create_dir_all(&scripts).expect("scripts directory should be created");
    fs::create_dir_all(&fake_bin).expect("fake bin should be created");
    let copied_checker = scripts.join("check-project-outcome.sh");
    fs::copy(checker_path(), &copied_checker).expect("copy checker fixture");
    let marker = root.path().join("unexpected-command");
    write_executable(&fake_bin.join("cargo"), SENTINEL_COMMAND);
    let snapshot = root.path().join("snapshot.json");
    fs::write(&snapshot, b"{}\n").expect("write snapshot fixture");

    let output = Command::new("bash")
        .arg(&copied_checker)
        .arg("--snapshot")
        .arg(&snapshot)
        .env_remove("OKP_PROJECT_HEALTH_BIN")
        .env("OKP_TEST_SENTINEL", &marker)
        .env("PATH", path_with(&fake_bin))
        .output()
        .expect("missing evaluator fixture should run");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("offline snapshot evaluation requires executable"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!marker.exists(), "missing evaluator path invoked Cargo");
}

#[test]
fn live_mode_uses_a_prebuilt_repo_evaluator_without_cargo_and_stays_bounded() {
    let root = unique_temp_dir("okp-project-health-bounded-live");
    let scripts = root.path().join("scripts");
    let fake_bin = root.path().join("bin");
    let target = root.path().join("rust/target/debug");
    fs::create_dir_all(&scripts).expect("scripts directory should be created");
    fs::create_dir_all(&fake_bin).expect("fake bin should be created");
    fs::create_dir_all(&target).expect("target directory should be created");
    let copied_checker = scripts.join("check-project-outcome.sh");
    fs::copy(checker_path(), &copied_checker).expect("copy checker fixture");
    write_executable(&target.join("okp-candidate"), PREBUILT_EVALUATOR_WRAPPER);
    write_executable(&fake_bin.join("gh"), FAKE_GH);
    write_executable(&fake_bin.join("curl"), FAKE_CURL);
    write_executable(&fake_bin.join("date"), FAKE_DATE);
    let marker = root.path().join("unexpected-cargo");
    write_executable(&fake_bin.join("cargo"), SENTINEL_COMMAND);

    let started = Instant::now();
    let output = Command::new("bash")
        .arg(&copied_checker)
        .env_remove("OKP_PROJECT_HEALTH_BIN")
        .env("OKP_REAL_HEALTH_BIN", evaluator_path())
        .env("OKP_TEST_SENTINEL", &marker)
        .env("OKP_STUB_FAIL", "none")
        .env(
            "OKP_STUB_CANDIDATE_FEED",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/project_health/fresh-accepted.json"),
        )
        .env(
            "OKP_STUB_WINDOWS_CANDIDATE_MANIFEST",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/project_health/windows-candidate-manifest.json"),
        )
        .env(
            "OKP_STUB_WINDOWS_CANDIDATE_FEED",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/project_health/windows-candidate-feed.json"),
        )
        .env("PATH", path_with(&fake_bin))
        .output()
        .expect("bounded live collector should run");
    let elapsed = started.elapsed();

    assert!(
        output.status.success(),
        "bounded live collector failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<ProjectHealthOutcome>(&output.stdout)
        .expect("bounded live collector should emit outcome JSON");
    assert!(!marker.exists(), "bounded live path invoked Cargo");
    // The marker above proves that no build ran. What is left is dozens of short
    // stub processes: about a second on an idle host, but 15.8 s was seen on a
    // loaded CI runner, so the bound only has to catch a collector that waits.
    assert!(
        elapsed < Duration::from_secs(120),
        "bounded live collector took {elapsed:?}"
    );
}

#[test]
fn repeated_live_ticks_reclaim_their_snapshot_directories() {
    let scratch = unique_temp_dir("okp-project-health-scratch");

    for (tick, (scenario, expected_code)) in [("none", 0), ("candidate-failures", 1), ("none", 0)]
        .into_iter()
        .enumerate()
    {
        let output = run_live_with_tmpdir(scenario, Some(scratch.path()));
        assert_eq!(
            output.status.code(),
            Some(expected_code),
            "tick {} returned the wrong status: {}",
            tick + 1,
            String::from_utf8_lossy(&output.stderr)
        );

        let leftovers = fs::read_dir(scratch.path())
            .expect("scratch directory should be readable")
            .map(|entry| entry.expect("scratch entry should be readable").file_name())
            .collect::<Vec<_>>();
        assert!(
            leftovers.is_empty(),
            "tick {} abandoned scratch entries: {leftovers:?}",
            tick + 1
        );
    }
}

#[test]
fn terminating_live_collector_stops_the_evaluator_and_reclaims_scratch() {
    let root = unique_temp_dir("okp-project-health-termination");
    let fake_bin = root.path().join("bin");
    let scratch = root.path().join("scratch");
    fs::create_dir_all(&fake_bin).expect("fake bin should be created");
    fs::create_dir_all(&scratch).expect("scratch directory should be created");
    write_executable(&fake_bin.join("gh"), FAKE_GH);
    write_executable(&fake_bin.join("curl"), FAKE_CURL);
    write_executable(&fake_bin.join("date"), FAKE_DATE);

    let evaluator = root.path().join("signal-aware-evaluator");
    let evaluator_pid = root.path().join("evaluator.pid");
    let evaluator_ready = root.path().join("evaluator.ready");
    let evaluator_signal = root.path().join("evaluator.signal");
    let collector_stderr = root.path().join("collector.stderr");
    write_executable(&evaluator, SIGNAL_AWARE_EVALUATOR);

    let stderr_file =
        fs::File::create(&collector_stderr).expect("collector stderr capture should be created");
    let mut child = Command::new("bash");
    child
        .arg(checker_path())
        .env("OKP_PROJECT_HEALTH_BIN", &evaluator)
        .env("OKP_TEST_EVALUATOR_PID", &evaluator_pid)
        .env("OKP_TEST_EVALUATOR_READY", &evaluator_ready)
        .env("OKP_TEST_EVALUATOR_SIGNAL", &evaluator_signal)
        .env("OKP_STUB_FAIL", "none")
        .env(
            "OKP_STUB_CANDIDATE_FEED",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/project_health/fresh-accepted.json"),
        )
        .env(
            "OKP_STUB_WINDOWS_CANDIDATE_MANIFEST",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/project_health/windows-candidate-manifest.json"),
        )
        .env(
            "OKP_STUB_WINDOWS_CANDIDATE_FEED",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/project_health/windows-candidate-feed.json"),
        )
        .env("TMPDIR", &scratch)
        .env("PATH", path_with(&fake_bin))
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file));
    let mut child = child.spawn().expect("live collector should start");

    wait_for_fixture_file(
        &evaluator_ready,
        &mut child,
        &collector_stderr,
        Duration::from_secs(30),
    );
    let evaluator_pid_value = fs::read_to_string(&evaluator_pid)
        .expect("evaluator PID should be recorded")
        .trim()
        .to_owned();
    let signal_status = Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .expect("collector should receive SIGTERM");
    assert!(signal_status.success(), "failed to signal collector");

    let checker_status = wait_for_child_exit(&mut child, Duration::from_secs(20));
    let evaluator_was_signaled = evaluator_signal.exists();
    let evaluator_is_alive = process_is_alive(&evaluator_pid_value);
    if evaluator_is_alive {
        let _ = Command::new("kill")
            .arg("-KILL")
            .arg(&evaluator_pid_value)
            .status();
    }

    assert_eq!(checker_status.code(), Some(143));
    assert!(
        evaluator_was_signaled,
        "collector termination was not forwarded to evaluator {evaluator_pid_value}"
    );
    assert!(
        !evaluator_is_alive,
        "evaluator {evaluator_pid_value} survived collector termination"
    );
    let leftovers = fs::read_dir(&scratch)
        .expect("scratch directory should be readable")
        .map(|entry| entry.expect("scratch entry should be readable").file_name())
        .collect::<Vec<_>>();
    assert!(
        leftovers.is_empty(),
        "terminated collector abandoned scratch entries: {leftovers:?}"
    );
}

fn run_live(failure: &str) -> Output {
    run_live_with_tmpdir(failure, None)
}

fn run_live_with_gh_log(failure: &str) -> (Output, String) {
    run_live_fixture(failure, None)
}

fn run_live_with_tmpdir(failure: &str, tmpdir: Option<&Path>) -> Output {
    run_live_fixture(failure, tmpdir).0
}

fn run_live_fixture(failure: &str, tmpdir: Option<&Path>) -> (Output, String) {
    let root = unique_temp_dir(&format!("okp-project-health-{failure}"));
    let fake_bin = root.path().join("bin");
    let gh_log = root.path().join("gh.log");
    fs::create_dir_all(&fake_bin).expect("fake bin should be created");
    write_executable(&fake_bin.join("gh"), FAKE_GH);
    write_executable(&fake_bin.join("curl"), FAKE_CURL);
    write_executable(&fake_bin.join("date"), FAKE_DATE);
    let mut command = Command::new("bash");
    command
        .arg(checker_path())
        .env("OKP_PROJECT_HEALTH_BIN", evaluator_path())
        .env("OKP_STUB_FAIL", failure)
        .env("OKP_STUB_GH_LOG", &gh_log)
        .env(
            "OKP_STUB_CANDIDATE_FEED",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/project_health/fresh-accepted.json"),
        )
        .env(
            "OKP_STUB_WINDOWS_CANDIDATE_MANIFEST",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/project_health/windows-candidate-manifest.json"),
        )
        .env(
            "OKP_STUB_WINDOWS_CANDIDATE_FEED",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/project_health/windows-candidate-feed.json"),
        )
        .env("PATH", path_with(&fake_bin));
    if let Some(tmpdir) = tmpdir {
        command.env("TMPDIR", tmpdir);
    }
    let output = command.output().expect("collector fixture should run");
    let gh_log = fs::read_to_string(gh_log).expect("gh fixture log should be readable");
    (output, gh_log)
}

fn checker_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join("scripts/check-project-outcome.sh")
}

fn evaluator_path() -> PathBuf {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_okp-candidate") {
        return path.into();
    }

    let test_executable = std::env::current_exe().expect("current test executable path");
    let profile_directory = test_executable
        .parent()
        .and_then(Path::parent)
        .expect("integration test executable should live under target profile/deps");
    let evaluator =
        profile_directory.join(format!("okp-candidate{}", std::env::consts::EXE_SUFFIX));
    assert!(
        evaluator.is_file(),
        "Cargo did not expose or build the okp-candidate test binary at {}",
        evaluator.display()
    );
    evaluator
}

fn path_with(directory: &Path) -> String {
    format!(
        "{}:{}",
        directory.display(),
        std::env::var("PATH").expect("PATH should be set")
    )
}

fn wait_for_fixture_file(path: &Path, child: &mut Child, stderr_path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !path.exists() {
        if let Some(status) = child
            .try_wait()
            .expect("collector status should be readable")
        {
            let stderr = fs::read_to_string(stderr_path).unwrap_or_default();
            panic!("collector exited before evaluator became ready: {status}\nstderr:\n{stderr}");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let stderr = fs::read_to_string(stderr_path).unwrap_or_default();
            panic!(
                "timed out after {}s waiting for evaluator readiness\nstderr:\n{stderr}",
                timeout.as_secs()
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_child_exit(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child
            .try_wait()
            .expect("collector status should be readable")
        {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return child.wait().expect("timed-out collector should be reaped");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn process_is_alive(pid: &str) -> bool {
    Command::new("kill")
        .arg("-0")
        .arg(pid)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn write_executable(path: &Path, contents: &str) {
    fs::write(path, contents).expect("fake executable should be written");
    let mut permissions = fs::metadata(path)
        .expect("fake executable metadata should be readable")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("fake executable should be executable");
}

const SENTINEL_COMMAND: &str = r#"#!/usr/bin/env bash
printf '%s\n' "$0" >"$OKP_TEST_SENTINEL"
exit 99
"#;

const PREBUILT_EVALUATOR_WRAPPER: &str = r#"#!/usr/bin/env bash
exec "$OKP_REAL_HEALTH_BIN" "$@"
"#;

const SIGNAL_AWARE_EVALUATOR: &str = r#"#!/usr/bin/env bash
set -uo pipefail
blocker_pid=""
terminate() {
  printf 'TERM\n' >"$OKP_TEST_EVALUATOR_SIGNAL"
  if [[ -n "$blocker_pid" ]]; then
    kill "$blocker_pid" 2>/dev/null || true
    wait "$blocker_pid" 2>/dev/null || true
  fi
  exit 143
}
trap terminate TERM
tail -f /dev/null &
blocker_pid=$!
printf '%s\n' "$$" >"${OKP_TEST_EVALUATOR_PID}.tmp"
mv "${OKP_TEST_EVALUATOR_PID}.tmp" "$OKP_TEST_EVALUATOR_PID"
: >"$OKP_TEST_EVALUATOR_READY"
wait "$blocker_pid"
"#;

const FAKE_DATE: &str = r#"#!/usr/bin/env bash
printf '1784340047\n'
"#;

const FAKE_CURL: &str = r#"#!/usr/bin/env bash
set -euo pipefail
url="${!#}"
if [[ "$url" == *releases.win.json ]]; then
  [[ "$OKP_STUB_FAIL" != windows ]] || exit 22
  printf '%s\n' '{"Assets":[{"PackageId":"OkPlayer","Version":"0.10.14","Type":"Full","FileName":"https://example.invalid/OkPlayer-full.nupkg","SHA256":"B6C45F3FDAD98FF02958A77C30DE0EFE2260AF518C392A01699F1397E9C70E80","Size":200597245}]}'
elif [[ "$url" == *candidate.windows.json ]]; then
  [[ "$OKP_STUB_FAIL" != windows-candidate-manifest ]] || exit 22
  cat "$OKP_STUB_WINDOWS_CANDIDATE_MANIFEST"
elif [[ "$url" == *releases.win-candidate.json ]]; then
  [[ "$OKP_STUB_FAIL" != windows-candidate-feed ]] || exit 22
  cat "$OKP_STUB_WINDOWS_CANDIDATE_FEED"
elif [[ "$url" == *candidate.linux.json ]]; then
  [[ "$OKP_STUB_FAIL" != candidate ]] || exit 22
  cat "$OKP_STUB_CANDIDATE_FEED"
else
  exit 64
fi
"#;

const FAKE_GH: &str = r#"#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${OKP_STUB_GH_LOG:-}" ]]; then
  printf '%s\n' "$*" >>"$OKP_STUB_GH_LOG"
fi
if [[ "${1:-}" == run && "${2:-}" == list ]]; then
  arguments=" $* "
  completed_only=false
  [[ "$arguments" != *" --status completed "* ]] || completed_only=true
  success_only=false
  [[ "$arguments" != *" --status success "* ]] || success_only=true
  workflow=""
  event=""
  while (( $# > 0 )); do
    if [[ "$1" == --workflow ]]; then workflow="$2"; fi
    if [[ "$1" == --event ]]; then event="$2"; fi
    shift
  done
  main_sha="d5d531a58c830a01a7e25615e850593e9ff4493f"
  if [[ "$OKP_STUB_FAIL" == schedule-stale \
      || "$OKP_STUB_FAIL" == candidate-active \
      || "$OKP_STUB_FAIL" == candidate-green-nondelivery ]]; then
    main_sha="1111111111111111111111111111111111111111"
  fi
    if [[ "$workflow" == "Linux Candidate" ]]; then
      completed_at="2026-07-18T01:55:47Z"
      if [[ "$OKP_STUB_FAIL" == schedule-stale || "$OKP_STUB_FAIL" == candidate-active ]]; then
        completed_at="2026-07-17T23:00:47Z"
      fi
    if [[ "$OKP_STUB_FAIL" == candidate-failures && "$success_only" == true ]]; then
      printf '%s\n' '[]'
    elif [[ "$OKP_STUB_FAIL" == candidate-failures ]]; then
      printf '%s\n' '[
        {"databaseId":106,"headSha":"d5d531a58c830a01a7e25615e850593e9ff4493f","event":"schedule","status":"completed","conclusion":"failure","updatedAt":"2026-07-18T01:55:47Z","url":"https://example.invalid/run/106"},
        {"databaseId":105,"conclusion":"failure"},
        {"databaseId":104,"conclusion":"failure"},
        {"databaseId":103,"conclusion":"failure"},
        {"databaseId":102,"conclusion":"failure"},
        {"databaseId":101,"conclusion":"failure"},
        {"databaseId":100,"conclusion":"success"}
      ]'
    elif [[ "$OKP_STUB_FAIL" == candidate-active && "$success_only" == true ]]; then
      printf '%s\n' '[
        {"headSha":"9999999999999999999999999999999999999999","event":"workflow_dispatch","status":"completed","conclusion":"success","createdAt":"2026-07-17T23:00:47Z","updatedAt":"2026-07-18T00:00:47Z","url":"https://example.invalid/run/prior-green"}
      ]'
    elif [[ "$OKP_STUB_FAIL" == candidate-active && "$completed_only" == false ]]; then
      printf '%s\n' '[
        {"headSha":"1111111111111111111111111111111111111111","event":"workflow_dispatch","status":"in_progress","createdAt":"2026-07-18T02:00:40Z","url":"https://example.invalid/run/active-candidate"},
        {"headSha":"1111111111111111111111111111111111111111","event":"schedule","status":"completed","createdAt":"2026-07-18T01:00:47Z","url":"https://example.invalid/run/candidate"}
      ]'
    elif [[ "$OKP_STUB_FAIL" == candidate-green-nondelivery && "$success_only" == true ]]; then
      printf '%s\n' '[
        {"databaseId":402,"headSha":"4444444444444444444444444444444444444444","event":"schedule","status":"completed","conclusion":"success","createdAt":"2026-07-18T01:35:47Z","updatedAt":"2026-07-18T01:55:47Z","url":"https://example.invalid/run/second-green"},
        {"databaseId":401,"headSha":"3333333333333333333333333333333333333333","event":"workflow_dispatch","status":"completed","conclusion":"success","createdAt":"2026-07-18T01:31:47Z","updatedAt":"2026-07-18T01:50:47Z","url":"https://example.invalid/run/first-green"}
      ]'
    elif [[ "$OKP_STUB_FAIL" == candidate-green-nondelivery && "$completed_only" == false ]]; then
      printf '['
      for id in $(seq 1 100); do
        (( id == 1 )) || printf ','
        printf '{"databaseId":%s,"headSha":"9999999999999999999999999999999999999999","event":"workflow_dispatch","status":"in_progress","conclusion":"","createdAt":"2026-07-18T02:00:%02dZ","updatedAt":"2026-07-18T02:00:%02dZ"}' "$((500 + id))" "$((id % 60))" "$((id % 60))"
      done
      printf ']\n'
    else
      printf '[{"databaseId":100,"headSha":"%s","event":"schedule","status":"completed","conclusion":"success","createdAt":"%s","updatedAt":"%s","url":"https://example.invalid/run/candidate"}]\n' "$main_sha" "$completed_at" "$completed_at"
    fi
  elif [[ "$workflow" == "Windows Candidate" ]]; then
    if [[ "$OKP_STUB_FAIL" == windows-candidate-failures ]]; then
      if [[ "$event" == push ]]; then
        printf '%s\n' '[
          {"databaseId":203,"headSha":"d5d531a58c830a01a7e25615e850593e9ff4493f","event":"push","status":"completed","conclusion":"failure","createdAt":"2026-07-18T01:55:47Z","updatedAt":"2026-07-18T01:56:47Z","url":"https://example.invalid/run/203"},
          {"databaseId":200,"event":"push","conclusion":"success","createdAt":"2026-07-18T01:40:47Z","updatedAt":"2026-07-18T01:59:47Z"}
        ]'
      elif [[ "$event" == schedule ]]; then
        printf '%s\n' '[
          {"databaseId":202,"event":"schedule","conclusion":"failure","createdAt":"2026-07-18T01:50:47Z","updatedAt":"2026-07-18T01:57:47Z"},
          {"databaseId":201,"event":"schedule","conclusion":"failure","createdAt":"2026-07-18T01:45:47Z","updatedAt":"2026-07-18T01:58:47Z"}
        ]'
      else
        printf '['
        for id in $(seq 1 100); do
          (( id == 1 )) || printf ','
          printf '{"databaseId":%s,"event":"workflow_dispatch","status":"completed","conclusion":"success","updatedAt":"2026-07-18T01:59:%02dZ"}' "$((300 + id))" "$((id % 60))"
        done
        printf ']\n'
      fi
    else
      if [[ "$event" == push ]]; then
        printf '%s\n' '[]'
      else
        printf '[{"databaseId":200,"headSha":"%s","event":"schedule","status":"completed","conclusion":"success","createdAt":"2026-07-18T01:55:47Z","updatedAt":"2026-07-18T01:55:47Z","url":"https://example.invalid/run/windows-candidate"}]\n' "$main_sha"
      fi
    fi
  else
    if [[ "$OKP_STUB_FAIL" == source-ci-empty ]]; then
      printf '%s\n' '[]'
      exit 0
    fi
    workflow_sha="$main_sha"
    status="completed"
    conclusion="success"
    created_at="2026-07-18T00:30:02Z"
    if [[ "$OKP_STUB_FAIL" == source-ci-settling ]]; then
      if [[ "$workflow" == CI ]]; then
        status="in_progress"
        conclusion=""
        created_at="2026-07-18T01:59:47Z"
      else
        workflow_sha="1111111111111111111111111111111111111111"
      fi
    elif [[ "$OKP_STUB_FAIL" == source-ci-event-missing ]]; then
      status="in_progress"
      conclusion=""
      created_at="2026-07-18T01:59:47Z"
    elif [[ "$OKP_STUB_FAIL" == source-ci-overdue ]]; then
      status="in_progress"
      conclusion=""
    elif [[ "$OKP_STUB_FAIL" == source-ci-failed && "$workflow" == CI ]]; then
      conclusion="failure"
    fi
    printf '[{"workflowName":"%s","headSha":"%s","event":"push","status":"%s","conclusion":"%s","createdAt":"%s","url":"https://example.invalid/run"}]\n' \
      "$workflow" "$workflow_sha" "$status" "$conclusion" "$created_at"
  fi
  exit 0
fi
if [[ "${1:-}" == run && "${2:-}" == view ]]; then
  if [[ "$OKP_STUB_FAIL" == candidate-failures ]]; then
    printf '%s\n' 'candidate build 0.11.0-beta.0.106 failed at gate bundled-mpv'
    exit 0
  fi
  if [[ "$OKP_STUB_FAIL" == windows-candidate-failures ]]; then
    printf '%s\n' '{"jobs":[{"name":"Build, verify, and promote rolling candidate","steps":[{"name":"Build C# solution","conclusion":"success"},{"name":"Run core unit tests","conclusion":"failure"}]}]}'
    exit 0
  fi
  exit 64
fi
[[ "${1:-}" == api ]] || exit 64
shift
if [[ "${1:-}" == --cache ]]; then shift 2; fi
endpoint="${1:-}"
case "$endpoint" in
  repos/*/actions/workflows/release-linux-candidate.yml)
    state="active"
    [[ "$OKP_STUB_FAIL" != workflow-disabled ]] || state="disabled_manually"
    printf '{"state":"%s"}\n' "$state"
    ;;
  repos/*/actions/workflows/release-windows-candidate.yml)
    printf '%s\n' '{"state":"active"}'
    ;;
  repos/*/commits/main)
    main_sha="d5d531a58c830a01a7e25615e850593e9ff4493f"
    if [[ "$OKP_STUB_FAIL" == schedule-stale \
        || "$OKP_STUB_FAIL" == candidate-active \
        || "$OKP_STUB_FAIL" == candidate-green-nondelivery ]]; then
      main_sha="1111111111111111111111111111111111111111"
    fi
    main_committed_at="2026-07-18T00:30:00Z"
    printf '{"sha":"%s","commit":{"committer":{"date":"%s"}}}\n' "$main_sha" "$main_committed_at"
    ;;
  repos/*/events\?per_page=100)
    if [[ "$OKP_STUB_FAIL" == source-ci-event-missing ]]; then
      printf '%s\n' '[]'
    else
      main_sha="d5d531a58c830a01a7e25615e850593e9ff4493f"
      if [[ "$OKP_STUB_FAIL" == schedule-stale \
          || "$OKP_STUB_FAIL" == candidate-active \
          || "$OKP_STUB_FAIL" == candidate-green-nondelivery ]]; then
        main_sha="1111111111111111111111111111111111111111"
      fi
      observed_at="2026-07-18T00:30:02Z"
      if [[ "$OKP_STUB_FAIL" == source-ci-settling \
          || "$OKP_STUB_FAIL" == source-ci-empty \
          || "$OKP_STUB_FAIL" == source-ci-failed ]]; then
        observed_at="2026-07-18T01:59:47Z"
      fi
      printf '[{"type":"PushEvent","created_at":"%s","payload":{"ref":"refs/heads/main","head":"%s"}}]\n' \
        "$observed_at" "$main_sha"
    fi
    ;;
  repos/*/commits/d5d531a58c830a01a7e25615e850593e9ff4493f)
    printf '%s\n' '{"commit":{"committer":{"date":"2026-07-18T00:30:00Z"}}}'
    ;;
  repos/*/compare/*)
    printf '%s\n' '{"status":"ahead","merge_base_commit":{"sha":"d5d531a58c830a01a7e25615e850593e9ff4493f"},"commits":[{"sha":"2222222222222222222222222222222222222222","commit":{"committer":{"date":"2026-07-18T01:30:47Z"}}}]}'
    ;;
  repos/*/releases*)
    [[ "$OKP_STUB_FAIL" != stable ]] || exit 1
    printf '%s\n' '[{"tag_name":"linux-v0.1.0-linux-alpha.112","draft":false,"published_at":"2026-07-17T00:00:00Z"}]'
    ;;
  *)
    exit 64
    ;;
esac
"#;
