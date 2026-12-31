#!/usr/bin/env python3
"""The playback-quality gate passes a good player and refuses each kind of bad one (#673).

Synthetic logs and sound for playback-quality.py; a stand-in player, sound server and judge for
measure-playback-quality.sh; a stand-in player smoke for smoke-linux-playback-quality.sh.
"""
import array
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
JUDGE = SCRIPTS / "playback-quality.py"
RATE = 48000
SECOND = 1_000_000_000
START = 5 * SECOND


class Judged(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="okp-quality-")
        self.addCleanup(directory.cleanup)
        self.work = Path(directory.name)

    def judge(self, *arguments):
        done = subprocess.run([sys.executable, "-B", JUDGE, *map(str, arguments)],
                              capture_output=True, text=True)
        self.assertIn(done.returncode, (0, 1), done.stderr)
        defects = [line for line in done.stdout.splitlines()
                   if line.startswith(("video: ", "audio: "))]
        self.assertEqual(done.returncode, 1 if defects else 0, done.stdout)
        return "\n".join(defects)


class VideoTests(Judged):
    def video(self, times, *options, flags=1, hwdec="no", tail=b""):
        """The defects of a 4 s window with a frame at each of `times` (seconds)."""
        log = self.work / "presentation.jsonl"
        records = [{"event": "gtk-render-timing", "phase": "render-return",
                    "monotonic_ns": START + round(t * SECOND),
                    "details": {"frame_flags": flags}} for t in times]
        records.append({"event": "playback", "monotonic_ns": START + SECOND,
                        "hwdec_current": hwdec})
        log.write_bytes("".join(json.dumps(r) + "\n" for r in records).encode() + tail)
        return self.judge("video", log, START, START + 4 * SECOND, "--source-fps", 60,
                          "--min-fps", 45, "--max-gap-ms", 300, *options)

    steady = [n / 60 for n in range(240)]

    def test_steady_60_fps_passes(self):
        self.assertEqual(self.video(self.steady), "")

    def test_a_line_the_writer_has_not_finished_is_left_out(self):
        self.assertEqual(self.video(self.steady, tail=b'{"event": "gtk-ren'), "")

    def test_low_rate_fails(self):
        self.assertIn("25.0 new frames a second", self.video([n / 25 for n in range(100)]))

    def test_stall_fails_at_a_good_average_rate(self):
        defects = self.video([t for t in self.steady if not 1 <= t < 1.6])
        self.assertIn("no new frame for 6", defects)
        self.assertNotIn("a second", defects)

    def test_stall_at_either_edge_fails(self):
        for frames in ([t for t in self.steady if t >= 0.6],
                       [t for t in self.steady if t < 3.4]):
            self.assertIn("no new frame for", self.video(frames))

    def test_repaints_of_an_old_frame_do_not_count(self):
        for flags in (0, None, 1 | 2, 1 | 4):
            with self.subTest(flags=flags):
                self.assertIn("0.0 new frames", self.video(self.steady, flags=flags))

    def test_frames_outside_the_window_do_not_count(self):
        self.assertIn("0.0 new frames", self.video([t + 4 for t in self.steady]))

    def test_more_frames_than_the_clip_has_fails(self):
        self.assertIn("from a 60 fps clip", self.video([n / 120 for n in range(480)]))

    def test_hardware_decoding_is_checked_on_request(self):
        wanted = ("--require-hwdec", "vaapi")
        self.assertEqual(self.video(self.steady, *wanted, hwdec="vaapi"), "")
        for decoder in ("no", None, "vaapi-copy", "nvdec"):
            with self.subTest(decoder=decoder):
                self.assertIn(f"expected vaapi decoding, the player reported {decoder or 'no'}",
                              self.video(self.steady, *wanted, hwdec=decoder))

    def test_decoder_that_changes_or_is_not_reported_fails(self):
        for records in ([], ["vaapi", "no"]):
            with self.subTest(records=records):
                extra = "".join(json.dumps({"event": "playback", "monotonic_ns": START + 9,
                                            "hwdec_current": name}) + "\n" for name in records)
                log = self.work / "decoders.jsonl"
                log.write_text(extra)
                self.assertIn("expected vaapi decoding", self.judge(
                    "video", log, START, START + SECOND, "--source-fps", 60, "--min-fps", 0,
                    "--max-gap-ms", 5000, "--require-hwdec", "vaapi"))

    def test_cpu_time_that_is_not_a_measurement_is_refused(self):
        log = self.work / "empty.jsonl"
        log.touch()
        for options in (["--cpu-seconds", "0"], ["--cpu-seconds", "nan"], []):
            with self.subTest(options=options):
                done = subprocess.run(
                    [sys.executable, "-B", JUDGE, "video", log, "0", "9", "--source-fps", "60",
                     "--min-fps", "0", "--max-gap-ms", "9", "--max-cpu-cores", "1", *options],
                    capture_output=True, text=True)
                self.assertEqual(done.returncode, 2, done.stdout)

    def test_cpu_ceiling(self):
        limit = ("--max-cpu-cores", 1.5, "--cpu-seconds")
        self.assertEqual(self.video(self.steady, *limit, 4), "")
        self.assertIn("2.50 CPU cores", self.video(self.steady, *limit, 10))


