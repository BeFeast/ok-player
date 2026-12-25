#!/usr/bin/env python3
"""Plan, execute, and aggregate sharded macOS 2x verification runs."""
import argparse
from dataclasses import asdict, dataclass
from datetime import datetime, timezone
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
import uuid
import zipfile

ROOT = Path(__file__).resolve().parent.parent
# The scenarios are cut into parts that the Macs of a run claim one after another. A part is
# about four minutes, so that no step takes longer than five and no Mac is left alone with a
# long part at the end. A part costs 6 seconds for its claim and its upload.
DEFAULT_SHARD_COUNT = 20
DEFAULT_TASK_SECONDS = 25.0
ESTIMATED_TASK_SECONDS = {
    # Not in the hosted suite: these run only on request.
    "playback-cadence": 75.0,
}
SINGLE_REF_PREFIX = "mac-ci/verify/"
# A single-scenario ref may ask for back-to-back repeats on the same build
# (mac-ci/verify/<scenario>/repeat-5/<tag>) to prove a flaky scenario stable.
MAX_SINGLE_REPEATS = 10

# Seconds of each task on GitHub-hosted macos-26: the median of runs 51570068069, 51586338551
# and 51612736689 of 2026-12-24, 155 tasks and 78 minutes together.
MEASURED_TASK_SECONDS = {
    "updates-status": 114.9,
    "karaoke-live-progress-negative": 87.9,
    "karaoke-stems": 83.9,
    "karaoke-history-negative": 80.7,
    "unified-jellyfin-tools": 80.0,
    "karaoke-vocal-blend": 77.2,
    "karaoke-vocal-blend-negative": 75.3,
    "karaoke-stems-negative": 73.9,
    "karaoke-live-progress": 69.2,
    "osc-status": 67.7,
    "background-launch": 66.6,
    "unified-series": 66.3,
    "osc-status-negative": 65.3,
    "subtitle-lift-negative": 61.7,
    "lyrics-lookup-negative": 60.9,
    "karaoke-history": 60.8,
    "lyrics-lookup": 59.5,
    "jellyfin-history": 59.4,
    "queue-modes-m3u": 56.4,
    "unified-libraries": 56.2,
    "queue-modes-m3u-negative": 55.8,
    "subtitle-lift": 55.1,
    "updates-status-negative": 54.9,
    "subtitle-switcher-negative": 52.9,
    "subtitle-switcher": 52.7,
    "osc-idle-and-pins": 52.1,
    "open-direct-url-negative": 50.8,
    "integration-replay-cache": 50.7,
    "karaoke-service-settings-negative": 50.7,
    "capture-export-clip": 50.6,
    "capture-export-clip-negative": 50.5,
    "welcome-resume-shelf-negative": 50.4,
    "integration-replay-cache-negative": 50.3,
    "settings-integration-negative": 50.1,
    "settings-subtitles-negative": 48.7,
    "osc-idle-and-pins-negative": 48.1,
    "unified-copies": 48.1,
    "osc-seek-and-ab-negative": 48.0,
    "save-online-video": 47.9,
    "open-youtube": 47.4,
    "osc-seek-and-ab": 47.4,
    "queue-single-negative": 47.3,
    "save-online-video-negative": 47.0,
    "chapter-thumbnails": 46.1,
    "open-youtube-negative": 46.1,
    "chapter-thumbnails-negative": 45.9,
    "queue-single": 45.5,
    "settings-updates-route-negative": 45.5,
    "open-direct-url": 44.6,
    "settings-updates-route": 44.2,
    "settings-integration": 42.7,
    "feedback-dialog": 41.9,
    "history-page-negative": 41.7,
    "karaoke-service-settings": 41.6,
    "command-companion-space-negative": 39.4,
    "audio-switcher-negative": 35.8,
    "audio-switcher": 35.5,
    "welcome-return": 32.6,
    "osc-volume-reset-negative": 32.1,
    "welcome-return-negative": 32.0,
    "system-repeat-shuffle-negative": 30.0,
    "welcome-resume-shelf": 28.9,
    "compact-music": 28.6,
    "settings-shortcuts": 28.2,
    "unified-folders": 28.2,
    "subtitle-extended-negative": 27.6,
    "compact-music-negative": 26.7,
    "subtitle-extended": 25.4,
    "command-keyboard": 24.6,
    "settings-subtitles": 23.1,
    "unified-history": 23.1,
    "settings-shortcuts-negative": 22.5,
    "settings-advanced": 22.2,
    "system-media-controls-negative": 21.9,
    "bookmarks-negative": 21.5,
    "history-page": 21.2,
    "settings-advanced-negative": 21.2,
    "window-chrome": 21.1,
    "queue-show": 20.8,
    "command-keyboard-negative": 20.5,
    "compact-mini-floor-negative": 20.4,
    "queue-show-negative": 20.2,
    "compact-mini-floor": 19.8,
    "window-chrome-negative": 19.6,
    "unified-shelf": 19.0,
    "settings-audio-negative": 18.8,
    "bookmarks": 18.7,
    "settings-shell-appearance": 18.7,
    "ok-player-links-negative": 18.4,
    "remote-control-settings-negative": 18.1,
    "osc-volume-speed-negative": 17.2,
    "settings-shell-appearance-negative": 17.1,
    "unified-queue": 17.1,
    "context-idle-and-playback": 17.0,
    "context-idle-and-playback-negative": 17.0,
    "settings-video-negative": 16.5,
    "media-information-negative": 16.3,
    "osc-volume-speed": 15.9,
    "lyrics-sidecar-negative": 15.6,
    "osc-layout-negative": 15.6,
    "chapters-panel-negative": 15.1,
    "osc-layout": 15.1,
    "command-companion-space": 15.0,
    "lyrics-sidecar": 15.0,
    "queue-clear-negative": 14.8,
    "window-float": 14.8,
    "history-privacy-retention-negative": 14.7,
    "chapters-panel": 14.6,
    "window-drag-negative": 14.0,
    "settings-playback": 13.9,
    "window-drag": 13.8,
    "open-files-folders": 13.7,
    "about-identity-negative": 13.6,
    "osc-volume-reset": 13.5,
    "settings-video": 13.5,
    "window-float-negative": 13.3,
    "open-files-folders-negative": 12.8,
    "unified-finder": 12.8,
    "window-fullscreen": 12.6,
    "about-identity": 12.4,
    "history-privacy-retention": 11.9,
    "media-information": 11.6,
    "window-fullscreen-negative": 11.5,
    "queue-edit-negative": 11.4,
    "about-geometry-negative": 11.1,
    "about-first-activation": 10.7,
    "open-drag-drop": 10.6,
    "remote-control-settings": 10.6,
    "chapters-interval-markers-negative": 10.5,
    "welcome-private-and-drop-negative": 10.5,
    "compact-mini-negative": 10.3,
    "queue-edit": 10.3,
    "window-fit": 9.9,
    "about-first-activation-negative": 9.8,
    "settings-audio": 9.7,
    "settings-playback-negative": 9.7,
    "open-drag-drop-negative": 9.3,
    "compact-mini": 9.2,
    "about-geometry": 8.6,
    "integration-browser-and-companion-negative": 8.5,
    "capture-clean-and-subtitled-negative": 8.2,
    "capture-clean-and-subtitled": 7.8,
    "integration-browser-and-companion": 7.8,
    "queue-clear": 7.7,
    "chapters-interval-markers": 7.2,
    "window-fit-negative": 7.1,
    "welcome-first-run": 6.8,
    "history-remove-trash-clear-negative": 6.7,
    "welcome-first-run-negative": 6.7,
    "ok-player-links": 6.5,
    "system-repeat-shuffle": 5.9,
    "tagged-sidecars": 5.8,
    "welcome-private-and-drop": 5.7,
    "history-remove-trash-clear": 5.6,
    "system-media-controls": 5.1,
}


@dataclass(frozen=True)
class VerifyTask:
    task_id: str
    scenario: str
    negative_control: bool
    output_name: str
    expected_exit: int
    estimated_seconds: float
    repeats: int = 1


