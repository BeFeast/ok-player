#!/usr/bin/env python3
"""Judge how smoothly a player played a test clip: frame rate, and the tone it sent out.

  playback-quality.py video LOG FROM_NS UNTIL_NS --source-fps FPS --min-fps FPS --max-gap-ms MS
                      [--cpu-seconds S] [--max-cpu-cores N] [--require-hwdec NAME]
      LOG is an OKP_PRESENT_LOG. A frame counts when libmpv handed the GTK surface a new one
      (MPV_RENDER_FRAME_INFO_PRESENT without REDRAW or REPEAT), so a surface that repaints a
      frozen picture shows no frames. The gap includes the edges of the window.
      --require-hwdec takes mpv's exact hwdec-current name, for the whole window. The gate asks
      for "vaapi". "vaapi-copy" decodes on the GPU too, but copies every frame back to memory;
      the player's own policy avoids it for that, so here it is a defect. So is "nvdec": the gate
      picks its GPU by a VA-API probe.

  playback-quality.py audio CAPTURE --seconds S [--skip-bytes N] [--tone HZ] [--level DBFS]
      CAPTURE is raw s16le 48 kHz stereo. Both channels must carry the pure tone at its level
      in every 20 ms, without silence, clipping, or a jump in phase (lost or repeated samples),
      and the capture must last the whole S seconds.
      Blind spot: a pure tone looks the same after whole periods are cut out or repeated. At
      1 kHz these are multiples of 48 samples (1 ms), and near misses of up to 2 samples. A
      silence-filled dropout is flagged from 8 consecutive zero samples on either channel,
      including across 20 ms block boundaries.

Prints one "name=value" line per measurement and one "video: ..." or "audio: ..." line per
defect. Exit 0: no defect. Exit 1: defects. Exit 2: usage.
"""
import argparse
import array
import json
import math
import sys

RATE = 48000
CHANNELS = 2
BLOCK = 960  # 20 ms: a whole number of periods for any tone that is a multiple of 50 Hz
PRESENT, REDRAW, REPEAT = 1, 2, 4
FULL_SCALE = 32768
CLIPPED = 32700
LEVEL_TOLERANCE_DB = 1.0
SILENCE_BELOW_LEVEL_DB = 20.0
MIN_PURITY = 0.98
MAX_PHASE_STEP = 0.3  # radians; 2.3 samples at 1 kHz
MIN_ZERO_RUN = 8  # A normal zero crossing of the 1 kHz gate tone is at most 2 samples.


def read_log(path):
    records = []
    with open(path, "rb") as log:
        for line in log:
            if line.endswith(b"\n"):  # the writer may be inside its last line
                records.append(json.loads(line))
    return records


def judge_video(args):
    start, end = args.from_ns, args.until_ns
    seconds = (end - start) / 1e9
    window = [r for r in read_log(args.log) if start <= r.get("monotonic_ns", -1) < end]
    frames = []
    for record in window:
        if record.get("event") == "gtk-render-timing" and record.get("phase") == "render-return":
            flags = record["details"].get("frame_flags") or 0
            if flags & PRESENT and not flags & (REDRAW | REPEAT):
                frames.append(record["monotonic_ns"])
    fps = len(frames) / seconds
    edges = [start, *frames, end]
    gap_ms = max(b - a for a, b in zip(edges, edges[1:])) / 1e6
    playback = [r for r in window if r.get("event") == "playback"]
    decoders = sorted({r.get("hwdec_current") or "no" for r in playback})
    print(f"source_fps={args.source_fps:g}")
    print(f"presented_fps={fps:.1f}")
    print(f"longest_frame_gap_ms={gap_ms:.1f}")
    print(f"hwdec={','.join(decoders) or 'unknown'}")

    defects = []
    if fps < args.min_fps:
        defects.append(f"{fps:.1f} new frames a second, expected at least {args.min_fps:g}")
    if fps > args.source_fps * 1.1:
        defects.append(f"{fps:.1f} new frames a second from a {args.source_fps:g} fps clip")
    if gap_ms > args.max_gap_ms:
        defects.append(f"no new frame for {gap_ms:.0f} ms, limit {args.max_gap_ms:g} ms")
    if args.require_hwdec and decoders != [args.require_hwdec]:
        defects.append(f"expected {args.require_hwdec} decoding, "
                       f"the player reported {', '.join(decoders) or 'nothing'}")
    if args.cpu_seconds is not None:
        cores = args.cpu_seconds / seconds
        print(f"cpu_cores={cores:.2f}")
        if args.max_cpu_cores is not None and cores > args.max_cpu_cores:
            defects.append(f"the player used {cores:.2f} CPU cores, limit {args.max_cpu_cores:g}")
    return defects


def decibels(rms):
    return 20 * math.log10(max(rms, 1e-3) / FULL_SCALE)


def spans(blocks):
    """"0.02-0.10 s" for runs of consecutive block numbers, the first few only."""
    runs = []
    for block in blocks:
        if runs and block == runs[-1][1]:
            runs[-1][1] = block + 1
        else:
            runs.append([block, block + 1])
    step = BLOCK / RATE
    text = ", ".join(f"{a * step:.2f}-{b * step:.2f} s" for a, b in runs[:5])
    return text + (f" and {len(runs) - 5} more" if len(runs) > 5 else "")