def tone(seconds=2.0, frequency=1000, amplitude=4096):
    return [round(amplitude * math.sin(2 * math.pi * frequency * n / RATE))
            for n in range(round(seconds * RATE))]


def write_stereo_capture(path, left, right, skip=b""):
    samples = array.array("h", [v for pair in zip(left, right) for v in pair])
    if sys.byteorder == "big":
        samples.byteswap()
    path.write_bytes(skip + samples.tobytes())


class AudioTests(Judged):
    def audio(self, left, right=None, skip=b"", seconds=2):
        right = left if right is None else right
        capture = self.work / "capture.raw"
        write_stereo_capture(capture, left, right, skip)
        return self.judge("audio", capture, "--seconds", seconds, "--skip-bytes", len(skip))

    def test_clean_tone_passes(self):
        self.assertEqual(self.audio(tone()), "")

    def test_tone_may_start_at_any_phase(self):
        self.assertEqual(self.audio(tone(2.1)[13:]), "")

    def test_sound_before_the_window_is_left_out(self):
        self.assertEqual(self.audio(tone(), skip=bytes(9600)), "")

    def test_silence_fails(self):
        self.assertIn("left channel silent at 0.00-2.00 s", self.audio([0] * 2 * RATE))

    def test_one_dead_channel_fails(self):
        defects = self.audio(tone(), [0] * 2 * RATE)
        self.assertIn("right channel silent", defects)
        self.assertNotIn("left", defects)

    def test_dropout_fails(self):
        sound = tone()
        sound[48000:52800] = [0] * 4800
        self.assertIn("silent at 1.00-1.10 s", self.audio(sound))

    def test_short_dropout_fails(self):
        sound = tone()
        sound[48000:48240] = [0] * 240  # 5 ms
        self.assertIn("not a clean 1000 Hz tone at 1.00-1.02 s", self.audio(sound))

    def test_repeating_submillisecond_dropouts_fail(self):
        clean = tone(8)
        sound = clean.copy()
        for start in range(10, len(sound), 960):
            sound[start:start + 12] = [0] * 12  # 0.25 ms per block, 100 ms in total
        defects = self.audio(clean, sound, seconds=8)
        self.assertIn("right channel zero-sample dropout", defects)
        self.assertNotIn("left channel", defects)

    def test_short_dropout_crossing_block_boundary_fails(self):
        sound = tone()
        sound[954:966] = [0] * 12
        self.assertIn("left channel zero-sample dropout", self.audio(sound))

    def test_lost_samples_fail(self):
        sound = tone(2.1)
        del sound[48000:48010]
        self.assertIn("lost or repeated samples at 1.00-1.02 s", self.audio(sound))

    def test_wrong_tone_fails(self):
        for frequency in (500, 990, 1050):
            with self.subTest(frequency=frequency):
                self.assertIn("1000 Hz tone", self.audio(tone(frequency=frequency)))

    def test_noise_over_the_tone_fails(self):
        noisy = [a + b for a, b in zip(tone(), tone(frequency=3000, amplitude=1000))]
        self.assertIn("not a clean", self.audio(noisy))

    def test_clipping_fails(self):
        loud = [max(-32768, min(32767, v)) for v in tone(amplitude=60000)]
        self.assertIn("channel clipped in", self.audio(loud))

    def test_wrong_level_fails(self):
        self.assertIn("level -24.1 dBFS, expected -21.1", self.audio(tone(amplitude=2896)))

    def test_short_capture_fails(self):
        self.assertIn("captured 1.50 s", self.audio(tone(1.5)))
        self.assertIn("captured 1.90 s", self.audio(tone(1.9)))
        self.assertIn("captured 0.00 s", self.audio([]))

    def test_dip_and_swell_fail_though_the_average_is_close(self):
        for gain, level in ((0.126, -39.1), (0.8, -23.0), (1.3, -18.8)):
            with self.subTest(gain=gain):
                sound = tone()
                sound[48000:57600] = [round(v * gain) for v in sound[48000:57600]]
                self.assertIn(f"level {level} dBFS, expected -21.1, at 1.00-1.20 s",
                              self.audio(sound))

    def test_known_blind_spot_whole_periods(self):
        """Written down in the help: delete this test when the clip's sound can show it."""
        sound = tone(2.1)
        del sound[48000:48048]
        self.assertEqual(self.audio(sound), "")