def load_local_verifier(root=ROOT):
    path = Path(root) / "scripts" / "verify-macos-local.py"
    spec = importlib.util.spec_from_file_location("okp_verify_macos_local", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def discover_tasks(root=ROOT, durations=None):
    """Discover every positive scenario and every negative control from the repository."""
    root = Path(root)
    weights = {**ESTIMATED_TASK_SECONDS, **MEASURED_TASK_SECONDS} if durations is None else durations
    # A scenario marked "hosted_suite": false runs only on request (verify-macos-hosted.py):
    # playback-cadence measures presentation timing, which a hosted VM cannot hold.
    scenarios = sorted(path.stem for path in (root / "macos" / "verification").glob("*.json")
                       if json.loads(path.read_text()).get("hosted_suite", True))
    if not scenarios:
        raise ValueError(f"No verification scenarios found under {root / 'macos' / 'verification'}")
    verifier = load_local_verifier(root)
    controls = dict(verifier.CONTROLS)
    updates_id = verifier.UPDATES

    orphans = sorted(set(controls) - set(scenarios))
    if orphans:
        raise ValueError(f"CONTROLS names scenario(s) with no verification JSON: {', '.join(orphans)}")

    tasks = []
    for scenario in scenarios:
        tasks.append(VerifyTask(
            task_id=scenario,
            scenario=scenario,
            negative_control=False,
            output_name=scenario,
            expected_exit=0,
            estimated_seconds=float(weights.get(scenario, DEFAULT_TASK_SECONDS)),
        ))
    for scenario in sorted(controls):
        task_id = f"{scenario}-negative"
        tasks.append(VerifyTask(
            task_id=task_id,
            scenario=scenario,
            negative_control=True,
            output_name=task_id,
            expected_exit=0 if scenario == updates_id else 1,
            estimated_seconds=float(weights.get(task_id, DEFAULT_TASK_SECONDS)),
        ))
    return tasks


def parse_single_ref(ref_name, durations=None):
    """Parse a single-scenario hosted verification branch ref (mac-ci/verify/<scenario>/...)."""
    if not ref_name or not ref_name.startswith(SINGLE_REF_PREFIX):
        return None
    # The bridge ends the branch name with the commit of main the build stands on.
    requested = re.sub(r"-from-[0-9a-f]{40}$", "", ref_name.removeprefix(SINGLE_REF_PREFIX))
    scenario, _, suffix = requested.partition("/")
    if not scenario:
        raise ValueError(f"Malformed single-scenario verify ref: {ref_name!r}")
    negative = suffix.startswith("negative-")
    repeats = 1
    for segment in suffix.split("/"):
        if segment.startswith("repeat-"):
            count = segment.removeprefix("repeat-")
            if not count.isdigit() or not 1 <= int(count) <= MAX_SINGLE_REPEATS:
                raise ValueError(f"Single-scenario repeat must be 1..{MAX_SINGLE_REPEATS}: {ref_name!r}")
            repeats = int(count)
    task_id = f"{scenario}-negative" if negative else scenario
    weights = {**ESTIMATED_TASK_SECONDS, **MEASURED_TASK_SECONDS} if durations is None else durations
    return VerifyTask(
        task_id=task_id,
        scenario=scenario,
        negative_control=negative,
        output_name="",
        expected_exit=0,
        estimated_seconds=float(weights.get(task_id, DEFAULT_TASK_SECONDS)) * repeats,
        repeats=repeats,
    )


def validate_shard_plan(expected_tasks, shards):
    """Fail if any scenario or negative control is dropped, duplicated, or unexpected."""
    if not shards:
        raise ValueError("Shard plan must contain at least one shard")
    expected_ids = [task.task_id for task in expected_tasks]
    if len(set(expected_ids)) != len(expected_ids):
        raise ValueError("Duplicate task IDs in expected task list")

    seen = {}
    duplicates = []
    for shard_index, shard_tasks in enumerate(shards, start=1):
        for task in shard_tasks:
            if task.task_id in seen:
                duplicates.append(f"{task.task_id} (shards {seen[task.task_id]} and {shard_index})")
            else:
                seen[task.task_id] = shard_index

    expected_set = set(expected_ids)
    seen_set = set(seen)
    missing = sorted(expected_set - seen_set)
    unexpected = sorted(seen_set - expected_set)

    problems = []
    if missing:
        problems.append(f"dropped task(s): {', '.join(missing)}")
    if duplicates:
        problems.append(f"duplicated task(s): {', '.join(duplicates)}")
    if unexpected:
        problems.append(f"unexpected task(s): {', '.join(unexpected)}")
    if len(expected_tasks) >= len(shards) and any(not shard for shard in shards):
        empty = [str(i) for i, shard in enumerate(shards, start=1) if not shard]
        problems.append(f"empty shard(s): {', '.join(empty)}")
    if problems:
        raise ValueError("Invalid shard plan: " + "; ".join(problems))


def plan_shards(tasks, shard_count):
    """Deterministically balance tasks across shards using Longest Processing Time first (LPT)."""
    if shard_count < 1:
        raise ValueError("shard_count must be at least 1")
    ordered = sorted(tasks, key=lambda task: (-task.estimated_seconds, task.task_id))
    shards = [[] for _ in range(shard_count)]
    totals = [0.0] * shard_count
    for task in ordered:
        index = min(range(shard_count), key=lambda i: (totals[i], len(shards[i]), i))
        shards[index].append(task)
        totals[index] += task.estimated_seconds
    shards = [sorted(bucket, key=lambda task: (-task.estimated_seconds, task.task_id)) for bucket in shards]
    validate_shard_plan(tasks, shards)
    return shards


def write_github_output(path, values):
    with Path(path).open("a", encoding="utf-8") as handle:
        for key, value in values.items():
            handle.write(f"{key}={value}\n")


def cmd_plan(args):
    run_smoke = str(args.run_smoke).lower() == "true"
    single = parse_single_ref(args.ref_name)
    if not run_smoke:
        plan_info = {
            "run_verify": False,
            "mode": "skip",
            "shard_count": 0,
            "matrix": {"include": []},
            "shards": [],
        }
    elif single is not None:
        plan_info = {
            "run_verify": True,
            "mode": "single",
            "shard_count": 1,
            "matrix": {"include": [{"shard": 1, "total": 1}]},
            "shards": [{
                "shard": 1,
                "estimated_seconds": round(single.estimated_seconds, 1),
                "tasks": [asdict(single)],
            }],
        }
    else:
        tasks = discover_tasks(args.root)
        shard_count = min(args.shards, len(tasks))
        shards = plan_shards(tasks, shard_count)
        plan_info = {
            "run_verify": True,
            "mode": "matrix",
            "shard_count": shard_count,
            "matrix": {"include": [{"shard": i, "total": shard_count} for i in range(1, shard_count + 1)]},
            "shards": [
                {
                    "shard": i,
                    "task_count": len(bucket),
                    "estimated_seconds": round(sum(task.estimated_seconds for task in bucket), 1),
                    "tasks": [asdict(task) for task in bucket],
                }
                for i, bucket in enumerate(shards, start=1)
            ],
        }

    if args.github_output:
        write_github_output(args.github_output, {
            "run_verify": "true" if plan_info["run_verify"] else "false",
            "mode": plan_info["mode"],
            "shard_count": str(plan_info["shard_count"]),
            "matrix": json.dumps(plan_info["matrix"], separators=(",", ":")),
        })

    if args.json:
        print(json.dumps(plan_info, indent=2))
    else:
        print(f"Verification mode: {plan_info['mode']} (shards={plan_info['shard_count']})")
        for entry in plan_info["shards"]:
            names = ", ".join(item["task_id"] for item in entry["tasks"])
            print(f"  shard {entry['shard']}: {len(entry['tasks'])} task(s), "
                  f"est {entry['estimated_seconds']:.1f}s -> {names}")
    return 0


def end_group(process):
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass  # it ended by itself


def run_verifier_task(verifier_cmd, task, source_sha, archive, task_output, seconds=None):
    argv = [
        str(verifier_cmd),
        task.scenario,
        "--source-sha", source_sha,
        "--zip", str(archive),
        "--output", str(task_output),
    ]
    if task.negative_control:
        argv.append("--negative-control")
    started = time.monotonic()
    lines = []
    with subprocess.Popen(
        argv,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
        start_new_session=True,
    ) as process:
        assert process.stdout is not None
        # Its children hold the output open, so the whole group has to end.
        limit = None if seconds is None else threading.Timer(max(seconds, 0), end_group, [process])
        if limit:
            limit.start()
        try:
            for line in process.stdout:
                sys.stdout.write(line)
                sys.stdout.flush()
                lines.append(line)
            actual_exit = process.wait()
        except BaseException:
            end_group(process)  # an interrupt no longer reaches it by itself
            raise
        finally:
            if limit:
                limit.cancel()
    elapsed = round(time.monotonic() - started, 2)
    task_output.mkdir(parents=True, exist_ok=True)
    (task_output / "verify.log").write_text("".join(lines), encoding="utf-8")

    verdict_status = None
    verdict_path = task_output / "result.json"
    if verdict_path.is_file():
        try:
            verdict_status = json.loads(verdict_path.read_text(encoding="utf-8")).get("status")
        except (OSError, ValueError):
            verdict_status = None
    return actual_exit, elapsed, verdict_status


def cmd_run_shard(args):
    root = Path(args.root)
    output_root = Path(args.output)
    verify_root = output_root / "verify"
    meta_root = output_root / "shard-meta"
    verify_root.mkdir(parents=True, exist_ok=True)
    meta_root.mkdir(parents=True, exist_ok=True)
    verifier = Path(args.verifier) if args.verifier else (root / "scripts" / "verify")

    single = parse_single_ref(args.ref_name)
    started_at = datetime.now(timezone.utc).isoformat()
    wall_start = time.monotonic()

    if single is not None:
        if args.shard != 1 or args.total != 1:
            print(f"::error::Single-scenario ref requires shard 1/1, got {args.shard}/{args.total}",
                  file=sys.stderr)
            return 2
        print(f"Running single-scenario verification: {single.task_id} "
              f"(negative_control={single.negative_control}, repeats={single.repeats})", flush=True)
        # Repeat 1 keeps the hosted layout (verify/result.json); later repeats sit beside it.
        runs = []
        for repeat in range(1, single.repeats + 1):
            if single.repeats > 1:
                print(f"\n==> repeat {repeat}/{single.repeats}", flush=True)
            target = verify_root if repeat == 1 else verify_root / "repeats" / str(repeat)
            runs.append(run_verifier_task(verifier, single, args.source_sha, args.zip, target))
        actual_exit = next((code for code, _, _ in runs if code != 0), 0)
        elapsed = round(sum(seconds for _, seconds, _ in runs), 2)
        verdict_status = runs[0][2]
        manifest = {
            "schema_version": 1,
            "mode": "single",
            "shard": 1,
            "total": 1,
            "source_sha": args.source_sha,
            "started_at": started_at,
            "completed_at": datetime.now(timezone.utc).isoformat(),
            "elapsed_seconds": round(time.monotonic() - wall_start, 2),
            "passed": actual_exit == 0,
            "tasks": [{
                **asdict(single),
                "actual_exit": actual_exit,
                "verdict_status": verdict_status,
                "elapsed_seconds": elapsed,
                "ok": actual_exit == 0,
                "repeat_results": [
                    {"repeat": index, "actual_exit": code, "verdict_status": status, "elapsed_seconds": seconds}
                    for index, (code, seconds, status) in enumerate(runs, start=1)
                ],
            }],
        }
        (meta_root / "shard-1.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
        return actual_exit

    if not (1 <= args.shard <= args.total):
        print(f"::error::Shard index {args.shard} out of range 1..{args.total}", file=sys.stderr)
        return 2

    all_tasks = discover_tasks(root)
    shards = plan_shards(all_tasks, args.total)
    assigned = shards[args.shard - 1]
    est_total = sum(task.estimated_seconds for task in assigned)
    print(f"Shard {args.shard}/{args.total}: {len(assigned)} task(s), estimated {est_total:.1f}s "
          f"(error_retries={args.error_retries})", flush=True)

    def seconds_left():
        return None if args.minutes is None else args.minutes * 60 - (time.monotonic() - wall_start)

    records = []
    shard_ok = True
    for task in assigned:
        if args.minutes is not None and seconds_left() <= 0:
            print(f"::error::No time was left for {task.task_id}: the part has {args.minutes:g} minutes", flush=True)
            shard_ok = False
            records.append({**asdict(task), "actual_exit": None, "verdict_status": "not_run",
                            "elapsed_seconds": 0.0, "attempts": 0, "ok": False})
            continue
        print(f"\n==> [{args.shard}/{args.total}] {task.task_id} "
              f"(est {task.estimated_seconds:.1f}s, expect exit {task.expected_exit})", flush=True)
        task_output = verify_root / task.output_name
        attempts = 0
        total_elapsed = 0.0
        prior_attempts = []
        while True:
            attempts += 1
            actual_exit, elapsed, verdict_status = run_verifier_task(
                verifier, task, args.source_sha, args.zip, task_output, seconds_left(),
            )
            total_elapsed = round(total_elapsed + elapsed, 2)
            # Only retry transient harness/environment errors (exit 2, status=error/None),
            # never assertion failures (exit 1) or unexpected passes (exit 0).
            is_harness_error = (
                actual_exit == 2
                and actual_exit != task.expected_exit
                and verdict_status in (None, "error")
            )
            if is_harness_error and attempts <= args.error_retries:
                print(
                    f"::warning::Task {task.task_id} hit harness error (exit 2, status={verdict_status}) "
                    f"on attempt {attempts}; retrying once",
                    flush=True,
                )
                # A job timeout can cancel the next attempt. Save diagnostics
                # under shard-meta first, outside the verifier's empty output.
                saved = meta_root / "retries" / task.output_name / str(attempts)
                saved.mkdir(parents=True)
                for relative in ("verify.log", "result.json", "light/app.log", "dark/app.log",
                                 "light/app-result.json", "dark/app-result.json",
                                 "light/fixture-result.json", "dark/fixture-result.json"):
                    path = task_output / relative
                    if path.is_file() and not path.is_symlink() and not path.parent.is_symlink():
                        (saved / relative).parent.mkdir(exist_ok=True)
                        shutil.copyfile(path, saved / relative)
                prior_attempts.append((attempts, saved))
                shutil.rmtree(task_output)
                continue
            break

        for attempt_no, saved in prior_attempts:
            for source, target in (("verify.log", f"verify-attempt-{attempt_no}.log"),
                                   ("result.json", f"result-attempt-{attempt_no}.json")):
                if (saved / source).is_file():
                    shutil.copyfile(saved / source, task_output / target)

        ok = actual_exit == task.expected_exit
        if not ok:
            shard_ok = False
            kind = "Negative control" if task.negative_control else "Scenario"
            print(f"::error::{kind} {task.scenario} returned {actual_exit}, "
                  f"expected {task.expected_exit} (status={verdict_status}, attempts={attempts})", flush=True)
        else:
            suffix = f", attempts={attempts}" if attempts > 1 else ""
            print(f"<== [{args.shard}/{args.total}] {task.task_id}: ok "
                  f"(exit={actual_exit}, status={verdict_status}, {total_elapsed:.1f}s{suffix})", flush=True)
        records.append({
            **asdict(task),
            "actual_exit": actual_exit,
            "verdict_status": verdict_status,
            "elapsed_seconds": total_elapsed,
            "attempts": attempts,
            "ok": ok,
        })

    manifest = {
        "schema_version": 1,
        "mode": "matrix",
        "shard": args.shard,
        "total": args.total,
        "source_sha": args.source_sha,
        "started_at": started_at,
        "completed_at": datetime.now(timezone.utc).isoformat(),
        "elapsed_seconds": round(time.monotonic() - wall_start, 2),
        "passed": shard_ok,
        "tasks": records,
    }
    (meta_root / f"shard-{args.shard}.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    return 0 if shard_ok else 1


CLAIM_PREFIX = "macos-claim-"
EVIDENCE_PREFIX = "macos-verify-shard-"
UNIT_CLAIM_PREFIX = "macos-unit-claim-"
UNIT_EVIDENCE_PREFIX = "macos-unit-tests-"
# The unit tests are parts too, claimed by number: (name, stages of scripts/macos-unit-tests.sh).
# The Rust ones are evidence about the commit, so a Mac can start with them before the app is
# built. The Swift ones run against the library of the built app and are about its archive.
UNIT_PARTS = {
    1: ("Rust session and FFI", ("ffi", "session-build", "session")),
    2: ("Rust core", ("core",)),
    3: ("Swift", ("swift-inputs", "swift-build", "swift")),
}
ARCHIVE_UNIT_PARTS = {3}
# The step of the build job after which the app is in GitHub's artifact storage.
HANDOVER_STEP = "Hand the app over to the verification"
PART_ARTIFACT = re.compile(
    rf"^(?:(?P<claim>{CLAIM_PREFIX}|{UNIT_CLAIM_PREFIX})|{EVIDENCE_PREFIX}|{UNIT_EVIDENCE_PREFIX})(?P<part>\d+)(?:-(?P<outcome>passed|failed))?"
    r"-(?P<archive>[0-9a-f]{12})-a(?P<attempt>\d+)-g(?P<generation>\d+)(?:-u\d+)?-")
# How long a claim that no artifact shows may still be on its way: longer than the 3 minutes
# after which upload-artifact gives up on an answer and asks again. See next_part.
GHOST_SECONDS = 240
# When to look for a claim that seemed to fail. Another Mac's claim shows within seconds.
CLAIM_PAUSES = (0, 10, 20)
# Every run of the repository shares 1,000 requests an hour.
BUILD_POLL_SECONDS = 60
EVIDENCE_POLL_SECONDS = 45
UNREADABLE_SECONDS = 180


def archive_id(path):
    """The app archive a claim or evidence belongs to: a rebuilt app needs new evidence."""
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()[:12]


def unit_id(source_sha, part, archive):
    """What stands in the names of a unit test part instead of the archive.

    Of a part that needs the app it depends on both, and None stands for an app not built yet.
    It differs from the archive itself: a scenario part of the same number has that.
    """
    if part not in ARCHIVE_UNIT_PARTS:
        return source_sha[:12]
    return archive and hashlib.sha256(f"{source_sha} {archive}".encode()).hexdigest()[:12]


def claim_name(part, archive, attempt, generation, suffix, units=False):
    return f"{UNIT_CLAIM_PREFIX if units else CLAIM_PREFIX}{part}-{archive}-a{attempt}-g{generation}-{suffix}"


def evidence_prefix(part, outcome, archive, attempt, generation, units=False):
    """The name of an evidence artifact up to its suffix; a repeated upload adds -u2 or -u3."""
    return f"{UNIT_EVIDENCE_PREFIX if units else EVIDENCE_PREFIX}{part}-{outcome}-{archive}-a{attempt}-g{generation}"


class PartBoard:
    """Which parts of the verification are claimed or done, read from the run's artifact names.

    GitHub refuses a second artifact of the same name in one attempt of a run, already when
    it is created. A claim is such an artifact, so of two Macs that claim a part at the same
    time exactly one gets it. A later attempt repeats only what has not passed.
    """

    def __init__(self, names, total, archive, attempt):
        """`archive` is the id in the names, or a function that gives the id of a part."""
        # Of this attempt: the generations in which a part was claimed, and those with a result.
        self.claims = {part: set() for part in range(1, total + 1)}
        self.results = {part: set() for part in self.claims}
        self.passed, self.failed = set(), set()
        for match in filter(None, map(PART_ARTIFACT.match, names)):
            part, generation = int(match["part"]), int(match["generation"])
            if part not in self.claims or match["archive"] != (archive(part) if callable(archive) else archive):
                continue
            if int(match["attempt"]) == attempt:
                (self.claims if match["claim"] else self.results)[part].add(generation)
                if match["outcome"] == "failed":
                    self.failed.add(part)
            if match["outcome"] == "passed":
                self.passed.add(part)

    def unsettled(self):
        """Parts without a passed result and without any result of this attempt."""
        return [part for part in self.claims if part not in self.passed and not self.results[part]]

    def open(self):
        return [part for part in self.unsettled() if not self.claims[part]]

    def running(self):
        """Claimed parts a Mac may still be running: no result, or two Macs and only one result."""
        return [part for part, claims in self.claims.items()
                if claims and (part in self.unsettled() or len(claims) > 1 and claims - self.results[part])]


def unit_board(names, source_sha, attempt, archive):
    """The board of the unit tests; `archive` is None before the app is built."""
    return PartBoard(names, len(UNIT_PARTS), lambda part: unit_id(source_sha, part, archive), attempt)


def part_order(total, worker):
    """Where a Mac starts looking: the build Mac (0) in front, helper 1 at the end, others between."""
    parts = list(range(1, total + 1))
    if worker == 0:
        return parts
    if worker == 1:
        return parts[::-1]
    return sorted(parts, key=lambda part: (abs(part - (total + 1) / 2), part))


def next_part(read_names, total, archive, attempt, worker, tried, sleep=time.sleep, now=time.time, only=None):
    """(part, generation) for this Mac to claim, or None when nothing is left to take.

    `tried` maps the parts this Mac failed to claim to the last generation it tried and when.
    An upload that broke off can leave a name taken that no artifact shows: nobody owns the
    part, and nobody can claim it under that name. Once nothing else is left and the claim
    has not shown for GHOST_SECONDS, the part is offered under the next generation.
    """
    order = [only] if only else part_order(total, worker)
    while True:
        try:
            available = [part for part in PartBoard(read_names(), total, archive, attempt).open() if part in order]
        except Exception as error:  # noqa: BLE001 - the claim itself decides, not this list
            print(f"::warning::could not read the claims of this run: {error}", flush=True)
            available = None
        fresh = [part for part in order if part not in tried and (available is None or part in available)]
        if fresh:
            return fresh[0], 1
        if not available:
            return None
        ghost = min(available, key=lambda part: tried[part][1])
        generation, since = tried[ghost]
        left = since + GHOST_SECONDS - now()
        if left <= 0:
            return ghost, generation + 1
        sleep(min(left, 60))


def owns_claim(github, run_id, pending, succeeded, sleep=time.sleep):
    """Whether the claim this Mac just tried is its own, whatever the upload step reported.

    A lost answer makes a stored claim look failed: then the artifact says whose it is. A
    claim that took minutes may have been given up for lost: then a later one goes first.
    """
    for pause in CLAIM_PAUSES:
        sleep(pause)
        try:
            items = {item["name"]: item for item in github.artifacts(run_id) if not item.get("expired")}
            if succeeded:
                mine = PART_ARTIFACT.match(pending["name"])
                return not any(other and other["claim"] and int(other["generation"]) > int(mine["generation"])
                               and all(other[key] == mine[key] for key in ("part", "archive", "attempt"))
                               for other in map(PART_ARTIFACT.match, items))
            if pending["name"] in items:
                stored = github.download(items[pending["name"]]["archive_download_url"])
                with zipfile.ZipFile(io.BytesIO(stored)) as bundle:
                    return bundle.read("claim.json").decode() == pending["claim"]
        except Exception as error:  # noqa: BLE001 - look again, then trust the upload step
            print(f"::warning::could not check the claim: {error}", flush=True)
    return succeeded


def run_github(args):
    bridge = load_bridge()
    return bridge, bridge.GitHub(args.repo, os.environ.get("GITHUB_TOKEN", ""), args.api)


def artifact_names(github, run_id):
    return [item["name"] for item in github.artifacts(run_id) if not item.get("expired")]


def cmd_next_part(args):
    """Settle the claim this Mac just tried, if any, and choose the next one if it is not its own."""
    _, github = run_github(args)
    units = args.unit is not None
    needs_app = not units or args.unit in ARCHIVE_UNIT_PARTS
    archive = archive_id(args.zip) if needs_app else None
    if units:
        archive = unit_id(args.source_sha, args.unit, archive)
    total = len(UNIT_PARTS) if units else args.total
    what, suffix = "unit test part" if units else "part", f"{args.source_sha}-{args.run_id}"
    state = json.loads(args.state.read_text()) if args.state.is_file() else {"tried": {}}
    pending = state.pop("pending", None)
    # What the action does next: upload a claim, or run the part it owns, or nothing.
    outputs = {"claim": "", "part": ""}
    if pending and args.claimed and owns_claim(github, args.run_id, pending, args.claimed == "success"):
        outputs.update(part=pending["part"], suffix=suffix, **{
            outcome: evidence_prefix(pending["part"], outcome, archive, args.attempt, pending["generation"], units)
            for outcome in ("passed", "failed")})
        print(f"This Mac runs {what} {pending['part']} of {total}.", flush=True)
    elif not units and units_failed(github, args):
        print("A unit test failed, so this run is red already: no further part starts.", flush=True)
    else:
        if pending and args.claimed:
            state["tried"][str(pending["part"])] = [pending["generation"], time.time()]
        tried = {int(part): last for part, last in state["tried"].items()}
        found = next_part(lambda: artifact_names(github, args.run_id), total, archive,
                          args.attempt, args.worker, tried, only=args.unit)
        if found:
            part, generation = found
            outputs["claim"] = claim_name(part, archive, args.attempt, generation, suffix, units)
            claim = json.dumps({"part": part, "worker": args.worker, "id": uuid.uuid4().hex,
                                "runner": os.environ.get("RUNNER_NAME", "")}) + "\n"
            args.claim_file.write_text(claim)
            state["pending"] = {"part": part, "generation": generation, "name": outputs["claim"], "claim": claim}
            print(f"Claiming {what} {part} of {total}.", flush=True)
        else:
            print(f"Unit test part {args.unit} is claimed or done." if units
                  else "Every part of the verification is claimed or done.", flush=True)
    args.state.write_text(json.dumps(state))
    write_github_output(args.github_output, outputs)
    return 0


def units_failed(github, args):
    """Whether a Mac of this attempt already reported a failed unit test."""
    try:
        return bool(unit_board(artifact_names(github, args.run_id), args.source_sha, args.attempt,
                               archive_id(args.zip)).failed)
    except Exception as error:  # noqa: BLE001 - unknown is not failed, and the aggregate decides
        print(f"::warning::could not read the unit test results of this run: {error}", flush=True)
        return False


def cmd_open_parts(args):
    """Tell a Mac whether there is a part nobody took: before it prepares itself, and at its end.

    Before the app is built there is no archive, and so no scenario anybody could have taken.
    """
    _, github = run_github(args)
    built = args.zip.is_file()
    try:
        names = artifact_names(github, args.run_id)
        units = unit_board(names, args.source_sha, args.attempt, archive_id(args.zip) if built else None)
        left = [f"unit tests {part}" for part in units.open()]
        if units.failed:
            print("A unit test failed, so this run is red already.", flush=True)
            left = []
        elif args.total:
            left += PartBoard(names, args.total, archive_id(args.zip), args.attempt).open() if built else ["all scenarios"]
    except Exception as error:  # noqa: BLE001 - unreadable means look again when claiming
        print(f"::warning::could not read the claims of this run: {error}", flush=True)
        # At the end nothing is known to be missing, and the aggregate decides.
        left = [] if args.fail else ["not known"]
    print(f"Parts nobody has taken yet: {', '.join(map(str, left)) or 'none'}", flush=True)
    if args.fail:
        # A red job is what a rerun of the failed jobs starts again.
        return 1 if left else 0
    write_github_output(args.github_output, {"open": "true" if left else "false"})
    return 0


def cmd_wait_for_build(args, sleep=time.sleep):
    """Wait until the build job has stored the app, or with --mac until it runs; 1 when it never will."""
    bridge, github = run_github(args)
    while True:
        try:
            jobs = github.jobs(args.run_id)
        except bridge.BridgeError as error:
            print(f"::warning::could not read this run's jobs: {error}", flush=True)
            jobs = []
        build = next((job for job in jobs if job.get("name") == bridge.BUILD_JOB
                      and job.get("run_attempt", args.attempt) == args.attempt), None)
        if build:
            if args.mac and build.get("status") == "in_progress":
                print("The build has its Mac; helpers may ask for theirs.", flush=True)
                return 0
            steps = {step.get("name"): step.get("conclusion") for step in build.get("steps") or []}
            if steps.get(HANDOVER_STEP) == "success":
                print("The app is built.", flush=True)
                if args.github_output:
                    write_github_output(args.github_output, {"built": "true"})
                return 0
            if build.get("status") == "completed" or bridge._failed_steps(build):
                print("The build stored no app, so there is nothing to verify.", flush=True)
                return 1
        if args.once:
            return 0
        sleep(BUILD_POLL_SECONDS)


def evidence_is_coming(bridge, jobs, board):
    """Whether a part without a result can still get one, now that the build Mac is done."""
    helpers = [job for job in jobs if str(job.get("name", "")).startswith(bridge.HELPER_JOB)
               and job.get("status") != "completed"]
    if board.running() and any(job.get("status") == "in_progress" for job in helpers):
        return True
    return bool(board.open() and helpers)


def cmd_wait_for_evidence(args, sleep=time.sleep, clock=time.monotonic):
    """Wait only for parts another Mac is working on, never for a Mac nobody needs.

    Always 0: `aggregate` judges what is there and names what is missing.
    """
    bridge, github = run_github(args)
    deadline, readable = clock() + args.minutes * 60, clock()
    while True:
        try:
            # Jobs first: a Mac stores its evidence before its job ends.
            jobs = github.jobs(args.run_id)
            names = artifact_names(github, args.run_id)
            board = PartBoard(names, args.total, args.archive, args.attempt)
            units = unit_board(names, args.source_sha, args.attempt, args.archive)
        except bridge.BridgeError as error:
            print(f"::warning::could not read this run: {error}", flush=True)
            if clock() - readable >= UNREADABLE_SECONDS:
                print("::warning::Stopped waiting: GitHub does not say what is missing.", flush=True)
                return 0
        else:
            readable = clock()
            missing = ", ".join([f"unit tests {part}" for part in sorted({*units.unsettled(), *units.running()})]
                                + [str(part) for part in sorted({*board.unsettled(), *board.running()})])
            if not missing:
                print("Every part has a result.", flush=True)
                return 0
            if units.failed:
                print("A unit test failed: nothing that is still missing can change the result.", flush=True)
                return 0
            if not any(evidence_is_coming(bridge, jobs, each) for each in (units, board)):
                print(f"No Mac is working on part(s) {missing} any more.", flush=True)
                return 0
            print(f"Waiting for part(s) {missing}.", flush=True)
        if clock() >= deadline:
            print("::warning::Stopped waiting for the remaining parts.", flush=True)
            return 0
        sleep(EVIDENCE_POLL_SECONDS)


def current_evidence(shard_dirs, archive, source_sha):
    """The result that counts for each part: of this app or, for the Rust tests, of this commit,
    and of the last attempt that has one.

    A repeated upload leaves the same result twice, and a claim given up for lost can make two
    Macs run a part. One result stands for all while they agree that the part passed. If one
    failed, a result of each Mac stays and the aggregate fails, whichever came first.
    """
    kept, latest = [], {}
    for shard_dir in shard_dirs:
        match = PART_ARTIFACT.match(shard_dir.name)
        if not match:
            kept.append(shard_dir)
            continue
        part, units = int(match["part"]), shard_dir.name.startswith(UNIT_EVIDENCE_PREFIX)
        if match["archive"] == (unit_id(source_sha, part, archive) if units else archive):
            attempts = latest.setdefault((units, part), {})
            attempts.setdefault(int(match["attempt"]), {})[match["generation"]] = shard_dir
    for attempts in latest.values():
        results = list(attempts[max(attempts)].values())
        kept += results if any("-failed-" in result.name for result in results) else results[:1]
    return sorted(kept)


def copy_tree_no_overwrite(source, destination):
    """Copy a directory tree, raising FileExistsError if any destination file already exists."""
    for path in sorted(source.rglob("*")):
        rel = path.relative_to(source)
        target = destination / rel
        if path.is_dir():
            target.mkdir(parents=True, exist_ok=True)
        else:
            if target.exists():
                raise FileExistsError(f"Duplicate artifact entry: {rel.as_posix()}")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, target)


def cmd_run_unit(args):
    """Run one stage of a unit test part and record it; a stage after a failed one does not run."""
    name, stages = UNIT_PARTS[args.part]
    if args.stage not in stages:
        raise SystemExit(f"{args.stage} is no stage of unit test part {args.part}")
    path = args.output / "unit-meta" / f"unit-{args.part}.json"
    record = json.loads(path.read_text()) if path.is_file() else {
        "part": args.part, "name": name, "source_sha": args.source_sha, "stages": []}
    if any(stage["exit"] for stage in record["stages"]):
        print(f"::error::{args.stage} does not run: an earlier stage of this part failed.", flush=True)
        return 1
    logs = args.output / "unit-tests"
    logs.mkdir(parents=True, exist_ok=True)
    path.parent.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    with (logs / f"{args.stage}.log").open("w", encoding="utf-8") as log, subprocess.Popen(
            ["bash", str(args.script), args.stage], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, errors="replace", bufsize=1) as process:
        for line in process.stdout:
            sys.stdout.write(line)
            sys.stdout.flush()
            log.write(line)
        code = process.wait()
    record["stages"].append({"stage": args.stage, "exit": code, "seconds": round(time.monotonic() - started, 1)})
    path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    return 1 if code else 0


def unit_problems(record, part, source_sha):
    """Why the record of a unit test part is no proof that it passed; empty when it is."""
    name, stages = UNIT_PARTS[part]
    ran = record.get("stages") or []
    problems = [f"Unit tests '{name}': stage {stage.get('stage')} ended with exit {stage.get('exit')}"
                for stage in ran if stage.get("exit") != 0]
    missing = [stage for stage in stages if stage not in [entry.get("stage") for entry in ran]]
    if missing:
        problems.append(f"Unit tests '{name}': did not run: {', '.join(missing)}")
    if record.get("source_sha") != source_sha:
        problems.append(f"Unit tests '{name}' ran on {record.get('source_sha')!r}, expected {source_sha!r}")
    return problems


def cmd_unit_result(args):
    """Say how a part this Mac took ended, for the name of its evidence. Always 0."""
    try:
        record = json.loads((args.output / "unit-meta" / f"unit-{args.part}.json").read_text())
    except (OSError, ValueError):
        record = {}
    problems = unit_problems(record, args.part, args.source_sha)
    for problem in problems:
        print(f"::error::{problem}", flush=True)
    write_github_output(args.github_output, {"outcome": "failure" if problems else "success"})
    if problems and args.github_env:
        write_github_output(args.github_env, {"OKP_UNIT_FAILED": "true"})
    return 0


def merge_units(shard_dirs, merged, source_sha):
    """Copy the unit test evidence into the artifact; (errors, records)."""
    errors, records = [], {}
    for shard_dir in shard_dirs:
        for path in sorted((shard_dir / "unit-meta").glob("unit-*.json")):
            record = json.loads(path.read_text(encoding="utf-8"))
            part = record.get("part")
            if part not in UNIT_PARTS or part in records:
                errors.append(f"Unexpected or duplicate unit test result {path.name} in {shard_dir.name}")
                continue
            records[part] = record
            errors += unit_problems(record, part, source_sha)
            for log in sorted((shard_dir / "unit-tests").glob("*.log")):
                target = merged / "unit-tests" / log.name
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(log, target)
    errors += [f"Unit tests '{name}' have no result" for part, (name, _) in UNIT_PARTS.items() if part not in records]
    return errors, records


def discover_shard_dirs(shards_dir):
    shards_path = Path(shards_dir)
    if not shards_path.is_dir():
        return []
    # Either shards_dir itself contains shard-meta/verify (direct layout), or each child dir is one shard.
    if (shards_path / "shard-meta").is_dir() or (shards_path / "verify").is_dir():
        return [shards_path]
    return sorted(entry for entry in shards_path.iterdir() if entry.is_dir())


def format_summary_markdown(merged_dir, source_sha, mode, manifests, errors, build_result, verify_result):
    lines = []
    checksums = merged_dir / "SHA256SUMS.txt"
    if checksums.is_file():
        digest = checksums.read_text(encoding="utf-8").split()[0]
        lines.extend([
            "### ok-player-macos-arm64.zip",
            "",
            f"Source `{source_sha}`, SHA-256 `{digest}`",
            "",
        ])
        version = merged_dir / "version.txt"
        if version.is_file():
            lines.extend([f"Version: `{version.read_text(encoding='utf-8').strip()}`", ""])
        signing = merged_dir / "signing.txt"
        if signing.is_file():
            for row in signing.read_text(encoding="utf-8").splitlines():
                lines.append(f"    {row}")
            lines.append("")

    if manifests:
        lines.extend([
            "### Verification shards",
            "",
            "| Shard | Tasks | Retries | Estimated (s) | Actual (s) | Status |",
            "| --- | ---: | ---: | ---: | ---: | --- |",
        ])
        for manifest in sorted(manifests, key=lambda item: item["shard"]):
            tasks_list = manifest.get("tasks", [])
            est = sum(float(task.get("estimated_seconds", 0.0)) for task in tasks_list)
            retries = sum(max(0, int(task.get("attempts", 1)) - 1) for task in tasks_list)
            actual = float(manifest.get("elapsed_seconds", 0.0))
            status = "passed" if manifest.get("passed") else "failed"
            lines.append(
                f"| {manifest['shard']}/{manifest['total']} | {len(tasks_list)} "
                f"| {retries} | {est:.1f} | {actual:.1f} | {status} |"
            )
        slowest = max(float(m.get("elapsed_seconds", 0.0)) for m in manifests)
        total_task_seconds = sum(
            float(task.get("elapsed_seconds", 0.0))
            for m in manifests for task in m.get("tasks", [])
        )
        total_shard_seconds = sum(float(m.get("elapsed_seconds", 0.0)) for m in manifests)
        lines.extend([
            "",
            f"Slowest shard: `{slowest:.1f}s` ({slowest / 60:.1f} min) · "
            f"Sum of shard wall-clock: `{total_shard_seconds:.1f}s` ({total_shard_seconds / 60:.1f} min) · "
            f"Sum of task durations: `{total_task_seconds:.1f}s` ({total_task_seconds / 60:.1f} min)",
            "",
        ])

    if errors:
        lines.extend(["### Aggregation errors", ""])
        for err in errors:
            lines.append(f"- {err}")
        lines.append("")
    elif build_result != "success" or (mode != "skip" and verify_result != "success"):
        lines.append(f"Build result: `{build_result}`, verify result: `{verify_result}`.")
        lines.append("")

    return "\n".join(lines)


def load_bridge(root=ROOT):
    """scripts/mac-ci-bridge.py: one place decides why a macOS run failed (#1226)."""
    path = Path(root) / "scripts" / "mac-ci-bridge.py"
    if not path.is_file():
        path = ROOT / "scripts" / "mac-ci-bridge.py"
    spec = importlib.util.spec_from_file_location("mac_ci_bridge", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def read_recorded_jobs(path):
    """(jobs, annotations by job id) from a file written by `classify-jobs --write-jobs`."""
    recorded = json.loads(Path(path).read_text(encoding="utf-8"))
    annotations = {int(job_id): notes for job_id, notes in (recorded.get("annotations") or {}).items()}
    return recorded.get("jobs") or [], annotations


def fetch_run_jobs(bridge, repo, run_id, token, api="https://api.github.com"):
    """The run's jobs and, for finished jobs that ran no step, their check-run annotations."""
    github = bridge.GitHub(repo, token, api)
    jobs = github.jobs(run_id)
    annotations, warnings = {}, []
    for job in jobs:
        if job.get("steps") or job.get("conclusion") not in ("cancelled", "failure"):
            continue
        try:
            annotations[int(job["id"])] = github.annotations(job["id"])
        except bridge.BridgeError as error:
            warnings.append(f"could not read the annotations of '{job.get('name')}': {error}")
    return jobs, annotations, warnings


def classify_earlier_jobs(bridge, jobs, annotations, source_sha):
    """Diagnosis of the build and verify jobs, or None while none of them failed.

    The aggregate job is still running when it asks, so it and any unfinished job are
    left out: only a finished build or verify job explains a missing artifact.
    """
    finished = [job for job in jobs if job.get("status") == "completed"
                and job.get("name") != bridge.AGGREGATE_JOB
                and not bridge.spare_helper(job)]
    if not any(job.get("conclusion") in ("failure", "cancelled", "timed_out") for job in finished):
        return None
    return bridge.diagnose(finished, annotations, source_sha)


def cmd_classify_jobs(args):
    """Name why the build or a verify shard failed before the aggregate downloads anything."""
    bridge = load_bridge(args.root)
    if args.jobs_json:
        jobs, annotations = read_recorded_jobs(args.jobs_json)
    else:
        token = os.environ.get("GITHUB_TOKEN", "")
        try:
            jobs, annotations, warnings = fetch_run_jobs(bridge, args.repo, args.run_id, token, args.api)
        except bridge.BridgeError as error:
            # Classification is advisory: the aggregate still fails on missing evidence.
            print(f"::warning::could not read this run's jobs: {error}", flush=True)
            jobs, annotations, warnings = [], {}, []
        for warning in warnings:
            print(f"::warning::{warning}", flush=True)
        if args.write_jobs:
            Path(args.write_jobs).parent.mkdir(parents=True, exist_ok=True)
            Path(args.write_jobs).write_text(json.dumps(
                {"jobs": jobs, "annotations": {str(k): v for k, v in annotations.items()}}, indent=2) + "\n",
                encoding="utf-8")

    diagnosis = classify_earlier_jobs(bridge, jobs, annotations, args.source_sha)
    kind = diagnosis.kind if diagnosis else "none"
    if diagnosis:
        for line in diagnosis.lines:
            print(f"::error::{line}" if line.startswith("Cause:") else line, flush=True)
        if args.summary:
            with Path(args.summary).open("a", encoding="utf-8") as handle:
                handle.write("### Why this run failed\n\n")
                handle.writelines(f"- {line}\n" for line in diagnosis.lines)
                handle.write("\n")
    else:
        print("No build or verify job failed.", flush=True)
    if args.github_output:
        write_github_output(args.github_output, {
            "cause": kind,
            "runner_allocation": "true" if kind == "runner_allocation" else "false",
        })
    return 0


def cmd_aggregate(args):
    root = Path(args.root)
    merged = Path(args.output)
    merged.mkdir(parents=True, exist_ok=True)
    mode = args.mode or "skip"
    errors = []

    build_dir = Path(args.build_dir) if args.build_dir else None
    if build_dir and build_dir.is_dir():
        copy_tree_no_overwrite(build_dir, merged)
    elif args.build_result == "success":
        errors.append("Build succeeded but build receipt directory is missing")

    # A job that never got a hosted runner, or an upload that failed, explains any
    # missing receipt or shard below: it is named first (#1226), and only if one is missing.
    causes = []
    if args.jobs_json and Path(args.jobs_json).is_file():
        bridge = load_bridge(root)
        jobs, annotations = read_recorded_jobs(args.jobs_json)
        diagnosis = classify_earlier_jobs(bridge, jobs, annotations, args.source_sha)
        if diagnosis:
            causes = [line for line in diagnosis.lines if line.startswith("Cause:")]

    if args.build_result != "success":
        errors.append(f"Build job did not succeed (result={args.build_result})")

    manifests = []
    seen_shards = set()
    shard_dirs = discover_shard_dirs(args.shards_dir) if args.shards_dir else []
    archive = merged / "ok-player-macos-arm64.zip"
    if archive.is_file():
        found = archive_id(archive)
        if args.archive and args.build_result == "success" and found != args.archive:
            errors.append(f"The downloaded app archive is {found}, but this attempt built {args.archive}")
        shard_dirs = current_evidence(shard_dirs, found, args.source_sha)
    unit_records = {}
    if args.build_result == "success":
        # The unit tests are asked for in every mode, also when no scenario is.
        unit_errors, unit_records = merge_units(shard_dirs, merged, args.source_sha)
        errors += unit_errors
    verify_shards_dir = merged / "verify-shards"

    if mode != "skip" and args.build_result == "success":
        merged_verify = merged / "verify"
        local = load_local_verifier()
        seen_task_dirs = {}
        for shard_dir in shard_dirs:
            meta_dir = shard_dir / "shard-meta"
            if meta_dir.is_dir():
                for meta_file in sorted(meta_dir.glob("shard-*.json")):
                    manifest = json.loads(meta_file.read_text(encoding="utf-8"))
                    shard_no = int(manifest["shard"])
                    if shard_no in seen_shards:
                        errors.append(f"Duplicate shard manifest for shard {shard_no}")
                    else:
                        seen_shards.add(shard_no)
                    manifests.append(manifest)
                    verify_shards_dir.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(meta_file, verify_shards_dir / meta_file.name)

            shard_verify = shard_dir / "verify"
            if not shard_verify.is_dir():
                continue
            if mode == "single":
                try:
                    copy_tree_no_overwrite(shard_verify, merged_verify)
                except FileExistsError as error:
                    errors.append(str(error))
            else:
                for entry in sorted(shard_verify.iterdir()):
                    if not entry.is_dir():
                        continue
                    name = entry.name
                    if name in seen_task_dirs:
                        errors.append(
                            f"Duplicate scenario output '{name}' produced by multiple shards "
                            f"({seen_task_dirs[name]} and {shard_dir.name})"
                        )
                        continue
                    seen_task_dirs[name] = shard_dir.name
                    # copy2 would follow links and turn them into apparently regular captures.
                    if local.is_unified(name) and (shard_verify.is_symlink() or entry.is_symlink()
                                                   or any(path.is_symlink() for path in entry.rglob("*"))):
                        errors.append(f"Unexpected link in unified evidence for {name}")
                        continue
                    copy_tree_no_overwrite(entry, merged_verify / name)

        if mode == "single":
            if not (merged_verify / "result.json").is_file():
                errors.append("Single-scenario verification did not produce verify/result.json")
            if args.verify_result != "success":
                errors.append(f"Verification job concluded {args.verify_result}")
        elif mode == "matrix":
            expected_shards = set(range(1, args.expected_shards + 1))
            missing_shards = sorted(expected_shards - seen_shards)
            if missing_shards:
                errors.append(f"Missing shard manifest(s): {', '.join(map(str, missing_shards))}")

            expected_tasks = discover_tasks(root)
            manifest_tasks = {}
            for manifest in manifests:
                shard_no = manifest["shard"]
                for task_record in manifest.get("tasks", []):
                    tid = task_record["task_id"]
                    if tid in manifest_tasks:
                        errors.append(
                            f"Duplicate task '{tid}' reported in shards {manifest_tasks[tid][0]} and {shard_no}"
                        )
                    else:
                        manifest_tasks[tid] = (shard_no, task_record)

            expected_by_id = {task.task_id: task for task in expected_tasks}
            missing_from_manifests = sorted(set(expected_by_id) - set(manifest_tasks))
            unexpected_in_manifests = sorted(set(manifest_tasks) - set(expected_by_id))
            if missing_from_manifests:
                errors.append(f"Dropped task(s) missing from shard manifests: {', '.join(missing_from_manifests)}")
            if unexpected_in_manifests:
                errors.append(f"Unexpected task(s) in shard manifests: {', '.join(unexpected_in_manifests)}")

            archive_digest = None
            shard_sources = {manifest["shard"]: manifest.get("source_sha") for manifest in manifests}
            for task in expected_tasks:
                task_dir = merged_verify / task.output_name
                verdict_path = task_dir / "result.json"
                if not verdict_path.is_file():
                    errors.append(f"Missing verdict file verify/{task.output_name}/result.json")
                    continue
                try:
                    verdict = json.loads(verdict_path.read_text(encoding="utf-8"))
                    if not isinstance(verdict, dict):
                        raise ValueError("Expected a verification result object")
                except (OSError, ValueError) as error:
                    errors.append(f"Unreadable verify/{task.output_name}/result.json: {error}")
                    continue
                expected_status = "passed" if task.expected_exit == 0 else "failed"
                if verdict.get("scenario") != task.scenario:
                    errors.append(
                        f"verify/{task.output_name}/result.json named scenario {verdict.get('scenario')!r}, "
                        f"expected {task.scenario!r}"
                    )
                if args.source_sha and verdict.get("source_sha") != args.source_sha:
                    errors.append(
                        f"verify/{task.output_name}/result.json named source_sha {verdict.get('source_sha')!r}, "
                        f"expected {args.source_sha!r}"
                    )
                if verdict.get("status") != expected_status:
                    errors.append(
                        f"Task {task.task_id} verdict status was {verdict.get('status')!r}, "
                        f"expected {expected_status!r}"
                    )
                if local.is_unified(task.scenario) and verdict.get("status") == "passed":
                    try:
                        if archive_digest is None:
                            archive_digest = local.digest(merged / local.ARCHIVE)
                        shard, record = manifest_tasks[task.task_id]
                        scenario = root / "macos/verification" / (task.scenario + ".json")
                        if (record.get("verdict_status") != "passed" or shard_sources[shard] != args.source_sha
                                or (merged / "source-sha.txt").read_text().strip() != args.source_sha
                                or (merged / "SHA256SUMS.txt").read_text().split() != [archive_digest, local.ARCHIVE]
                                or verdict["scenario_sha256"] != local.digest(scenario)
                                or verdict["app_zip_sha256"] != archive_digest
                                or verdict["bundle_source_sha"] != args.source_sha or verdict["control"] != "none"):
                            raise ValueError("Wrong build receipt, archive or source")
                        native = [local.unified_driver().hosted_result(task.scenario, task_dir / theme, theme, 0)
                                  for theme in ("light", "dark")]
                        if native != verdict["appearances"] or any(
                                run["status"] != "passed" or run["control"] != "none"
                                or run["source_sha"] != args.source_sha for run in native):
                            raise ValueError("Incomplete or inconsistent native verdicts")
                    except (OSError, ValueError, TypeError, KeyError) as error:
                        errors.append(f"Task {task.task_id} has invalid unified evidence: {error}")
                if task.task_id in manifest_tasks:
                    shard_no, record = manifest_tasks[task.task_id]
                    if not record.get("ok") or record.get("actual_exit") != task.expected_exit:
                        errors.append(
                            f"Task {task.task_id} (shard {shard_no}) exited {record.get('actual_exit')}, "
                            f"expected {task.expected_exit}"
                        )

            extra_dirs = sorted(set(seen_task_dirs) - {task.output_name for task in expected_tasks})
            if extra_dirs:
                errors.append(f"Unexpected verify output directory(ies): {', '.join(extra_dirs)}")

            if args.verify_result != "success":
                errors.append(f"Verification matrix job did not succeed (result={args.verify_result})")

    if errors:
        errors[:0] = causes

    summary_lines = [
        f"source_sha={args.source_sha}",
        f"mode={mode}",
        f"build_result={args.build_result}",
        f"verify_result={args.verify_result}",
        f"shards_collected={len(manifests)}",
    ]
    for part, record in sorted(unit_records.items()):
        summary_lines.append(f"unit tests {part} ({record['name']}): " + ", ".join(
            f"{stage['stage']} exit={stage['exit']} {stage['seconds']}s" for stage in record["stages"]))
    for manifest in sorted(manifests, key=lambda item: item["shard"]):
        summary_lines.append(
            f"shard {manifest['shard']}/{manifest['total']}: "
            f"tasks={len(manifest.get('tasks', []))} elapsed={manifest.get('elapsed_seconds', 0.0):.2f}s "
            f"passed={manifest.get('passed')}"
        )
        for record in manifest.get("tasks", []):
            attempts = int(record.get("attempts", 1))
            retry_note = f" attempts={attempts}" if attempts > 1 else ""
            summary_lines.append(
                f"  {record['task_id']}: exit={record.get('actual_exit')}/{record.get('expected_exit')} "
                f"status={record.get('verdict_status')} elapsed={record.get('elapsed_seconds', 0.0):.2f}s "
                f"ok={record.get('ok')}{retry_note}"
            )
    if errors:
        summary_lines.append("errors:")
        summary_lines.extend(f"  - {err}" for err in errors)
    (merged / "verify-summary.txt").write_text("\n".join(summary_lines) + "\n", encoding="utf-8")

    markdown = format_summary_markdown(
        merged, args.source_sha, mode, manifests, errors, args.build_result, args.verify_result,
    )
    if args.summary:
        with Path(args.summary).open("a", encoding="utf-8") as handle:
            handle.write(markdown + "\n")
    print(markdown)

    for err in errors:
        print(f"::error::{err}", flush=True)
    return 0 if not errors else 1


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    plan_parser = subparsers.add_parser("plan", help="plan deterministic balanced verification shards")
    plan_parser.add_argument("--root", type=Path, default=ROOT)
    plan_parser.add_argument("--shards", type=int, default=DEFAULT_SHARD_COUNT)
    plan_parser.add_argument("--run-smoke", default="true")
    plan_parser.add_argument("--ref-name", default="")
    plan_parser.add_argument("--github-output", type=Path)
    plan_parser.add_argument("--json", action="store_true")

    run_parser = subparsers.add_parser("run-shard", help="execute all tasks assigned to one shard")
    run_parser.add_argument("--root", type=Path, default=ROOT)
    run_parser.add_argument("--shard", type=int, required=True)
    run_parser.add_argument("--total", type=int, required=True)
    run_parser.add_argument("--source-sha", required=True)
    run_parser.add_argument("--zip", type=Path, required=True)
    run_parser.add_argument("--output", type=Path, required=True)
    run_parser.add_argument("--ref-name", default="")
    run_parser.add_argument("--verifier", type=Path)
    run_parser.add_argument("--minutes", type=float,
                            help="matrix mode: stop after this long and report what did not run as failed")
    run_parser.add_argument("--error-retries", type=int, default=1,
                            help="max retries for transient harness errors (exit 2) in matrix mode")

    agg_parser = subparsers.add_parser("aggregate", help="merge build and shard artifacts and validate completeness")
    agg_parser.add_argument("--root", type=Path, default=ROOT)
    agg_parser.add_argument("--mode", default="matrix")
    agg_parser.add_argument("--expected-shards", type=int, default=0)
    agg_parser.add_argument("--source-sha", required=True)
    agg_parser.add_argument("--archive", default="", help="first 12 digits of the SHA-256 of the built app archive")
    agg_parser.add_argument("--build-dir", type=Path)
    agg_parser.add_argument("--shards-dir", type=Path)
    agg_parser.add_argument("--output", type=Path, required=True)
    agg_parser.add_argument("--summary", type=Path)
    agg_parser.add_argument("--build-result", default="success")
    agg_parser.add_argument("--verify-result", default="success")
    agg_parser.add_argument("--jobs-json", type=Path,
                            help="this run's jobs as `classify-jobs --write-jobs` saved them")

    jobs_parser = subparsers.add_parser(
        "classify-jobs", help="name why the build or a verify shard failed (runner allocation, upload, test)")
    jobs_parser.add_argument("--root", type=Path, default=ROOT)
    jobs_parser.add_argument("--source-sha", required=True)
    jobs_parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    jobs_parser.add_argument("--run-id", default=os.environ.get("GITHUB_RUN_ID", ""))
    jobs_parser.add_argument("--api", default=os.environ.get("GITHUB_API_URL", "https://api.github.com"))
    jobs_parser.add_argument("--jobs-json", type=Path, help="recorded jobs instead of asking GitHub")
    jobs_parser.add_argument("--write-jobs", type=Path)
    jobs_parser.add_argument("--summary", type=Path)
    jobs_parser.add_argument("--github-output", type=Path)

    def run_command(name, handler, text, *, mac=False):
        command = subparsers.add_parser(name, help=text)
        command.set_defaults(handler=handler)
        command.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
        command.add_argument("--run-id", default=os.environ.get("GITHUB_RUN_ID", ""))
        command.add_argument("--attempt", type=int, default=int(os.environ.get("GITHUB_RUN_ATTEMPT") or 1))
        command.add_argument("--api", default=os.environ.get("GITHUB_API_URL", "https://api.github.com"))
        if mac:
            command.add_argument("--total", type=int, required=True)
            command.add_argument("--zip", type=Path, required=True)
            command.add_argument("--source-sha", required=True)
            command.add_argument("--github-output", type=Path)
        return command

    next_parser = run_command("next-part", cmd_next_part, "choose the next part for this Mac to claim", mac=True)
    next_parser.add_argument("--unit", type=lambda text: int(text) if text else None, default=None,
                             help="claim this part of the unit tests, not a part of the scenarios")
    next_parser.add_argument("--worker", type=int, required=True, help="0 is the build Mac, helpers count from 1")
    next_parser.add_argument("--state", type=Path, required=True, help="what this Mac tried so far")
    next_parser.add_argument("--claimed", default="", help="outcome of the upload of the last chosen claim")
    next_parser.add_argument("--claim-file", type=Path, required=True)
    open_parser = run_command("open-parts", cmd_open_parts, "is there a part nobody has claimed?", mac=True)
    open_parser.add_argument("--fail", action="store_true", help="exit 1 when there is")
    build_parser = run_command("wait-for-build", cmd_wait_for_build, "wait until the build job has stored the app")
    build_parser.add_argument("--mac", action="store_true", help="wait only until GitHub gave the build job a Mac")
    build_parser.add_argument("--once", action="store_true", help="look once and exit 0 when it can still come")
    build_parser.add_argument("--github-output", type=Path, help="gets built=true once the app is stored")
    evidence_parser = run_command("wait-for-evidence", cmd_wait_for_evidence,
                                  "wait for the parts other Macs still work on")
    evidence_parser.add_argument("--total", type=int, required=True)
    evidence_parser.add_argument("--archive", required=True, help="first 12 digits of the app archive's SHA-256")
    evidence_parser.add_argument("--source-sha", required=True)
    evidence_parser.add_argument("--minutes", type=int, default=55)

    def unit_command(name, handler, text):
        command = subparsers.add_parser(name, help=text)
        command.set_defaults(handler=handler)
        command.add_argument("--part", type=int, choices=UNIT_PARTS, required=True)
        command.add_argument("--source-sha", required=True)
        command.add_argument("--output", type=Path, required=True, help="evidence folder of the part")
        return command

    unit_parser = unit_command("run-unit", cmd_run_unit, "run one stage of a unit test part and record it")
    unit_parser.add_argument("--stage", required=True)
    unit_parser.add_argument("--script", type=Path, default=ROOT / "scripts" / "macos-unit-tests.sh")
    result_parser = unit_command("unit-result", cmd_unit_result, "say how a unit test part ended")
    result_parser.add_argument("--github-output", type=Path, required=True)
    result_parser.add_argument("--github-env", type=Path)

    args = parser.parse_args(argv)
    if hasattr(args, "handler"):
        return args.handler(args)
    if args.command == "plan":
        return cmd_plan(args)
    if args.command == "run-shard":
        return cmd_run_shard(args)
    if args.command == "aggregate":
        return cmd_aggregate(args)
    if args.command == "classify-jobs":
        return cmd_classify_jobs(args)
    raise AssertionError(f"Unhandled command {args.command}")


if __name__ == "__main__":
    raise SystemExit(main())
