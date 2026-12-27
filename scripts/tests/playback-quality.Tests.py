#!/usr/bin/env python3
"""The playback-quality gate passes a good player and refuses each kind of bad one (#673).

Synthetic logs and sound for playback-quality.py; a stand-in player smoke for the verdicts of
smoke-linux-playback-quality.sh.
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
        self.assertEqual(self.video(self.steady, "--require-hwdec", hwdec="vaapi"), "")
        for decoder in ("no", None):
            self.assertIn("expected hardware decoding",
                          self.video(self.steady, "--require-hwdec", hwdec=decoder))

    def test_cpu_ceiling(self):
        limit = ("--max-cpu-cores", 1.5, "--cpu-seconds")
        self.assertEqual(self.video(self.steady, *limit, 4), "")
        self.assertIn("2.50 CPU cores", self.video(self.steady, *limit, 10))


def tone(seconds=2.0, frequency=1000, amplitude=4096):
    return [round(amplitude * math.sin(2 * math.pi * frequency * n / RATE))
            for n in range(round(seconds * RATE))]


class AudioTests(Judged):
    def audio(self, left, right=None, skip=b""):
        right = left if right is None else right
        samples = array.array("h", [v for pair in zip(left, right) for v in pair])
        if sys.byteorder == "big":
            samples.byteswap()
        capture = self.work / "capture.raw"
        capture.write_bytes(skip + samples.tobytes())
        return self.judge("audio", capture, "--seconds", 2, "--skip-bytes", len(skip))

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
        self.assertIn("captured 0.00 s", self.audio([]))


# Plays the part of smoke-linux-appimage.sh: OUTCOME_<part> says how it ends.
SMOKE = r"""#!/usr/bin/env bash
part="$(basename "$3")"
echo "$part ${OKP_SMOKE_QUALITY} ${OKP_SMOKE_CONTROL:-none}" >>"$CALLS"
[[ -s "$2" ]] || exit 9
[[ -z "$OKP_SMOKE_CONTROL" ]] || echo "control: injected"
name="OUTCOME_${part//-/_}"
if [[ -n "${ONCE:-}" && "$(grep -c "^$part " "$CALLS")" -gt 1 ]]; then unset "$name"; fi
[[ -n "${!name}" ]] || { echo "presented_fps=57.0"; echo "Observed frames"; exit 0; }
echo "${!name}"
exit 1
"""


class GateTests(unittest.TestCase):
    refused = {"OUTCOME_control_muted": "audio: left channel silent",
               "OUTCOME_control_stalled": "video: no new frame for 1000 ms"}

    def gate(self, gpu="off", **outcomes):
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
            done = subprocess.run([work / "smoke-linux-playback-quality.sh",
                                   work / "test.AppImage", work / "out"],
                                  env=environment, capture_output=True, text=True)
            summary = work / "out/quality-summary.txt"
            return (done.returncode, summary.read_text() if summary.exists() else done.stderr,
                    calls.read_text().splitlines())

    def test_good_player_passes_and_both_controls_run(self):
        code, summary, calls = self.gate()
        self.assertEqual(code, 0, summary)
        self.assertEqual(calls, ["software software none", "control-muted software muted",
                                 "control-stalled software stalled"])
        self.assertIn("software PASS | presented_fps=57.0", summary)
        self.assertIn("hardware SKIP", summary)

    def test_bad_player_fails(self):
        code, summary, _ = self.gate(OUTCOME_software="video: 12.0 new frames a second")
        self.assertEqual(code, 1)
        self.assertIn("software FAIL | video: 12.0 new frames", summary)

    def test_one_failure_is_retried_and_named(self):
        code, summary, calls = self.gate(OUTCOME_software="sound FAILED", ONCE="1")
        self.assertEqual(code, 0, summary)
        self.assertEqual(calls.count("software software none"), 2)
        self.assertIn("second attempt, the first: sound failED", summary)
        self.assertNotIn(" FAIL", summary)

    def test_a_control_that_passes_fails_the_gate(self):
        for control in ("muted", "stalled"):
            with self.subTest(control=control):
                code, summary, _ = self.gate(**{f"OUTCOME_control_{control}": ""})
                self.assertEqual(code, 1)
                self.assertIn(f"the gate passed a {control} player", summary)

    def test_a_control_that_fails_for_another_reason_fails_the_gate(self):
        code, summary, _ = self.gate(OUTCOME_control_muted="Expected playback to begin")
        self.assertEqual(code, 1)
        self.assertIn("control-muted FAIL | no audio defect found", summary)

    def test_unknown_gpu_choice_is_refused(self):
        self.assertEqual(self.gate(gpu="maybe")[0], 2)


if __name__ == "__main__":
    unittest.main()
