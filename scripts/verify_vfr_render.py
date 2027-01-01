"""Verifies that BornCut renders variable-frame-rate sources by time (no fast playback, A/V sync).

Modes:
  synth <fixture_dir> <cli_exe> <work_dir>
      Renders shots of the synthetic VFR clip from make_vfr_fixture.py and checks every white
      flash frame and every 880 Hz beep against the expected output time.

  real <source_mp4> <cli_exe> <work_dir>
      Renders time-based shots of a real ShadowPlay VFR clip and checks frame counts, duration,
      full decode, and that frames at chosen output times match the source at start + offset
      (time mapping) rather than at the frame-count mapping.

Development tool only: needs ffmpeg/ffprobe on PATH and a release BornCut-cli.exe.
"""
import json
import math
import os
import struct
import subprocess
import sys

FPS = 60


def run(cmd, **kw):
    return subprocess.run(cmd, check=True, **kw)


def probe_video(path):
    out = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
         "stream=width,height,nb_frames,duration,avg_frame_rate,r_frame_rate", "-of", "json", path],
        check=True, capture_output=True, text=True).stdout
    return json.loads(out)["streams"][0]


def probe_audio_duration(path):
    out = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries", "stream=duration,sample_rate,channels",
         "-of", "json", path], check=True, capture_output=True, text=True).stdout
    return json.loads(out)["streams"][0]


def write_project(work_dir, name, file_path, duration, width, height, fps, size, shots):
    os.makedirs(work_dir, exist_ok=True)
    project = {
        "schema": 1,
        "name": name,
        "files": [{
            "id": "f1", "path": os.path.abspath(file_path), "name": os.path.basename(file_path),
            "duration": duration, "size": size, "width": width, "height": height, "fps": fps,
            "has_audio": True, "game": "apex", "game_source": "filename", "analyzed_by": None,
        }],
        "events": [],
        "shots": [{
            "id": f"s{i + 1}", "source": "f1", "start": s, "end": e, "detected_in": s, "detected_out": e,
            "kind": "manual", "reason": f"VFR check {i + 1}", "score": 1.0, "enabled": True,
            "manual": True, "profile": None,
        } for i, (s, e) in enumerate(shots)],
        "group_enabled": {"apex": True, "valorant": True, "unknown": True},
        "music": None,
        "export": {
            "montage_mode": "all", "single_game": "apex", "bitrate_mbps": 12.0, "youtube": True,
            "vertical": False, "discord": False, "discord_mb": 19.0, "timeline": False,
            "timeline_app": "premiere", "copy_media": False, "game_level": 100, "music_level": 80,
            "out_dir": os.path.join(work_dir, "out"),
        },
        "next_id": 50,
    }
    path = os.path.join(work_dir, f"{name}.json")
    with open(path, "w", encoding="utf-8") as f:
        json.dump(project, f, indent=1)
    return path


def render(cli_exe, project_path, work_dir):
    out_dir = os.path.join(work_dir, "out")
    proc = subprocess.run(
        [cli_exe, "render", project_path, "--out", out_dir, "--youtube", "--encoder", "x264"],
        capture_output=True, text=True)
    sys.stdout.write(proc.stdout)
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        raise SystemExit("render failed")
    files = [f for f in os.listdir(out_dir) if f.endswith(".mp4")]
    if len(files) != 1:
        raise SystemExit(f"expected one output, got {files}")
    return os.path.join(out_dir, files[0])


def decode_gray_small(output, w=32, h=18):
    raw = run(["ffmpeg", "-v", "error", "-i", output, "-vf", f"scale={w}:{h}", "-pix_fmt", "gray",
               "-f", "rawvideo", "pipe:1"], capture_output=True).stdout
    size = w * h
    return [raw[i:i + size] for i in range(0, len(raw), size)]