def longest_zero_run(samples):
    longest = run = 0
    for sample in samples:
        if sample == 0:
            run += 1
            longest = max(longest, run)
        else:
            run = 0
    return longest


def judge_channel(name, samples, args):
    cosine = [math.cos(2 * math.pi * args.tone * n / RATE) for n in range(BLOCK)]
    sine = [math.sin(2 * math.pi * args.tone * n / RATE) for n in range(BLOCK)]
    silent, impure, jumps, uneven = [], [], [], {}
    energy = 0
    previous = None
    for index in range(len(samples) // BLOCK):
        block = samples[index * BLOCK:(index + 1) * BLOCK]
        power = sum(v * v for v in block)
        energy += power
        block_level = decibels(math.sqrt(power / BLOCK))
        if block_level < args.level - SILENCE_BELOW_LEVEL_DB:
            silent.append(index)
            previous = None
            continue
        if abs(block_level - args.level) > LEVEL_TOLERANCE_DB:
            uneven[index] = block_level
        real = sum(map(float.__mul__, map(float, block), cosine))
        imaginary = sum(map(float.__mul__, map(float, block), sine))
        if 2 * (real * real + imaginary * imaginary) / (BLOCK * power) < MIN_PURITY:
            impure.append(index)
        phase = math.atan2(imaginary, real)
        if previous is not None:
            step = math.remainder(phase - previous, 2 * math.pi)
            if abs(step) > MAX_PHASE_STEP:
                jumps.append(index)
        previous = phase
    level = decibels(math.sqrt(energy / len(samples)))
    peak = max(max(samples), -min(samples))
    clipped = sum(abs(v) >= CLIPPED for v in samples)
    print(f"{name}_level_dbfs={level:.2f}")
    print(f"{name}_peak={peak}")

    defects = []
    if silent:
        defects.append(f"{name} channel silent at {spans(silent)}")
    zero_run = longest_zero_run(samples)
    if zero_run >= MIN_ZERO_RUN:
        defects.append(f"{name} channel zero-sample dropout (longest run: {zero_run} samples)")
    if impure:
        defects.append(f"{name} channel is not a clean {args.tone:g} Hz tone at {spans(impure)}")
    if jumps:
        defects.append(f"{name} channel lost or repeated samples at {spans(jumps)}")
    if clipped:
        defects.append(f"{name} channel clipped in {clipped} samples")
    if uneven:
        worst = max(uneven.values(), key=lambda value: abs(value - args.level))
        defects.append(f"{name} channel level {worst:.1f} dBFS, expected {args.level:.1f}, "
                       f"at {spans(uneven)}")
    return defects


def judge_audio(args):
    with open(args.capture, "rb") as capture:
        capture.seek(args.skip_bytes - args.skip_bytes % (2 * CHANNELS))
        wanted = round(args.seconds * RATE) * 2 * CHANNELS
        data = capture.read(wanted)
    samples = array.array("h")
    samples.frombytes(data[:len(data) - len(data) % (2 * CHANNELS)])
    if sys.byteorder == "big":
        samples.byteswap()
    captured = len(samples) / CHANNELS / RATE
    print(f"captured_s={captured:.2f}")
    if len(data) < wanted:
        return [f"captured {captured:.2f} s of sound, expected {args.seconds:g} s"]
    return [defect for number, name in enumerate(("left", "right"))
            for defect in judge_channel(name, samples[number::CHANNELS], args)]


def main():
    parser = argparse.ArgumentParser(usage=__doc__)
    kinds = parser.add_subparsers(dest="kind", required=True)
    video = kinds.add_parser("video")
    video.add_argument("log")
    video.add_argument("from_ns", type=int)
    video.add_argument("until_ns", type=int)
    video.add_argument("--source-fps", type=float, required=True)
    video.add_argument("--min-fps", type=float, required=True)
    video.add_argument("--max-gap-ms", type=float, required=True)
    video.add_argument("--cpu-seconds", type=float)
    video.add_argument("--max-cpu-cores", type=float)
    video.add_argument("--require-hwdec", metavar="NAME")
    audio = kinds.add_parser("audio")
    audio.add_argument("capture")
    audio.add_argument("--seconds", type=float, required=True)
    audio.add_argument("--skip-bytes", type=int, default=0)
    audio.add_argument("--tone", type=float, default=1000)
    # The clip's tone has an amplitude of 1/8 of full scale.
    audio.add_argument("--level", type=float, default=20 * math.log10(0.125 / math.sqrt(2)))
    args = parser.parse_args()
    if args.kind == "video" and args.until_ns <= args.from_ns:
        parser.error("the window is empty")
    if args.kind == "video":
        if args.cpu_seconds is None:
            if args.max_cpu_cores is not None:
                parser.error("--max-cpu-cores needs --cpu-seconds")
        elif not (math.isfinite(args.cpu_seconds) and args.cpu_seconds > 0):
            parser.error("--cpu-seconds must be a positive number: a playing player uses CPU time")
    defects = judge_video(args) if args.kind == "video" else judge_audio(args)
    for defect in defects:
        print(f"{args.kind}: {defect}")
    return 1 if defects else 0


if __name__ == "__main__":
    sys.exit(main())
