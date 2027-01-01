"""Builds a small synthetic variable-frame-rate clip with timestamp gaps, white flash frames
and 880 Hz beeps placed at the same timeline times. Writes <out>/vfr.mp4 and <out>/plan.json.

The picture is produced as 360 CFR frames and its timestamps are then stretched with gaps (all
gaps are multiples of 1/60 s so they are exact in the video timebase). The audio is synthesized
directly on the stretched timeline.

Requires Python 3.10+ and ffmpeg on PATH (development tool only).

Usage: python scripts/make_vfr_fixture.py <out_dir>
"""
import json
import math
import os
import struct
import subprocess
import sys
import wave

W, H = 320, 180
FPS = 60.0
FRAMES = 360
# Extra seconds inserted before the given frame index (creates irregular timestamps).
GAPS_BEFORE = {76: 0.30, 151: 0.30, 221: 0.30, 261: 0.50, 301: 0.15, 331: 0.25}
# Frame indices rendered as a white flash frame.
FLASH_FRAMES = [30, 100, 180, 240, 280, 320]
# One extra beep without a flash.
AUDIO_ONLY_BEEP_FRAME = 60
BEEP_SECONDS = 0.08
BEEP_HZ = 880.0


def frame_times():
    times = []
    shift = 0.0
    for i in range(FRAMES):
        shift += GAPS_BEFORE.get(i, 0.0)
        times.append(i / FPS + shift)
    return times


def write_wav(path, duration, beeps):
    rate = 48000
    total = int(round(duration * rate))
    samples = [0.0] * total
    for start in beeps:
        first = int(round(start * rate))
        count = int(round(BEEP_SECONDS * rate))
        fade = int(0.004 * rate)
        for j in range(count):
            idx = first + j
            if idx >= total:
                break
            env = 1.0
            if j < fade:
                env = j / fade
            elif j > count - fade:
                env = max(0.0, (count - j) / fade)
            samples[idx] += 0.8 * env * math.sin(2 * math.pi * BEEP_HZ * j / rate)
    with wave.open(path, "wb") as f:
        f.setnchannels(1)
        f.setsampwidth(2)
        f.setframerate(rate)
        f.writeframes(b"".join(struct.pack("<h", int(max(-1.0, min(1.0, s)) * 32767)) for s in samples))


def main():
    out_dir = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "vfr-fixture")
    os.makedirs(out_dir, exist_ok=True)
    times = frame_times()
    span = times[-1] + 1.0 / FPS  # end of the last frame

    flashes = [{"frame": i, "time": times[i]} for i in FLASH_FRAMES]
    beep_times = [times[i] for i in FLASH_FRAMES] + [times[AUDIO_ONLY_BEEP_FRAME]]
    wav = os.path.join(out_dir, "beeps.wav")
    write_wav(wav, span + 0.40, beep_times)

    # Cumulative gap expression in 1/60-second ticks; exact because every gap is a multiple of 1/60.
    terms = []
    for index, gap in GAPS_BEFORE.items():
        ticks = round(gap * 60)
        terms.append(f"{ticks}*gte(N,{index})")
    setpts = "PTS+" + "+".join(terms)

    normal = bytes([16]) * (W * H)
    white = bytes([235]) * (W * H)
    raw = b"".join(white if i in FLASH_FRAMES else normal for i in range(FRAMES))

    out_mp4 = os.path.join(out_dir, "vfr.mp4")
    cmd = [
        "ffmpeg", "-y", "-hide_banner", "-loglevel", "error",
        "-f", "rawvideo", "-pix_fmt", "gray", "-s", f"{W}x{H}", "-r", "60", "-i", "pipe:0",
        "-i", wav,
        "-map", "0:v:0", "-map", "1:a:0",
        "-vf", f"setpts='{setpts}'",
        "-fps_mode", "passthrough",
        # No B-frames: with PTS jumps a B-frame reorder makes DTS continuous while PTS jumps
        # around, which breaks container seeking. A regular keyframe interval keeps it realistic.
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "14", "-pix_fmt", "yuv420p",
        "-bf", "0", "-g", "60", "-keyint_min", "60", "-sc_threshold", "0",
        "-c:a", "aac", "-b:a", "160k", "-ar", "48000", "-ac", "2",
        "-movflags", "+faststart", out_mp4,
    ]
    subprocess.run(cmd, input=raw, check=True)

    plan = {
        "file": out_mp4,
        "frames": FRAMES,
        "span": span,
        "avg_fps": FRAMES / span,
        "width": W,
        "height": H,
        "frame_times": times,
        "flashes": flashes,
        "beeps": [
            {"time": t, "label": "audio+flash" if k < len(FLASH_FRAMES) else "audio-only"}
            for k, t in enumerate(beep_times)
        ],
        "gaps_before": {str(k): v for k, v in GAPS_BEFORE.items()},
    }
    with open(os.path.join(out_dir, "plan.json"), "w", encoding="utf-8") as f:
        json.dump(plan, f, indent=1)
    print(f"wrote {out_mp4}: {FRAMES} frames, span {span:.3f} s, avg {FRAMES / span:.2f} fps, {len(FLASH_FRAMES)} flashes, {len(beep_times)} beeps")


if __name__ == "__main__":
    main()