def script(path, text):
    path.write_text("#!/usr/bin/env bash\n" + text)
    path.chmod(0o755)


class MeasureTests(unittest.TestCase):
    """measure-playback-quality.sh with a busy process for a player and a scripted judge."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="okp quality ")
        self.addCleanup(directory.cleanup)
        self.work = Path(directory.name)
        self.evidence = self.work / "evidence"
        self.evidence.mkdir()
        (self.work / "present.jsonl").write_text("{}\n")
        shutil.copy(SCRIPTS / "measure-playback-quality.sh", self.work)
        tools = self.work / "tools"
        tools.mkdir()
        (self.work / "playback-quality.py").write_text(
            "import os, sys\n"
            "kind = sys.argv[1]\n"
            "print(os.environ.get('SAY_' + kind, 'measured=1'))\n"
            "sys.exit(int(os.environ.get('EXIT_' + kind, '0')))\n")
        real_sleep = shutil.which("sleep")
        script(tools / "sleep", f"exec {real_sleep} 0.05\n")
        script(tools / "swaymsg",
               'echo "{\\"app_id\\": \\"com.befeast.okplayer\\", \\"pid\\": $PLAYER}"\n')
        script(tools / "parec", 'head -c "${CAPTURE:-200000}" /dev/zero\n'
                                f'[[ -n "${{PAREC_ENDS:-}}" ]] || exec {real_sleep} 30\n')
        script(tools / "pactl", """case "$*" in
  "list short sink-inputs") [[ -n "${NO_STREAM:-}" ]] || printf '7\\tstream\\n' ;;
  set-sink-input-mute*) echo "$*" >>"$MUTED" ;;
  *json*) if [[ -s "$MUTED" && -z "${STAYS_LOUD:-}" ]]; then m=true; else m=false; fi
          echo "[{\\"mute\\": $m}]" ;;
