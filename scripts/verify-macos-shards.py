#!/usr/bin/env python3
"""Plan, execute, and aggregate sharded macOS 2x verification runs."""
import argparse
from dataclasses import asdict, dataclass
from datetime import datetime, timezone
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent.parent
# 3 shards fit in a single parallel wave inside GitHub's 5 concurrent macOS runners on
# public repos even while 1-2 other PRs or main builds run, avoiding wave-2 queueing and
# GitHub's 15-minute macos-26 runner acquisition timeout. The 30-minute job limit
# includes setup, retries and evidence upload.
DEFAULT_SHARD_COUNT = 3
DEFAULT_TASK_SECONDS = 25.0
ESTIMATED_TASK_SECONDS = {
    # Per-attempt planning allowances from run 50222053731, rounded up to 5s.
    # These include failed attempts. Series did not start, so reserve a minute
    # as for the other library scenarios. Replace with successful timings later.
    "jellyfin-history": 60.0,
    "unified-copies": 50.0,
    "unified-finder": 35.0,
    "unified-folders": 30.0,
    "unified-history": 40.0,
    "unified-jellyfin-tools": 340.0,
    "unified-libraries": 60.0,
    "unified-queue": 20.0,
    "unified-series": 60.0,
    "unified-shelf": 20.0,
    "background-launch": 85.0,
    "playback-cadence": 75.0,
    "media-information": 32.0,
    "media-information-negative": 40.0,
}
SINGLE_REF_PREFIX = "mac-ci/verify/"
# A single-scenario ref may ask for back-to-back repeats on the same build
# (mac-ci/verify/<scenario>/repeat-5/<tag>) to prove a flaky scenario stable.
MAX_SINGLE_REPEATS = 10

