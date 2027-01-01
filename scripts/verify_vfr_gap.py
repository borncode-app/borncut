"""Edge check on the real VFR clip: shots that start inside a frame gap and end inside a frame gap.

Uses the largest gap of `Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4` (frame 1673 at 32.0860 s,
next frame 1674 at 32.5767 s, 0.4907 s gap).

Shot A = [32.20, 33.20): starts 0.114 s into the gap -> output frames before the next real frame
must hold frame 1673; frame 23 onward follow the source from 32.5767.
Shot B = [31.50, 32.30): ends 0.214 s into the gap -> output frames from the gap start to the end
must hold the last real frame (1673 at 32.0860).

Development tool only.
"""
import json
import os
import subprocess
import sys

FPS = 60


def run(cmd, **kw):
    return subprocess.run(cmd, check=True, **kw)


def gray_frame(path, t, w=64, h=36):
    raw = run(["ffmpeg", "-v", "error", "-ss", f"{t:.4f}", "-i", path, "-frames:v", "1", "-vf",
               f"scale={w}:{h}", "-pix_fmt", "gray", "-f", "rawvideo", "pipe:1"], capture_output=True).stdout
    return raw


def decode_all(path, w=64, h=36):
    raw = run(["ffmpeg", "-v", "error", "-i", path, "-vf", f"scale={w}:{h}", "-pix_fmt", "gray",
               "-f", "rawvideo", "pipe:1"], capture_output=True).stdout
    size = w * h
    return [raw[i:i + size] for i in range(0, len(raw), size)]


def mad(a, b):
    return sum(abs(x - y) for x, y in zip(a, b)) / len(a)


def write_project(work_dir, source, duration, size, shots):
    os.makedirs(work_dir, exist_ok=True)
    project = {
        "schema": 1, "name": "vfr-gap",
        "files": [{
            "id": "f1", "path": os.path.abspath(source), "name": os.path.basename(source),
            "duration": duration, "size": size, "width": 1920, "height": 1080, "fps": 52.74,
            "has_audio": True, "game": "apex", "game_source": "filename", "analyzed_by": None,
        }],
        "events": [],
        "shots": [{
            "id": f"s{i + 1}", "source": "f1", "start": s, "end": e, "detected_in": s, "detected_out": e,
            "kind": "manual", "reason": f"gap check {i + 1}", "score": 1.0, "enabled": True,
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
    path = os.path.join(work_dir, "gap.json")
    with open(path, "w", encoding="utf-8") as f:
        json.dump(project, f, indent=1)
    return path


def main():
    source, cli, work = sys.argv[1], sys.argv[2], sys.argv[3]
    duration = float(subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", source],
                                    capture_output=True, text=True, check=True).stdout.strip())
    shots = [(32.20, 33.20), (31.50, 32.30)]
    frames = [round(e * FPS) - round(s * FPS) for s, e in shots]
    project = write_project(work, source, duration, os.path.getsize(source), shots)
    out_dir = os.path.join(work, "out")
    proc = subprocess.run([cli, "render", project, "--out", out_dir, "--youtube", "--encoder", "x264"],
                          capture_output=True, text=True)
    sys.stdout.write(proc.stdout)
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        raise SystemExit("render failed")
    output = os.path.join(out_dir, [f for f in os.listdir(out_dir) if f.endswith(".mp4")][0])
    decoded = decode_all(output)
    print(f"shots {shots} -> frames {frames} (total {sum(frames)}); decoded {len(decoded)}")
    info = run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=nb_frames,duration",
                "-of", "default=nw=1", output], capture_output=True, text=True).stdout
    print(info.strip().replace("\n", " | "))
    ok = len(decoded) == sum(frames)

    before_gap = gray_frame(source, 32.0800)   # frame 1673 at 32.0860 (last before the gap)
    after_gap = gray_frame(source, 32.5700)    # frame 1674 at 32.5767 (first after the gap)
    a_start = 0                                # shot A occupies output 0..59
    b_start = frames[0]                        # shot B occupies output 60..107
    checks = [
        ("A frame 0 (start inside gap) holds pre-gap frame", decoded[a_start + 0], before_gap),
        ("A frame 22 (last held frame) holds pre-gap frame", decoded[a_start + 22], before_gap),
        ("A frame 23 (first real frame after gap)", decoded[a_start + 23], after_gap),
        ("B frame 35 (last real frame before gap end)", decoded[b_start + 35], before_gap),
        ("B frame 40 (tail inside gap holds pre-gap frame)", decoded[b_start + 40], before_gap),
        ("B frame 47 (last frame holds pre-gap frame)", decoded[b_start + 47], before_gap),
    ]
    for label, got, want in checks:
        d = mad(got, want)
        verdict = "ok" if d < 6.0 else "MISMATCH"
        print(f"  {label}: MAD {d:.2f} -> {verdict}")
        if d >= 6.0:
            ok = False
    # A frame 29 (0.1 s after the gap's next frame) must differ from the held frame and follow time.
    later = gray_frame(source, 32.5760 + (29 - 23) / FPS)
    d_later = mad(decoded[a_start + 29], later)
    print(f"  A frame 29 vs source frame at 32.6767: MAD {d_later:.2f}")
    if d_later > 6.0:
        ok = False
    print("VFR GAP CHECK:", "PASS" if ok else "FAIL")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()