esac
""")
        self.player = subprocess.Popen([sys.executable, "-c", "while True: pass"])
        self.addCleanup(self.player.wait)
        self.addCleanup(self.player.kill)

    def measure(self, **settings):
        environment = {**os.environ, "PATH": f"{self.work / 'tools'}:{os.environ['PATH']}",
                       "PLAYER": str(self.player.pid), "MUTED": str(self.work / "muted"),
                       "OKP_SMOKE_QUALITY": "software", "OKP_SMOKE_CONTROL": "",
                       "OKP_PRESENT_LOG": str(self.work / "present.jsonl"), **settings}
        done = subprocess.run([self.work / "measure-playback-quality.sh", self.evidence],
                              env=environment, capture_output=True, text=True, timeout=60)
        return done.returncode, done.stdout

    def not_measured(self, reason, **settings):
        code, output = self.measure(**settings)
        self.assertEqual(code, 3, output)
        self.assertIn("Could not measure playback quality: " + reason, output)

    def test_good_playback(self):
        code, output = self.measure()
        self.assertEqual((code, output), (0, "measured=1\nmeasured=1\n"))

    def test_both_defects_are_named(self):
        code, output = self.measure(EXIT_video="1", SAY_video="video: slow",
                                    EXIT_audio="1", SAY_audio="audio: silent")
        self.assertEqual(code, 1)
        self.assertIn("Playback quality (software) FAILED: video: slow;audio: silent", output)

    def test_a_player_that_is_gone_is_not_a_pass(self):
        self.player.kill()
        self.player.wait()
        self.not_measured("the CPU time of the player is not readable")

    def test_a_process_that_uses_no_cpu_is_not_the_player(self):
        idle = subprocess.Popen([shutil.which("sleep"), "60"])
        self.addCleanup(idle.wait)
        self.addCleanup(idle.kill)
        self.not_measured("the player used no CPU time", PLAYER=str(idle.pid))

    def test_a_report_that_cannot_be_written_is_not_a_pass(self):
        (self.evidence / "quality.txt").mkdir()
        self.not_measured("")

    def test_a_missing_presentation_log_is_not_a_pass(self):
        self.not_measured("", OKP_PRESENT_LOG=str(self.work / "missing"))

    def test_a_judge_that_crashes_is_not_a_defect(self):
        self.not_measured("the video check broke off", EXIT_video="1", SAY_video="Traceback")
        self.not_measured("the audio check ended with status 2", EXIT_audio="2")

    def test_a_recorder_without_sound_or_that_ends_early(self):
        self.not_measured("the recorder delivers no samples", CAPTURE="0")
        self.not_measured("the recorder ended early", PAREC_ENDS="1")

    def test_muted_control_needs_a_confirmed_mute(self):
        self.assertIn("control: ", self.measure(OKP_SMOKE_CONTROL="muted")[1])
        (self.work / "muted").unlink()
        self.not_measured("the player has no stream", OKP_SMOKE_CONTROL="muted", NO_STREAM="1")
        self.not_measured("the sound server did not mute", OKP_SMOKE_CONTROL="muted",
                          STAYS_LOUD="1")

    def test_stalled_control_stops_the_player_and_lets_it_go_on(self):
        code, output = self.measure(OKP_SMOKE_CONTROL="stalled")
        self.assertEqual(code, 0, output)
        self.assertIn("control: the player was stopped", output)
        state = Path(f"/proc/{self.player.pid}/stat").read_text().rpartition(")")[2].split()[0]
        self.assertNotEqual(state, "T")


class SmokeStartTests(unittest.TestCase):
    def test_a_wrong_mode_leaves_no_folder_behind(self):
        with tempfile.TemporaryDirectory(prefix="okp-quality-") as directory:
            done = subprocess.run(
                [SCRIPTS / "smoke-linux-appimage.sh", __file__, __file__, f"{directory}/evidence"],
                env={**os.environ, "TMPDIR": directory, "OKP_SMOKE_QUALITY": "best"},
                capture_output=True, text=True)
            self.assertEqual(done.returncode, 2, done.stderr)
            self.assertEqual(os.listdir(directory), [])

    def test_temporary_folder_with_a_space(self):
        """PulseAudio splits module arguments and PULSE_SERVER at spaces."""
        with tempfile.TemporaryDirectory(prefix="okp quality ") as directory:
            work = Path(directory)
            tools, scratch = work / "tools", work / "scratch"
            tools.mkdir()
            scratch.mkdir()
            script(tools / "sway", f"""exec {sys.executable} -c '
import os, socket, time
for name in ("wayland-1", "sway-ipc.1.sock"):
    os.chdir(os.environ["XDG_RUNTIME_DIR"])
    socket.socket(socket.AF_UNIX).bind(name)