def decode_audio_mono(output, rate=48000):
    raw = run(["ffmpeg", "-v", "error", "-i", output, "-vn", "-f", "s16le", "-ac", "1", "-ar", str(rate),
               "pipe:1"], capture_output=True).stdout
    return struct.unpack(f"<{len(raw) // 2}h", raw[: (len(raw) // 2) * 2])


def beep_onsets(samples, rate=48000, window=0.005, threshold=1500):
    step = int(rate * window)
    env = []
    for i in range(0, len(samples) - step + 1, step):
        chunk = samples[i:i + step]
        env.append(math.sqrt(sum(v * v for v in chunk) / len(chunk)))
    onsets = []
    quiet_windows = 3
    quiet = quiet_windows
    for k, value in enumerate(env):
        if value > threshold:
            if quiet >= quiet_windows:
                onsets.append(k * window)
            quiet = 0
        else:
            quiet += 1
    return onsets


def verify_synth(fixture_dir, cli_exe, work_dir):
    plan = json.load(open(os.path.join(fixture_dir, "plan.json"), encoding="utf-8"))
    src = plan["file"]
    duration = plan["span"]
    shots = [(0.25, 1.25), (1.5, 2.6), (3.2, 5.4), (5.6, 6.3), (6.6, 7.8)]
    frames = [round(e * FPS) - round(s * FPS) for s, e in shots]
    total_frames = sum(frames)
    project = write_project(work_dir, "synth", src, duration, plan["width"], plan["height"],
                            round(plan["avg_fps"], 2), os.path.getsize(src), shots)
    output = render(cli_exe, project, work_dir)

    print(f"shots {shots} -> frames {frames} total {total_frames} ({total_frames / FPS:.3f} s)")
    v = probe_video(output)
    a = probe_audio_duration(output)
    print(f"output video: {v['width']}x{v['height']} {v['avg_frame_rate']} fps nb_frames={v['nb_frames']} duration={v['duration']}")
    print(f"output audio: {a['sample_rate']} Hz {a['channels']} ch duration={a['duration']}")
    ok = True
    if int(v["nb_frames"]) != total_frames or abs(float(v["duration"]) - total_frames / FPS) > 0.002:
        print(f"FAIL: video frames {v['nb_frames']} duration {v['duration']} expected {total_frames} / {total_frames / FPS:.3f}")
        ok = False
    if abs(float(a["duration"]) - total_frames / FPS) > 0.03:
        print(f"FAIL: audio duration {a['duration']} != {total_frames / FPS:.3f}")
        ok = False

    # Flash frames.
    decoded = decode_gray_small(output)
    if len(decoded) != total_frames:
        print(f"FAIL: decoded {len(decoded)} frames, expected {total_frames}")
        ok = False
    bright = [i for i, frame in enumerate(decoded) if sum(frame) / len(frame) > 150]
    cum = 0
    expected_flashes = []
    for (s, e), n in zip(shots, frames):
        for fl in plan["flashes"]:
            if s <= fl["time"] < e:
                expected_flashes.append((cum + round((fl["time"] - s) * FPS), fl["time"], s))
        cum += n
    print(f"flash frames found: {bright}")
    print(f"flash frames expected: {[x[0] for x in expected_flashes]}")
    if len(bright) != len(expected_flashes):
        print("FAIL: flash frame count mismatch")
        ok = False
    for found, (exp, t_src, s) in zip(bright, expected_flashes):
        delta_ms = (found - exp) * 1000 / FPS
        print(f"  source flash {t_src:.3f}s in shot@{s:.2f}s -> output frame {found} (expected {exp}, {delta_ms:+.1f} ms)")
        if abs(found - exp) > 1:
            print("FAIL: flash time mismatch")
            ok = False

    # Beeps.
    samples = decode_audio_mono(output)
    onsets = beep_onsets(samples)
    cum_t = 0.0
    expected_beeps = []
    for (s, e), n in zip(shots, frames):
        for b in plan["beeps"]:
            if s <= b["time"] < e:
                expected_beeps.append((cum_t + (b["time"] - s), b["time"], s, b["label"]))
        cum_t += n / FPS
    print(f"beep onsets found ({len(onsets)}): {[round(o, 3) for o in onsets]}")
    print(f"beep onsets expected ({len(expected_beeps)}): {[round(x[0], 3) for x in expected_beeps]}")
    if len(onsets) != len(expected_beeps):
        print("FAIL: beep count mismatch")
        ok = False
    max_beep_err = 0.0
    for found, (exp, t_src, s, label) in zip(onsets, expected_beeps):
        err = (found - exp) * 1000
        max_beep_err = max(max_beep_err, abs(err))
        print(f"  source beep {t_src:.3f}s ({label}) in shot@{s:.2f}s -> output {found:.3f}s expected {exp:.3f}s ({err:+.1f} ms)")
        if abs(err) > 35:
            print("FAIL: beep time mismatch")
            ok = False
    # Relative flash/beep offset inside the output for the beeps that share a flash.
    flash_times = [i / FPS for i in bright]
    for onset, (exp, t_src, s, label) in zip(onsets, expected_beeps):
        if label == "audio+flash":
            nearest = min(flash_times, key=lambda t: abs(t - onset))
            print(f"  A/V offset at source {t_src:.3f}s: beep {onset:.3f}s vs flash {nearest:.3f}s = {(onset - nearest) * 1000:+.1f} ms")
            if abs(onset - nearest) > 0.035:
                print("FAIL: flash and beep drifted apart")
                ok = False
    print("SYNTH VFR CHECK:", "PASS" if ok else "FAIL", f"(max beep error {max_beep_err:.1f} ms)")
    return ok


def extract_gray_frame(path, t, w=64, h=32):
    raw = run(["ffmpeg", "-v", "error", "-ss", f"{t:.4f}", "-i", path, "-frames:v", "1", "-vf", f"scale={w}:{h}",
               "-pix_fmt", "gray", "-f", "rawvideo", "pipe:1"], capture_output=True).stdout
    return raw if len(raw) == w * h else None


def mad(a, b):
    return sum(abs(x - y) for x, y in zip(a, b)) / len(a)


def verify_real(source, cli_exe, work_dir, source_fps):
    size = os.path.getsize(source)
    info = probe_video(source)
    duration = float(info["duration"])
    print(f"source: {info['width']}x{info['height']} r={info['r_frame_rate']} avg={info['avg_frame_rate']} nb_frames={info['nb_frames']} duration={duration}")
    shots = [(5.0, 15.0), (20.0, 34.0), (36.0, round(duration - 0.01, 3))]
    frames = [round(e * FPS) - round(s * FPS) for s, e in shots]
    total_frames = sum(frames)
    project = write_project(work_dir, "real-vfr", source, round(duration, 2), int(info["width"]), int(info["height"]),
                            source_fps, size, shots)
    output = render(cli_exe, project, work_dir)
    v = probe_video(output)
    a = probe_audio_duration(output)
    print(f"shots {shots} -> frames {frames} total {total_frames} ({total_frames / FPS:.3f} s)")
    print(f"output video: {v['width']}x{v['height']} {v['avg_frame_rate']} fps nb_frames={v['nb_frames']} duration={v['duration']}")
    print(f"output audio: {a['sample_rate']} Hz {a['channels']} ch duration={a['duration']}")
    ok = True
    if int(v["nb_frames"]) != total_frames or abs(float(v["duration"]) - total_frames / FPS) > 0.002:
        print("FAIL: frame count or duration")
        ok = False
    if abs(float(a["duration"]) - total_frames / FPS) > 0.03:
        print("FAIL: audio duration")
        ok = False
    decode = subprocess.run(["ffmpeg", "-v", "error", "-xerror", "-i", output, "-f", "null", "-"], capture_output=True, text=True)
    print(f"full decode exit: {decode.returncode}")
    if decode.returncode != 0:
        ok = False

    # Time mapping: output time T inside shot k should show the source frame at start + offset.
    cum = 0.0
    avg = source_fps
    for (s, e), n in zip(shots, frames):
        for offset in (2.0, 6.0, 9.5):
            if offset >= e - s - 0.2:
                continue
            out_time = cum + offset
            out_frame = extract_gray_frame(output, out_time)
            mapped_time = s + offset
            count_time = s + offset * (60.0 / avg)  # what a frame-count cut would show at this output time
            src_time = extract_gray_frame(source, mapped_time)
            src_count = extract_gray_frame(source, count_time)
            if out_frame is None or src_time is None:
                print("FAIL: could not extract frames")
                ok = False
                continue
            d_time = mad(out_frame, src_time)
            d_count = mad(out_frame, src_count) if src_count is not None else float("nan")
            verdict = "time-mapped" if d_time < d_count else "FRAME-COUNT-LIKE"
            print(f"  shot [{s:.1f},{e:.1f}] output {out_time:.2f}s (offset {offset:.1f}s): MAD vs source@{mapped_time:.2f}s = {d_time:.2f}, vs frame-count source@{count_time:.2f}s = {d_count:.2f} -> {verdict}")
            if not (d_time < d_count):
                ok = False
        cum += n / FPS
    print("REAL VFR CHECK:", "PASS" if ok else "FAIL")
    return ok


def main():
    mode = sys.argv[1]
    if mode == "synth":
        ok = verify_synth(sys.argv[2], sys.argv[3], sys.argv[4])
    elif mode == "real":
        ok = verify_real(sys.argv[2], sys.argv[3], sys.argv[4], float(sys.argv[5]) if len(sys.argv) > 5 else 52.74)
    else:
        raise SystemExit("mode must be synth or real")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