# Measured wall-clock durations (seconds) from GitHub-hosted macos-26 runs 45588777327
# (de6bb4ee, 84 tasks = 2087.8 s), 45609589489 (9db8d416, M10 chapters/bookmarks),
# 45651512752 (0ee655d7, M28 replay cache), and 45689939187 (403d3bc5, M17 seek/A-B;
# 96 tasks = 2531.8 s serial).
MEASURED_TASK_SECONDS = {
    # Median successful attempt times from runs 50196095892, 50213833862
    # and 50222053731 where available. Exclude time spent on failed retries.
    "karaoke-history": 58.0,
    "karaoke-history-negative": 78.4,
    "karaoke-live-progress": 67.9,
    "karaoke-live-progress-negative": 89.0,
    "karaoke-service-settings": 42.3,
    "karaoke-service-settings-negative": 48.3,
    "karaoke-stems": 82.8,
    "karaoke-stems-negative": 71.8,
    "karaoke-vocal-blend": 75.2,
    "karaoke-vocal-blend-negative": 74.9,
    "settings-audio": 9.9,
    "settings-audio-negative": 17.3,
    "settings-updates-route": 45.1,
    "settings-updates-route-negative": 43.8,
    "updates-status": 130.9,
    "osc-status-negative": 63.6,
    "osc-status": 63.5,
    "subtitle-lift": 57.2,
    "lyrics-lookup": 56.1,
    "lyrics-lookup-negative": 55.9,
    "queue-modes-m3u": 55.9,
    "subtitle-lift-negative": 53.5,
    "queue-modes-m3u-negative": 52.4,
    "osc-idle-and-pins": 51.6,
    "subtitle-switcher-negative": 49.2,
    "subtitle-switcher": 49.1,
    "subtitle-extended": 38.0,
    "subtitle-extended-negative": 38.0,
    "settings-subtitles": 42.0,
    "settings-subtitles-negative": 40.0,
    "settings-video": 33.0,
    "settings-video-negative": 26.0,
    "settings-advanced": 38.0,
    "settings-advanced-negative": 38.0,
    "settings-shortcuts": 25.0,
    "settings-shortcuts-negative": 25.0,
    "history-page-negative": 48.3,
    "open-youtube": 48.0,
    "osc-seek-and-ab-negative": 47.6,
    "capture-export-clip-negative": 49.1,
    "capture-export-clip": 47.4,
    "updates-status-negative": 47.4,
    "queue-single": 47.2,
    "osc-idle-and-pins-negative": 46.6,
    "osc-seek-and-ab": 46.5,
    "settings-integration-negative": 46.5,
    "chapter-thumbnails-negative": 46.2,
    "queue-single-negative": 46.1,
    "integration-replay-cache": 45.6,
    "chapter-thumbnails": 45.5,
    "open-youtube-negative": 45.1,
    "open-direct-url": 43.8,
    "welcome-resume-shelf-negative": 43.8,
    "integration-replay-cache-negative": 43.4,
    "feedback-dialog": 42.3,
    "open-direct-url-negative": 41.7,
    "settings-integration": 40.8,
    "audio-switcher": 35.8,
    "welcome-resume-shelf": 34.8,
    "audio-switcher-negative": 34.7,
    "history-page": 31.2,
    "welcome-return": 27.5,
    "window-chrome": 27.5,
    "welcome-return-negative": 26.8,
    "compact-music-negative": 25.6,
    "capture-clean-and-subtitled": 25.0,
    "save-online-video": 35.0,
    "save-online-video-negative": 35.0,
    "compact-music": 24.7,
    "command-keyboard": 23.8,
    "queue-show": 21.6,
    "command-keyboard-negative": 20.7,
    "command-companion-space": 12.0,
    "command-companion-space-negative": 22.0,
    "capture-clean-and-subtitled-negative": 20.0,
    "window-chrome-negative": 19.8,
    "queue-show-negative": 19.6,
    "ok-player-links-negative": 19.5,
    "settings-shell-appearance": 18.5,
    "context-idle-and-playback": 18.4,
    "bookmarks-negative": 18.1,
    "osc-volume-speed-negative": 18.1,
    "window-float": 17.3,
    "compact-mini-floor": 17.2,
    "osc-layout": 17.2,
    "osc-volume-speed": 17.1,
    "osc-volume-reset": 17.0,
    "osc-volume-reset-negative": 22.0,
    "compact-mini-floor-negative": 17.0,
    "bookmarks": 16.8,
    "window-fullscreen": 16.3,
    "window-float-negative": 16.0,
    "osc-layout-negative": 15.4,
    "lyrics-sidecar-negative": 15.4,
    "context-idle-and-playback-negative": 15.4,
    "queue-edit": 15.1,
    "queue-clear": 10.0,
    "queue-clear-negative": 12.0,
    "settings-shell-appearance-negative": 14.8,
    "lyrics-sidecar": 14.0,
    "welcome-private-and-drop-negative": 13.4,
    "history-privacy-retention": 12.7,
    "window-fullscreen-negative": 12.5,
    "open-files-folders": 12.3,
    "queue-edit-negative": 12.1,
    "settings-playback": 11.9,
    "history-privacy-retention-negative": 11.5,
    "chapters-panel-negative": 10.8,
    "about-identity-negative": 10.3,
    "chapters-panel": 10.1,
    "chapters-interval-markers": 9.0,
    "chapters-interval-markers-negative": 10.0,
    "about-identity": 9.6,
    "window-fit": 9.6,
    "open-files-folders-negative": 9.3,
    "window-fit-negative": 8.7,
    "open-drag-drop": 8.6,
    "compact-mini": 8.5,
    "open-drag-drop-negative": 8.5,
    "about-geometry-negative": 8.1,
    "settings-playback-negative": 7.8,
    "about-geometry": 7.6,
    "about-first-activation": 8.0,
    "about-first-activation-negative": 8.0,
    "window-drag": 14.0,
    "window-drag-negative": 14.0,
    "welcome-private-and-drop": 7.5,
    "compact-mini-negative": 7.3,
    "integration-browser-and-companion-negative": 7.1,
    "integration-browser-and-companion": 6.4,
    "history-remove-trash-clear": 6.4,
    "welcome-first-run-negative": 6.4,
    "welcome-first-run": 6.3,
    "ok-player-links": 6.0,
    "system-media-controls": 5.7,
    "system-media-controls-negative": 5.2,
    "system-repeat-shuffle": 6.0,
    "system-repeat-shuffle-negative": 14.0,
    "history-remove-trash-clear-negative": 5.1,
    "tagged-sidecars": 5.0,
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


def run_verifier_task(verifier_cmd, task, source_sha, archive, task_output):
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
    ) as process:
        assert process.stdout is not None
        for line in process.stdout:
            sys.stdout.write(line)
            sys.stdout.flush()
            lines.append(line)
        actual_exit = process.wait()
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

    records = []
    shard_ok = True
    for task in assigned:
        print(f"\n==> [{args.shard}/{args.total}] {task.task_id} "
              f"(est {task.estimated_seconds:.1f}s, expect exit {task.expected_exit})", flush=True)
        task_output = verify_root / task.output_name
        attempts = 0
        total_elapsed = 0.0
        prior_attempts = []
        while True:
            attempts += 1
            actual_exit, elapsed, verdict_status = run_verifier_task(
                verifier, task, args.source_sha, args.zip, task_output,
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
    finished = [job for job in jobs
                if job.get("name") != bridge.AGGREGATE_JOB and job.get("status") == "completed"]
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
    # missing receipt or shard below: name it first (#1226).
    if args.jobs_json and Path(args.jobs_json).is_file():
        bridge = load_bridge(root)
        jobs, annotations = read_recorded_jobs(args.jobs_json)
        diagnosis = classify_earlier_jobs(bridge, jobs, annotations, args.source_sha)
        if diagnosis:
            errors[:0] = [line for line in diagnosis.lines if line.startswith("Cause:")]

    if args.build_result != "success":
        errors.append(f"Build job did not succeed (result={args.build_result})")

    manifests = []
    seen_shards = set()
    shard_dirs = discover_shard_dirs(args.shards_dir) if args.shards_dir else []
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

    summary_lines = [
        f"source_sha={args.source_sha}",
        f"mode={mode}",
        f"build_result={args.build_result}",
        f"verify_result={args.verify_result}",
        f"shards_collected={len(manifests)}",
    ]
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
    run_parser.add_argument("--error-retries", type=int, default=1,
                            help="max retries for transient harness errors (exit 2) in matrix mode")

    agg_parser = subparsers.add_parser("aggregate", help="merge build and shard artifacts and validate completeness")
    agg_parser.add_argument("--root", type=Path, default=ROOT)
    agg_parser.add_argument("--mode", default="matrix")
    agg_parser.add_argument("--expected-shards", type=int, default=0)
    agg_parser.add_argument("--source-sha", required=True)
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

    args = parser.parse_args(argv)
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