time.sleep(30)'
""")
            script(tools / "pulseaudio", 'printf "%s\\n" "$@" >"$SEEN/arguments"\n')
            script(tools / "pactl", '[[ -s "$SEEN/arguments" ]] && echo okp_smoke\n')
            script(tools / "dbus-run-session",
                   'echo "${PULSE_SERVER-unset}|$PULSE_RUNTIME_PATH" >"$SEEN/client"\n')
            done = subprocess.run(
                [SCRIPTS / "smoke-linux-appimage.sh", __file__, __file__, work / "evidence"],
                env={**os.environ, "PATH": f"{tools}:{os.environ['PATH']}", "SEEN": str(work),
                     "TMPDIR": str(scratch), "PULSE_SERVER": "elsewhere",
                     "OKP_SMOKE_QUALITY": "software"},
                capture_output=True, text=True, timeout=60)
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            self.assertNotIn(str(scratch), (work / "arguments").read_text())
            server, folder = (work / "client").read_text().strip().split("|")
            self.assertEqual(server, "unset")
            self.assertTrue(folder.startswith(str(scratch)), folder)
            self.assertEqual(os.listdir(scratch), [])


# Plays the part of smoke-linux-appimage.sh: OUTCOME_<part> says how it ends.
SMOKE = r"""#!/usr/bin/env bash
part="$(basename "$3")"
echo "$part ${OKP_SMOKE_QUALITY} ${OKP_SMOKE_CONTROL:-none}" >>"$CALLS"
[[ -s "$2" ]] || exit 9
[[ -z "$OKP_SMOKE_CONTROL" || -n "${NOT_INJECTED:-}" ]] || echo "control: injected"
name="OUTCOME_${part//-/_}"
if [[ -n "${ONCE:-}" && "$(grep -c "^$part " "$CALLS")" -gt 1 ]]; then unset "$name"; fi
[[ -n "${!name}" ]] || { echo "presented_fps=57.0"; echo "Observed frames"; exit 0; }
echo "${!name}"
[[ -n "${NOT_JUDGED:-}" ]] || echo "Playback quality (software) FAILED: defects"
exit 1
"""


class GateTests(Judged):
    silent = ("audio: left channel silent at 0.00-8.00 s\n"
              "audio: right channel silent at 0.00-8.00 s")
    refused = {"OUTCOME_control_muted": f"left_peak=0\nright_peak=2\n{silent}",
               "OUTCOME_control_stalled": "video: no new frame for 1010 ms, limit 300 ms"}

    def gate(self, gpu="off", release=False, **outcomes):
        """Exit status, quality-summary.txt and the calls; summary.txt too as the release gate."""
        with tempfile.TemporaryDirectory(prefix="okp-quality-") as directory:
            work = Path(directory)
            shutil.copy(SCRIPTS / "smoke-linux-playback-quality.sh", work)
            for name, text in (("smoke-linux-appimage.sh", SMOKE),
                               ("ffmpeg", '#!/usr/bin/env bash\necho clip >"${@: -1}"\n')):
                (work / name).write_text(text)
                (work / name).chmod(0o755)
            (work / "test.AppImage").touch()
            calls = work / "calls"
            calls.touch()
            environment = {**os.environ, "PATH": f"{work}:{os.environ['PATH']}",
                           "CALLS": str(calls), "OKP_QUALITY_GPU": gpu,
                           **self.refused, **outcomes}
            command = [work / "smoke-linux-playback-quality.sh", work / "test.AppImage",
                       work / "out"]
            if release:
                done = subprocess.run([SCRIPTS / "linux-appimage-release-gate.sh",
                                       "--playback-quality-only", *command],
                                      env=environment, capture_output=True, text=True)
                self.assertTrue((work / "out/summary.txt").exists(), done.stderr)
                return (done.returncode, (work / "out/quality/quality-summary.txt").read_text(),
                        (work / "out/summary.txt").read_text())
            done = subprocess.run(command, env=environment, capture_output=True, text=True)
            summary = work / "out/quality-summary.txt"
            return (done.returncode, summary.read_text() if summary.exists() else done.stderr,
                    calls.read_text().splitlines())

    def test_good_player_passes_and_both_controls_run(self):
        code, summary, calls = self.gate()
        self.assertEqual(code, 0, summary)
        self.assertEqual(calls, ["software software none", "control-muted software muted",
                                 "control-stalled software stalled"])
        self.assertIn("software PASS | presented_fps=57.0", summary)
        self.assertIn("control-muted PASS", summary)
        self.assertIn("hardware SKIP", summary)

    def test_bad_player_fails(self):
        code, summary, _ = self.gate(OUTCOME_software="video: 12.0 new frames a second")
        self.assertEqual(code, 1)
        self.assertIn("software FAIL | Playback quality (software) FAILED", summary)

    def test_one_failure_is_retried_and_named(self):
        code, summary, calls = self.gate(OUTCOME_software="sound", ONCE="1")
        self.assertEqual(code, 0, summary)
        self.assertEqual(calls.count("software software none"), 2)
        self.assertIn("second attempt, the first: Playback quality (software) failED", summary)
        self.assertNotIn(" FAIL", summary)

    def test_a_control_that_passes_fails_the_gate(self):
        for control in ("muted", "stalled"):
            with self.subTest(control=control):
                code, summary, _ = self.gate(**{f"OUTCOME_control_{control}": ""})
                self.assertEqual(code, 1)
                self.assertIn(f"the gate passed a {control} player", summary)

    def test_muted_control_rejects_a_minus_42_dbfs_tone(self):
        quiet = tone(8, amplitude=round(32768 * math.sqrt(2) * 10 ** (-42 / 20)))
        silence = [0] * len(quiet)
        capture = self.work / "capture.raw"
        for left, right in ((quiet, quiet), (quiet, silence), (silence, quiet)):
            with self.subTest(left_peak=max(left), right_peak=max(right)):
                write_stereo_capture(capture, left, right)
                judged = subprocess.run([sys.executable, "-B", JUDGE, "audio", capture,
                                         "--seconds", "8"], capture_output=True, text=True)
                self.assertEqual(judged.returncode, 1, judged.stderr)
                for diagnostic in self.silent.splitlines():
                    self.assertIn(diagnostic, judged.stdout.splitlines())
                code, summary, _ = self.gate(OUTCOME_control_muted=judged.stdout)
                self.assertEqual(code, 1, summary)
                self.assertIn("control-muted FAIL", summary)

    def test_a_control_that_fails_for_another_reason_fails_the_gate(self):
        half = self.silent.splitlines()[0]
        for control, outcomes in {
                "muted": ("audio: captured 0.00 s of sound, expected 8 s", half,
                          self.silent.replace("8.00", "7.60"),
                          "audio: left channel level -24.1 dBFS, expected -21.1"),
                "stalled": ("video: 44.0 new frames a second, expected at least 45",
                            "video: no new frame for 310 ms, limit 300 ms",
                            "audio: left channel silent at 3.10-4.10 s")}.items():
            for outcome in outcomes:
                with self.subTest(control=control, outcome=outcome):
                    if control == "muted":
                        outcome = f"left_peak=0\nright_peak=0\n{outcome}"
                    code, summary, _ = self.gate(**{f"OUTCOME_control_{control}": outcome})
                    self.assertEqual(code, 1)
                    self.assertIn(f"control-{control} FAIL | refused for another reason", summary)

    def test_a_control_that_was_not_injected_or_judged_fails_the_gate(self):
        for missing in ("NOT_INJECTED", "NOT_JUDGED"):
            with self.subTest(missing=missing):
                code, summary, _ = self.gate(**{missing: "1"})
                self.assertEqual(code, 1)
                self.assertIn("control-muted FAIL | not measured", summary)
                self.assertIn("control-stalled FAIL | not measured", summary)

    def test_release_summary_has_only_passes_when_the_gpu_part_is_skipped(self):
        # "required" outside must not reach the smoke: the release container has no GPU.
        code, quality, summary = self.gate(gpu="required", release=True)
        self.assertEqual(code, 0, summary)
        self.assertIn("playback-quality hardware SKIP | OKP_QUALITY_GPU=off", quality)
        self.assertEqual([line.split(" | ")[0] for line in summary.splitlines()],
                         ["playback-quality software PASS", "playback-quality control-muted PASS",
                          "playback-quality control-stalled PASS", "playback-quality PASS"])
        for line in summary.splitlines():
            self.assertRegex(line, r"^.+ PASS(?: |$)")  # what the publisher asks of every line

    def test_release_summary_keeps_a_failure(self):
        code, _, summary = self.gate(release=True, OUTCOME_software="video: slow")
        self.assertEqual(code, 1)
        self.assertIn("playback-quality software FAIL", summary)
        self.assertIn("playback-quality FAIL rc=1", summary)

    def test_unknown_gpu_choice_is_refused(self):
        self.assertEqual(self.gate(gpu="maybe")[0], 2)


if __name__ == "__main__":
    # This file stands in for the AppImage too, and that has to pass its own check first.
    if sys.argv[1:] == ["--self-check"]:
        print("1", "0" * 40, sep="\n")
        sys.exit()
    unittest.main()
