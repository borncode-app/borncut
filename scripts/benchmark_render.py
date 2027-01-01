"""Fixed render benchmark for BornCut: wall time, speed, RAM, CPU, GPU, disk and stages.

Usage:
  python scripts/benchmark_render.py --project <json> --label <name> [--encoder auto|nvenc|x264]
      [--targets youtube[,vertical,discord:19]] [--runs 3] [--cli dist/BornCut-cli.exe]
      [--out-root <dir>] [--json <path>] [--md <path>] [--sample-ms 100] [--cooldown 1]
      [--timeout 3600] [--bitrate <Mbps>] [--keep-outputs] [--allow-busy]

Runs `<cli> render <project> --out <run_dir> --encoder <encoder>` with explicit target flags
(which override the project's targets and disable timeline/copy-media) for N runs. Each run
gets a fresh output folder under `<out-root>/<safe label>/runs/run-N`; that folder is deleted
after its stats are recorded unless --keep-outputs. CLI stdout+stderr go to
`<out-root>/<safe label>/logs/run-N-cli.log`; the JSON tail keeps the last 2000 characters.

Per run
-------
* Wall time: perf_counter from just before spawning the CLI to process exit; speed x realtime
  is the expected montage duration / wall seconds. Expected duration mirrors
  verify_render_sync.py's load_cuts: included shots only (enabled, raw span >= 0.10 s, known
  source, enabled group), clamp_range, frames = max(1, end_frame - start_frame), frames / 60.
* Process tree: psutil tree sampling (CLI + recursive children, default 100 ms). Total RAM
  peaks are sampled snapshot sums; CLI/FFmpeg peaks are sampled group sums. Single-process
  peaks combine memory_info().peak_wset / peak_pagefile (when present) with sampled rss/private
  maxima. `private` falls back to `vms` (labelled) if psutil lacks the attribute.
* CPU: accumulated per-pid CPU deltas (exited children keep their last counters) / wall =
  average cores; percentage of all logical cores = average cores / logical CPUs * 100. System
  CPU is psutil.cpu_percent(interval=None) sampled with the process tree (peak recorded).
* GPU: nvidia-smi in a background thread about every 200 ms (baseline before launch), querying
  memory.used, memory.total, utilization.gpu, utilization.memory, utilization.encoder,
  utilization.decoder. nvidia-smi units are MiB; all reported GPU memory is decimal MB
  (MiB * 1.048576). Missing nvidia-smi or N/A values become null. delta = peak used - baseline.
* Temp disk: top-level `.borncut-tmp-*` entries in the run folder sampled about every 250 ms
  (recursive size for directories); leftovers are reported and expected to be gone after exit.
  Write bytes are per-process io_counters().write_bytes deltas summed over CLI + FFmpeg.
* Stages: each FFmpeg child's cmdline is read once and classified. `chunk` = video encode
  chunk (output `.mov` with -/filter_complex; a single-pass encode `.mp4` with the same
  flag is also counted here so small montages do not land in verify), `mux` = -f concat,
  else `verify` (metadata probe/full decode). Stage seconds are sums of observed child
  lifetimes; uncovered = max(0, wall - sum); chunk overlap is reported separately.
* Outputs: files directly in the run folder (no `.borncut-tmp-*`), Done lines in the CLI log
  (completed outputs, actual encoder, attempts), exit code, timeout/tree kill, and log tail.

Validation: a run is OK only when it did not time out, exited 0, has the expected number of
Done lines and output files (targets x montages), and left no `.borncut-tmp-*` entries.
All memory/disk values use MB = 1,000,000 bytes. Exit code 0 when every run is OK, 1 otherwise.
"""

import argparse
import json
import math
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

try:
    import psutil
except ImportError:
    sys.exit("error: this script needs psutil (pip install psutil)")

FPS = 60
MIN_SHOT_SECONDS = 0.10
MB = 1_000_000.0
MIB_TO_MB = 1.048576
GPU_POLL_SEC = 0.2
TEMP_POLL_SEC = 0.25
LOG_TAIL_CHARS = 2000
STAGE_KEYS = ("chunk", "mux", "verify")
GAME_SLUGS = {"apex": "apex-legends", "valorant": "valorant", "unknown": "unknown"}
GAME_ORDER = ("apex", "valorant", "unknown")

GPU_QUERY_CMD = [
    "nvidia-smi",
    "--query-gpu=memory.used,memory.total,utilization.gpu,utilization.memory,"
    "utilization.encoder,utilization.decoder",
    "--format=csv,noheader,nounits",
]
DONE_RE = re.compile(
    r"^Done:\s+(?P<output>.+)\s+\((?P<size>[^()]*)\)\s+with\s+(?P<encoder>\S+)\s+in\s+"
    r"(?P<attempts>\d+)\s+attempt(?:s)?\s*$"
)
ENCODER_RE = re.compile(r"^Encoder:\s*(?P<encoder>[^|]+?)\s*\|")


def _hidden_flags():
    if os.name == "nt":
        return getattr(subprocess, "CREATE_NO_WINDOW", 0)
    return 0


def iso_utc(epoch=None):
    moment = datetime.fromtimestamp(epoch, tz=timezone.utc) if epoch is not None else datetime.now(timezone.utc)
    return moment.isoformat(timespec="seconds").replace("+00:00", "Z")


def round_num(value, digits=3):
    if value is None:
        return None
    try:
        value = float(value)
    except (TypeError, ValueError):
        return None
    if not math.isfinite(value):
        return None
    rounded = round(value, digits)
    return 0.0 if rounded == 0 else rounded


def to_mb(value):
    return round_num(value / MB, 3) if value is not None else None


def format_rate(value):
    """Mirror render.rs format_rate: 12, 12.5, 19 (trim trailing zeros)."""
    if abs(value - round(value)) < 1e-9:
        return str(int(round(value)))
    return f"{value:.2f}".rstrip("0").rstrip(".")


def safe_label(label):
    cleaned = re.sub(r'[<>:"/\\|?*\x00-\x1f]', "_", label).strip().rstrip(". ")
    return cleaned or "bench"


# ---------------------------------------------------------------------------
# Project duration mirror (native/crates/core model.rs, render.rs, verify_render_sync.py)
# ---------------------------------------------------------------------------

def seconds_to_frames(seconds):
    """Mirror core seconds_to_frames: non-finite -> 0, else round(max(0, s) * 60)."""
    if not math.isfinite(seconds):
        return 0
    return int(math.floor(max(seconds, 0.0) * FPS + 0.5))


def clamp_range(start, end, source_duration):
    """Mirror core clamp_range: clamp into 0..duration keeping >= 0.10 s when possible."""
    duration = max(source_duration, 0.0)
    min_span = min(MIN_SHOT_SECONDS, duration)
    if math.isfinite(start):
        start = min(max(start, 0.0), max(duration - min_span, 0.0))
    elif math.copysign(1.0, start) < 0.0:
        start = 0.0
    else:
        start = max(duration - min_span, 0.0)
    if math.isfinite(end):
        end = min(max(end, min(start + min_span, duration)), duration)
    elif math.copysign(1.0, end) < 0.0:
        end = min(start + min_span, duration)
    else:
        end = duration
    return start, end


def load_project_plan(project_path):
    """Load the project and resolve included cuts/montages like the renderer and load_cuts."""
    try:
        with open(project_path, encoding="utf-8") as f:
            project = json.load(f)
    except (OSError, ValueError) as exc:
        raise SystemExit(f"error: cannot read project {project_path}: {exc}")
    if not isinstance(project, dict):
        raise SystemExit(f"error: project {project_path} is not a JSON object")

    export = project.get("export") or {}
    mode = export.get("montage_mode", "all")
    if mode not in ("all", "one_game", "per_game"):
        raise SystemExit(f"error: unsupported export.montage_mode {mode!r}")

    files = {}
    for file in project.get("files") or []:
        if isinstance(file, dict) and file.get("id") is not None:
            files[file["id"]] = file
    groups = project.get("group_enabled") or {}

    cuts = []
    for shot in project.get("shots") or []:
        if not isinstance(shot, dict):
            continue
        # Project::shot_included: enabled, raw span >= 0.10 s, known file, group on.
        if not shot.get("enabled", True):
            continue
        try:
            raw_start = float(shot.get("start", 0.0))
            raw_end = float(shot.get("end", 0.0))
        except (TypeError, ValueError):
            continue
        raw_duration = raw_end - raw_start
        if not (raw_duration >= MIN_SHOT_SECONDS):  # NaN compares false, like duration().max(0.0)
            continue
        file = files.get(shot.get("source"))
        if file is None:
            continue
        game = file.get("game") or "unknown"
        if not groups.get(game, True):
            continue
        try:
            source_duration = float(file.get("duration", 0.0) or 0.0)
        except (TypeError, ValueError):
            source_duration = 0.0
        start, end = clamp_range(raw_start, raw_end, source_duration)
        if not (end - start > 0.0):
            continue
        start_frame = seconds_to_frames(start)
        end_frame = seconds_to_frames(end)
        frames = max(1, end_frame - start_frame)
        path = file.get("path") or ""
        name = file.get("name") or os.path.basename(path) or path
        cuts.append({
            "number": len(cuts) + 1,
            "file_id": file.get("id"),
            "path": path,
            "source_name": name,
            "game": game,
            "start_frame": start_frame,
            "end_frame": end_frame,
            "frames": frames,
        })

    if not cuts:
        raise SystemExit("error: project has no included shots")
    for cut in cuts:
        cut["duration"] = cut["frames"] / FPS

    if mode == "all":
        montages = [{"key": "borncut", "cuts": cuts}]
    elif mode == "one_game":
        single = export.get("single_game") or "unknown"
        filtered = [cut for cut in cuts if cut["game"] == single]
        if not filtered:
            raise SystemExit(f"error: project has no included shots for single_game {single!r}")
        montages = [{"key": GAME_SLUGS.get(single, "unknown"), "cuts": filtered}]
    else:
        montages = []
        for game_key in GAME_ORDER:
            filtered = [
                cut for cut in cuts
                if (cut["game"] if cut["game"] in ("apex", "valorant") else "unknown") == game_key
            ]
            if filtered:
                montages.append({"key": GAME_SLUGS[game_key], "cuts": filtered})
        if not montages:
            raise SystemExit("error: project has no included shots for per_game montages")

    rendered_cuts = [cut for montage in montages for cut in montage["cuts"]]
    missing = [cut for cut in rendered_cuts if not cut["path"] or not os.path.isfile(cut["path"])]
    if missing:
        details = "; ".join(
            f"cut {cut['number']} ({cut['source_name']}): {cut['path'] or '<empty path>'}"
            for cut in missing[:5]
        )
        if len(missing) > 5:
            details += f"; ... ({len(missing)} total)"
        raise SystemExit(f"error: included source file is missing on disk: {details}")

    for montage in montages:
        frames = sum(cut["frames"] for cut in montage["cuts"])
        montage["frames"] = frames
        montage["duration_sec"] = frames / FPS
        montage["cut_count"] = len(montage["cuts"])

    plan = {
        "montage_mode": mode,
        "montages": montages,
        "montage_count": len(montages),
        "included_cuts": len(cuts),
        "rendered_cuts": len(rendered_cuts),
        "montage_frames": sum(m["frames"] for m in montages),
        "montage_duration_sec": sum(m["duration_sec"] for m in montages),
    }
    return project, plan


def project_info(plan, targets, logical_cpus):
    return {
        "montage_mode": plan["montage_mode"],
        "montage_count": plan["montage_count"],
        "montages": [
            {"key": m["key"], "cuts": m["cut_count"], "frames": m["frames"],
             "duration_sec": round_num(m["duration_sec"], 3)}
            for m in plan["montages"]
        ],
        "included_cuts": plan["included_cuts"],
        "rendered_cuts": plan["rendered_cuts"],
        "montage_frames": plan["montage_frames"],
        "montage_duration_sec": round_num(plan["montage_duration_sec"], 3),
        "expected_outputs": plan["montage_count"] * len(targets),
        "logical_cpus": logical_cpus,
    }


# ---------------------------------------------------------------------------
# CLI arguments and target flags
# ---------------------------------------------------------------------------

def parse_targets(text, export):
    """Parse youtube[,vertical,discord:MB] into [(kind, discord_mb_or_None), ...]."""
    targets = []
    seen = set()
    for raw in text.split(","):
        item = raw.strip()
        if not item:
            continue
        low = item.lower()
        if low == "youtube":
            kind, mb = "youtube", None
        elif low == "vertical":
            kind, mb = "vertical", None
        elif low == "discord" or low.startswith("discord:"):
            kind = "discord"
            if low == "discord":
                try:
                    mb = float(export.get("discord_mb", 19.0) or 19.0)
                except (TypeError, ValueError):
                    mb = 19.0
            else:
                spec = item.split(":", 1)[1].strip()
                try:
                    mb = float(spec)
                except ValueError:
                    raise ValueError(f"invalid Discord target {item!r}; use discord:<MB>")
            if not math.isfinite(mb) or not (2.0 <= mb <= 2000.0):
                raise ValueError(f"Discord target {item!r}: MB must be between 2 and 2000")
        else:
            raise ValueError(f"unknown target {item!r}; use youtube, vertical, discord:<MB>")
        if kind in seen:
            continue
        seen.add(kind)
        targets.append((kind, mb))
    if not targets:
        raise ValueError("no targets given (use youtube[,vertical,discord:19])")
    return targets


def target_name(target):
    kind, mb = target
    return f"discord:{format_rate(mb)}" if kind == "discord" else kind


def target_flags(targets):
    flags = []
    for kind, mb in targets:
        if kind == "youtube":
            flags.append("--youtube")
        elif kind == "vertical":
            flags.append("--vertical")
        elif kind == "discord":
            flags.extend(["--discord", format_rate(mb)])
    return flags


def build_cli_command(cli_path, project_path, run_dir, encoder, targets, bitrate):
    cmd = [
        str(cli_path), "render", str(project_path), "--out", str(run_dir), "--encoder", encoder,
    ]
    cmd.extend(target_flags(targets))
    if bitrate is not None:
        cmd.extend(["--bitrate", format_rate(bitrate)])
    return cmd


# ---------------------------------------------------------------------------
# Busy check and GPU monitor
# ---------------------------------------------------------------------------

def find_busy_processes():
    busy = []
    for proc in psutil.process_iter(["pid", "name"]):
        name = proc.info.get("name") or ""
        low = name.lower()
        if low in ("ffmpeg.exe", "ffmpeg") or (low.startswith("borncut") and low.endswith(".exe")):
            busy.append(f"{name} (pid {proc.pid})")
    return busy


def _gpu_number(text):
    try:
        value = float(text.strip())
    except (TypeError, ValueError, AttributeError):
        return None
    return value if math.isfinite(value) else None


def query_gpu():
    """Return (sample_dict, error) from one nvidia-smi call; sample memory values are MB."""
    try:
        proc = subprocess.run(
            GPU_QUERY_CMD, capture_output=True, text=True, timeout=10, creationflags=_hidden_flags()
        )
    except FileNotFoundError:
        return None, "nvidia-smi not found"
    except (OSError, subprocess.TimeoutExpired) as exc:
        return None, f"nvidia-smi error: {exc}"
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout or "").strip().replace("\n", " ")
        return None, f"nvidia-smi exit {proc.returncode}: {detail[:200]}"
    for line in proc.stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        parts = [part.strip() for part in line.split(",")]
        if len(parts) < 6:
            continue
        used_mib, total_mib, util_gpu, util_mem, util_enc, util_dec = [_gpu_number(p) for p in parts[:6]]
        if all(v is None for v in (used_mib, total_mib, util_gpu, util_mem, util_enc, util_dec)):
            continue
        return {
            "memory_used_mb": used_mib * MIB_TO_MB if used_mib is not None else None,
            "memory_total_mb": total_mib * MIB_TO_MB if total_mib is not None else None,
            "util_gpu": util_gpu,
            "util_memory": util_mem,
            "util_encoder": util_enc,
            "util_decoder": util_dec,
        }, None
    return None, "nvidia-smi returned no parsable GPU row"


class GpuMonitor(threading.Thread):
    def __init__(self):
        super().__init__(name="gpu-monitor", daemon=True)
        self._stop_event = threading.Event()
        self._lock = threading.Lock()
        self._samples = []
        self.last_error = None

    def run(self):
        while not self._stop_event.is_set():
            started = time.monotonic()
            sample, error = query_gpu()
            if sample is not None:
                with self._lock:
                    self._samples.append(sample)
                self.last_error = None
            else:
                self.last_error = error
                if error == "nvidia-smi not found":
                    break
            elapsed = time.monotonic() - started
            self._stop_event.wait(max(0.02, GPU_POLL_SEC - elapsed))

    def stop(self):
        self._stop_event.set()
        self.join(timeout=12.0)
        with self._lock:
            return list(self._samples)


def _avg(values):
    values = [v for v in values if v is not None]
    return (sum(values) / len(values), max(values)) if values else (None, None)


def summarize_gpu(baseline_sample, baseline_error, samples, monitor_error):
    baseline_mb = baseline_sample.get("memory_used_mb") if baseline_sample else None
    total_mb = baseline_sample.get("memory_total_mb") if baseline_sample else None
    if total_mb is None:
        for sample in samples:
            if sample.get("memory_total_mb") is not None:
                total_mb = sample["memory_total_mb"]
                break
    used_vals = [s["memory_used_mb"] for s in samples if s.get("memory_used_mb") is not None]
    peak_candidates = list(used_vals)
    if baseline_mb is not None:
        peak_candidates.append(baseline_mb)
    peak_mb = max(peak_candidates) if peak_candidates else None
    delta_mb = peak_mb - baseline_mb if peak_mb is not None and baseline_mb is not None else None
    gpu_avg, gpu_max = _avg(s.get("util_gpu") for s in samples)
    mem_avg, mem_max = _avg(s.get("util_memory") for s in samples)
    enc_avg, enc_max = _avg(s.get("util_encoder") for s in samples)
    dec_avg, dec_max = _avg(s.get("util_decoder") for s in samples)
    used_avg = sum(used_vals) / len(used_vals) if used_vals else None
    available = baseline_sample is not None or bool(samples)
    return {
        "gpu_available": available,
        "gpu_samples": len(samples),
        "gpu_baseline_mb": round_num(baseline_mb, 3),
        "gpu_peak_used_mb": round_num(peak_mb, 3),
        "gpu_peak_delta_mb": round_num(delta_mb, 3),
        "gpu_memory_total_mb": round_num(total_mb, 3),
        "gpu_memory_used_avg_mb": round_num(used_avg, 3),
        "gpu_util_avg_pct": round_num(gpu_avg, 2),
        "gpu_util_max_pct": round_num(gpu_max, 2),
        "gpu_memory_util_avg_pct": round_num(mem_avg, 2),
        "gpu_memory_util_max_pct": round_num(mem_max, 2),
        "gpu_encoder_avg_pct": round_num(enc_avg, 2),
        "gpu_encoder_max_pct": round_num(enc_max, 2),
        "gpu_decoder_avg_pct": round_num(dec_avg, 2),
        "gpu_decoder_max_pct": round_num(dec_max, 2),
        "gpu_error": None if available else (monitor_error or baseline_error),
    }


# ---------------------------------------------------------------------------
# Disk, outputs and CLI log parsing
# ---------------------------------------------------------------------------

def temp_disk_bytes(run_dir):
    """Total size of top-level .borncut-tmp-* entries in run_dir (recursive for dirs)."""
    total = 0
    try:
        entries = list(os.scandir(run_dir))
    except OSError:
        return 0
    for entry in entries:
        if not entry.name.startswith(".borncut-tmp-"):
            continue
        try:
            if entry.is_dir(follow_symlinks=False):
                for root, _dirs, files in os.walk(entry.path):
                    for name in files:
                        try:
                            total += os.path.getsize(os.path.join(root, name))
                        except OSError:
                            pass
            else:
                total += entry.stat(follow_symlinks=False).st_size
        except OSError:
            pass
    return total


def scan_run_outputs(run_dir):
    outputs = []
    leftover_temp = []
    try:
        entries = list(os.scandir(run_dir))
    except OSError:
        entries = []
    for entry in entries:
        if entry.name.startswith(".borncut-tmp-"):
            leftover_temp.append(entry.name)
            continue
        try:
            if not entry.is_file(follow_symlinks=False):
                continue
            size = entry.stat(follow_symlinks=False).st_size
        except OSError:
            continue
        outputs.append({
            "name": entry.name,
            "size_bytes": size,
            "size_mb": round_num(size / MB, 3),
        })
    outputs.sort(key=lambda item: item["name"])
    leftover_temp.sort()
    return outputs, leftover_temp


def remove_tree(path):
    for _ in range(5):
        if not path.exists():
            return
        try:
            shutil.rmtree(path)
            return
        except OSError:
            time.sleep(0.2)
    shutil.rmtree(path, ignore_errors=True)


def normalize_encoder(label):
    if not label:
        return None
    text = label.strip()
    low = text.lower()
    if low in ("nvenc", "h264_nvenc"):
        return "NVENC"
    if low in ("x264", "libx264"):
        return "x264"
    return text


def parse_cli_log(text):
    done = []
    failed_lines = []
    encoder_initial = None
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        if encoder_initial is None:
            match = ENCODER_RE.match(line)
            if match:
                encoder_initial = normalize_encoder(match.group("encoder"))
        if line.startswith("Done:"):
            match = DONE_RE.match(line)
            if match:
                done.append({
                    "output": match.group("output").strip(),
                    "size": match.group("size").strip(),
                    "encoder": normalize_encoder(match.group("encoder")),
                    "attempts": int(match.group("attempts")),
                })
        elif line.startswith(("Failed:", "Cancelled:", "Timeline failed:")):
            failed_lines.append(line)
    encoders = []
    for entry in done:
        if entry["encoder"] and entry["encoder"] not in encoders:
            encoders.append(entry["encoder"])
    if not encoders and encoder_initial:
        encoders.append(encoder_initial)
    if len(encoders) == 1:
        actual_encoder = encoders[0]
    elif encoders:
        actual_encoder = "mixed"
    else:
        actual_encoder = None
    attempts = [entry["attempts"] for entry in done]
    return {
        "done": done,
        "done_count": len(done),
        "attempts_total": sum(attempts),
        "attempts_max": max(attempts) if attempts else 0,
        "actual_encoder": actual_encoder,
        "actual_encoders": encoders,
        "encoder_initial": encoder_initial,
        "failed_lines": failed_lines[:10],
    }


# ---------------------------------------------------------------------------
# Process tree tracking
# ---------------------------------------------------------------------------

def classify_ffmpeg(cmdline):
    """chunk = video encode, mux = -f concat, else verify (metadata probe/full decode)."""
    if not cmdline:
        return "unknown"
    args = list(cmdline)
    output = args[-1].lower() if args else ""
    has_script = "-/filter_complex" in args or "-filter_complex_script" in args
    if has_script and output.endswith(".mov"):
        return "chunk"
    for i in range(len(args) - 1):
        if args[i] == "-f" and args[i + 1].lower() == "concat":
            return "mux"
    # Single-pass encode for <= 12 cuts writes attempt-N.mp4 with a filter script; it is the
    # encode stage too (verify commands never carry a filter script).
    if has_script and output.endswith(".mp4"):
        return "chunk"
    return "verify"


class ProcessTracker:
    def __init__(self, root_pid, wall_epoch0):
        self.root_pid = root_pid
        self.wall_epoch0 = wall_epoch0
        self.last_cpu = {}
        self.last_write = {}
        self.cpu_totals = {"cli": 0.0, "ffmpeg": 0.0}
        self.write_totals = {"cli": 0, "ffmpeg": 0}
        self.children = {}
        self.known_pids = {root_pid}
        self.private_fallback_used = False
        self.snapshots = 0
        self.peak_total_ws = 0
        self.peak_total_private = 0
        self.peak_cli_ws = 0
        self.peak_cli_private = 0
        self.peak_ffmpeg_ws = 0
        self.peak_ffmpeg_private = 0
        self.peak_single_ws = 0
        self.peak_single_private = 0
        self.peak_os_wset = None
        self.peak_os_pagefile = None
        self.peak_total_threads = 0
        self.peak_cli_threads = 0
        self.peak_ffmpeg_threads = 0
        self.peak_concurrent_ffmpeg = 0

    @staticmethod
    def _alive(proc):
        try:
            return proc.is_running() and proc.status() != psutil.STATUS_ZOMBIE
        except (psutil.Error, OSError):
            return False

    def known_children_pids(self):
        return [pid for pid in self.known_pids if pid != self.root_pid]

    def _update_child(self, proc, pid, now_s, rss, priv, threads, delta_cpu, delta_write):
        rec = self.children.get(pid)
        if rec is None:
            cmdline = None
            try:
                cmdline = proc.cmdline()
            except (psutil.Error, OSError):
                cmdline = None
            command_known = bool(cmdline)
            # Only actual ffmpeg processes reach this tracker; if cmdline is briefly
            # unavailable, fall back to verify and classify when it becomes readable.
            stage = classify_ffmpeg(cmdline) if command_known else "verify"
            start_s = now_s
            try:
                created = proc.create_time()
                start_s = max(0.0, min(now_s, created - self.wall_epoch0))
            except (psutil.Error, OSError, ValueError):
                start_s = now_s
            rec = {
                "pid": pid,
                "stage": stage,
                "start_s": start_s,
                "end_s": None,
                "first_seen_s": now_s,
                "last_seen_s": now_s,
                "finished": False,
                "command_known": command_known,
                "peak_rss": 0,
                "peak_private": 0,
                "peak_threads": 0,
                "cpu_sec": 0.0,
                "write_bytes": 0,
            }
            self.children[pid] = rec
        elif not rec["command_known"]:
            try:
                cmdline = proc.cmdline()
            except (psutil.Error, OSError):
                cmdline = None
            if cmdline:
                rec["stage"] = classify_ffmpeg(cmdline)
                rec["command_known"] = True
        rec["last_seen_s"] = now_s
        rec["peak_rss"] = max(rec["peak_rss"], rss)
        rec["peak_private"] = max(rec["peak_private"], priv)
        rec["peak_threads"] = max(rec["peak_threads"], threads)
        rec["cpu_sec"] += delta_cpu
        rec["write_bytes"] += delta_write

    def sample(self, now_s):
        now_s = max(0.0, float(now_s))
        self.snapshots += 1
        procs = {}
        try:
            root = psutil.Process(self.root_pid)
            if self._alive(root):
                procs[root.pid] = (root, "cli")
                self.known_pids.add(root.pid)
                try:
                    descendants = root.children(recursive=True)
                except (psutil.Error, OSError):
                    descendants = []
                for child in descendants:
                    if child.pid == self.root_pid:
                        continue
                    # CREATE_NO_WINDOW gives every console child a conhost.exe helper; only
                    # real FFmpeg processes belong to the measured workload.
                    try:
                        name = (child.name() or "").lower()
                    except (psutil.Error, OSError):
                        continue
                    if name not in ("ffmpeg.exe", "ffmpeg"):
                        continue
                    procs.setdefault(child.pid, (child, "ffmpeg"))
                    self.known_pids.add(child.pid)
        except (psutil.Error, OSError):
            pass

        total_ws = total_priv = total_threads = 0
        cli_ws = cli_priv = cli_threads = 0
        ff_ws = ff_priv = ff_threads = 0
        alive_children = set()

        for pid, (proc, group) in procs.items():
            if not self._alive(proc):
                continue
            try:
                mem = proc.memory_info()
            except (psutil.Error, OSError):
                continue
            rss = int(getattr(mem, "rss", 0) or 0)
            if hasattr(mem, "private"):
                priv = int(getattr(mem, "private", 0) or 0)
            else:
                priv = int(getattr(mem, "vms", 0) or 0)
                self.private_fallback_used = True
            peak_wset = getattr(mem, "peak_wset", None)
            peak_pagefile = getattr(mem, "peak_pagefile", None)
            threads = 0
            try:
                threads = int(proc.num_threads())
            except (psutil.Error, OSError):
                pass

            delta_cpu = 0.0
            try:
                cpu_times = proc.cpu_times()
                cpu_sec = float(cpu_times.user + cpu_times.system)
            except (psutil.Error, OSError):
                cpu_sec = None
            if cpu_sec is not None:
                prev = self.last_cpu.get(pid)
                if prev is not None and cpu_sec >= prev:
                    delta_cpu = cpu_sec - prev
                else:
                    delta_cpu = max(0.0, cpu_sec)
                self.last_cpu[pid] = cpu_sec
                self.cpu_totals[group] += delta_cpu

            delta_write = 0
            try:
                io = proc.io_counters()
                write_bytes = int(getattr(io, "write_bytes", 0) or 0) if io is not None else None
            except (psutil.Error, OSError):
                write_bytes = None
            if write_bytes is not None:
                prev = self.last_write.get(pid)
                if prev is not None and write_bytes >= prev:
                    delta_write = write_bytes - prev
                else:
                    delta_write = max(0, write_bytes)
                self.last_write[pid] = write_bytes
                self.write_totals[group] += delta_write

            if group == "cli":
                cli_ws += rss
                cli_priv += priv
                cli_threads += threads
                self.peak_cli_ws = max(self.peak_cli_ws, rss)
                self.peak_cli_private = max(self.peak_cli_private, priv)
            else:
                alive_children.add(pid)
                ff_ws += rss
                ff_priv += priv
                ff_threads += threads
                self._update_child(proc, pid, now_s, rss, priv, threads, delta_cpu, delta_write)

            total_ws += rss
            total_priv += priv
            total_threads += threads
            self.peak_single_ws = max(self.peak_single_ws, rss)
            self.peak_single_private = max(self.peak_single_private, priv)
            if peak_wset is not None:
                peak_wset = int(peak_wset)
                self.peak_os_wset = peak_wset if self.peak_os_wset is None else max(self.peak_os_wset, peak_wset)
            if peak_pagefile is not None:
                peak_pagefile = int(peak_pagefile)
                self.peak_os_pagefile = (
                    peak_pagefile if self.peak_os_pagefile is None
                    else max(self.peak_os_pagefile, peak_pagefile)
                )

        for pid, rec in self.children.items():
            if not rec["finished"] and pid not in alive_children:
                rec["end_s"] = max(rec["start_s"], now_s)
                rec["finished"] = True

        self.peak_total_ws = max(self.peak_total_ws, total_ws)
        self.peak_total_private = max(self.peak_total_private, total_priv)
        self.peak_ffmpeg_ws = max(self.peak_ffmpeg_ws, ff_ws)
        self.peak_ffmpeg_private = max(self.peak_ffmpeg_private, ff_priv)
        self.peak_total_threads = max(self.peak_total_threads, total_threads)
        self.peak_cli_threads = max(self.peak_cli_threads, cli_threads)
        self.peak_ffmpeg_threads = max(self.peak_ffmpeg_threads, ff_threads)
        self.peak_concurrent_ffmpeg = max(self.peak_concurrent_ffmpeg, len(alive_children))

    def finish(self, wall_sec):
        wall_sec = max(0.0, float(wall_sec))
        for rec in self.children.values():
            if rec["stage"] not in STAGE_KEYS:
                rec["stage"] = "verify"  # ffmpeg child with unreadable cmdline
            if not rec["finished"]:
                rec["end_s"] = max(rec["start_s"], wall_sec)
                rec["finished"] = True


def kill_process_tree(proc, known_children):
    procs = []
    root = None
    try:
        root = psutil.Process(proc.pid)
        try:
            procs.extend(root.children(recursive=True))
        except (psutil.Error, OSError):
            pass
    except (psutil.Error, OSError):
        root = None
    for pid in known_children:
        try:
            candidate = psutil.Process(pid)
            if candidate.pid != proc.pid:
                procs.append(candidate)
        except (psutil.Error, OSError):
            pass
    seen = set()
    for candidate in procs:
        if candidate.pid in seen:
            continue
        seen.add(candidate.pid)
        try:
            candidate.kill()
        except (psutil.Error, OSError):
            pass
    if root is not None:
        try:
            root.kill()
        except (psutil.Error, OSError):
            pass
    try:
        if proc.poll() is None:
            proc.kill()
    except OSError:
        pass
    try:
        proc.wait(timeout=10.0)
    except subprocess.TimeoutExpired:
        pass
    psutil.wait_procs(procs[:20], timeout=2.0)


def summarize_stages(tracker, wall_sec):
    children = []
    for pid, rec in tracker.children.items():
        start = max(0.0, min(float(rec["start_s"]), wall_sec))
        end_raw = rec["end_s"] if rec["end_s"] is not None else wall_sec
        end = max(start, min(float(end_raw), wall_sec))
        children.append({
            "pid": pid,
            "stage": rec["stage"],
            "start_s": start,
            "end_s": end,
            "duration_s": max(0.0, end - start),
            "first_seen_s": rec["first_seen_s"],
            "last_seen_s": rec["last_seen_s"],
            "peak_rss": rec["peak_rss"],
            "peak_threads": rec["peak_threads"],
        })
    children.sort(key=lambda child: (child["start_s"], child["pid"]))

    # Exit time is only observed at the next sample tick; clamp that detection overshoot to
    # the next child's actual create_time when the two were never observed alive together.
    # Genuinely concurrent children (seen in the same sample) keep their overlap.
    for index, child in enumerate(children[:-1]):
        next_child = children[index + 1]
        if (next_child["start_s"] < child["end_s"]
                and next_child["first_seen_s"] > child["last_seen_s"]):
            child["end_s"] = max(child["start_s"], next_child["start_s"])
            child["duration_s"] = max(0.0, child["end_s"] - child["start_s"])

    stage_sums = {key: 0.0 for key in STAGE_KEYS}
    counts = {key: 0 for key in STAGE_KEYS}
    for child in children:
        if child["stage"] in stage_sums:
            stage_sums[child["stage"]] += child["duration_s"]
            counts[child["stage"]] += 1
    uncovered = max(0.0, wall_sec - sum(stage_sums.values()))
    stage_seconds = dict(stage_sums)
    stage_seconds["uncovered"] = uncovered
    denom = wall_sec if wall_sec > 0 else 1.0
    fractions = {key: value / denom for key, value in stage_seconds.items()}

    # Observed overlap between chunk processes: compare sampled presence intervals, not the
    # create-time/exit-detection intervals, so sequential chunks never look overlapping.
    intervals = sorted(
        (min(c["first_seen_s"], c["last_seen_s"]), max(c["first_seen_s"], c["last_seen_s"]))
        for c in children if c["stage"] == "chunk"
    )
    observed_sum = sum(end - start for start, end in intervals)
    union = 0.0
    cur_start = cur_end = None
    for start, end in intervals:
        if cur_start is None:
            cur_start, cur_end = start, end
        elif start <= cur_end:
            cur_end = max(cur_end, end)
        else:
            union += cur_end - cur_start
            cur_start, cur_end = start, end
    if cur_start is not None:
        union += cur_end - cur_start
    overlap = max(0.0, observed_sum - union)

    compact_children = [{
        "pid": child["pid"],
        "stage": child["stage"],
        "start_s": round_num(child["start_s"], 3),
        "end_s": round_num(child["end_s"], 3),
        "duration_s": round_num(child["duration_s"], 3),
        "peak_rss_mb": round_num(child["peak_rss"] / MB, 3),
    } for child in children]
    return {
        "stage_seconds": {key: round_num(value, 3) for key, value in stage_seconds.items()},
        "stage_counts": counts,
        "stage_wall_fraction": {key: round_num(value, 4) for key, value in fractions.items()},
        "chunk_wall_fraction": round_num(fractions["chunk"], 4),
        "chunk_overlap": overlap > 1e-9,
        "chunk_overlap_seconds": round_num(overlap, 3),
        "ffmpeg_process_count": len(children),
        "ffmpeg_children": compact_children,
    }


# ---------------------------------------------------------------------------
# One run
# ---------------------------------------------------------------------------

def _next_tick(next_time, interval, now):
    next_time += interval
    if next_time <= now:
        next_time = now + interval
    return next_time


def run_once(run_index, args, project_path, cli_path, plan, targets, run_dir, log_path):
    expected_outputs = plan["montage_count"] * len(targets)
    montage_duration = plan["montage_duration_sec"]
    logical_cpus = plan["logical_cpus"]
    cmd = build_cli_command(cli_path, project_path, run_dir, args.encoder, targets, args.bitrate)

    baseline_sample, baseline_error = query_gpu()
    monitor = GpuMonitor()
    monitor.start()
    psutil.cpu_percent(interval=None)

    proc_interval = max(0.001, args.sample_ms / 1000.0)
    proc = None
    tracker = None
    timed_out = False
    exit_code = None
    exit_elapsed = 0.0
    started_at = None
    wall_epoch0 = time.time()
    system_cpu_samples = []
    peak_temp_bytes = 0
    temp_disk_samples = 0
    samples = []

    log_file = open(log_path, "wb")
    try:
        wall_epoch0 = time.time()
        started_at = iso_utc(wall_epoch0)
        t0 = time.perf_counter()
        proc = subprocess.Popen(
            cmd,
            stdout=log_file,
            stderr=subprocess.STDOUT,
            stdin=subprocess.DEVNULL,
            creationflags=_hidden_flags(),
        )
        tracker = ProcessTracker(proc.pid, wall_epoch0)
        next_proc = t0
        next_disk = t0
        while True:
            now = time.perf_counter()
            elapsed = now - t0
            if now >= next_proc:
                tracker.sample(elapsed)
                system_cpu_samples.append(psutil.cpu_percent(interval=None))
                next_proc = _next_tick(next_proc, proc_interval, now)
            if now >= next_disk:
                peak_temp_bytes = max(peak_temp_bytes, temp_disk_bytes(run_dir))
                temp_disk_samples += 1
                next_disk = _next_tick(next_disk, TEMP_POLL_SEC, now)
            rc = proc.poll()
            if rc is not None:
                exit_elapsed = time.perf_counter() - t0
                tracker.sample(exit_elapsed)
                exit_code = rc
                break
            if elapsed >= args.timeout:
                timed_out = True
                tracker.sample(elapsed)
                kill_process_tree(proc, tracker.known_children_pids())
                try:
                    proc.wait(timeout=10.0)
                except subprocess.TimeoutExpired:
                    pass
                exit_elapsed = time.perf_counter() - t0
                tracker.sample(exit_elapsed)
                exit_code = proc.poll()
                break
            deadline = min(next_proc, next_disk, t0 + args.timeout)
            wait_for = deadline - time.perf_counter()
            if wait_for > 0:
                try:
                    proc.wait(timeout=wait_for)
                except subprocess.TimeoutExpired:
                    pass
    finally:
        try:
            log_file.close()
        except OSError:
            pass
        samples = monitor.stop()

    wall_sec = max(exit_elapsed, 1e-9)
    tracker.finish(wall_sec)
    peak_temp_bytes = max(peak_temp_bytes, temp_disk_bytes(run_dir))
    temp_disk_samples += 1

    try:
        log_text = log_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        log_text = ""
    log_info = parse_cli_log(log_text)
    outputs, leftover_temp = scan_run_outputs(run_dir)
    gpu = summarize_gpu(baseline_sample, baseline_error, samples, monitor.last_error)
    stages = summarize_stages(tracker, wall_sec)

    total_cpu_sec = tracker.cpu_totals["cli"] + tracker.cpu_totals["ffmpeg"]
    avg_cpu_cores = total_cpu_sec / wall_sec
    avg_cpu_pct_all = avg_cpu_cores / logical_cpus * 100.0 if logical_cpus else None
    peak_system_cpu = max(system_cpu_samples) if system_cpu_samples else None
    avg_system_cpu = sum(system_cpu_samples) / len(system_cpu_samples) if system_cpu_samples else None

    single_ws_bytes = max(tracker.peak_single_ws, tracker.peak_os_wset or 0)
    single_priv_bytes = max(tracker.peak_single_private, tracker.peak_os_pagefile or 0)
    output_total_bytes = sum(item["size_bytes"] for item in outputs)
    write_total_bytes = tracker.write_totals["cli"] + tracker.write_totals["ffmpeg"]

    failures = []
    if timed_out:
        failures.append(f"timeout after {args.timeout:g} s")
    if exit_code != 0:
        failures.append(f"CLI exit code {exit_code}")
    if log_info["done_count"] != expected_outputs:
        failures.append(f"Done lines {log_info['done_count']} != expected {expected_outputs}")
    if len(outputs) != expected_outputs:
        failures.append(f"output files {len(outputs)} != expected {expected_outputs}")
    if leftover_temp:
        failures.append(f"{len(leftover_temp)} leftover .borncut-tmp-* entries")
    ok = not failures

    speed_x = montage_duration / wall_sec if montage_duration > 0 else None
    record = {
        "run": run_index,
        "ok": ok,
        "failures": failures,
        "exit_code": exit_code,
        "timed_out": timed_out,
        "started_at": started_at,
        "wall_sec": round_num(wall_sec, 3),
        "montage_duration_sec": round_num(montage_duration, 3),
        "speed_x": round_num(speed_x, 3),
        "encoder_requested": args.encoder,
        "actual_encoder": log_info["actual_encoder"],
        "actual_encoders": log_info["actual_encoders"],
        "encoder_initial": log_info["encoder_initial"],
        "attempts_total": log_info["attempts_total"],
        "attempts_max": log_info["attempts_max"],
        "done": log_info["done"],
        "done_lines": log_info["done_count"],
        "expected_outputs": expected_outputs,
        "output_count": len(outputs),
        "output_total_bytes": output_total_bytes,
        "output_total_mb": round_num(output_total_bytes / MB, 3),
        "outputs": outputs,
        "run_dir": str(run_dir),
        "outputs_kept": bool(args.keep_outputs),
        "log_path": str(log_path),
        "log_tail": log_text[-LOG_TAIL_CHARS:],
        "failed_lines": log_info["failed_lines"],
        "command": cmd,

        "peak_total_ws_bytes": tracker.peak_total_ws,
        "peak_total_ws_mb": round_num(tracker.peak_total_ws / MB, 3),
        "peak_total_private_bytes": tracker.peak_total_private,
        "peak_total_private_mb": round_num(tracker.peak_total_private / MB, 3),
        "peak_cli_ws_mb": round_num(tracker.peak_cli_ws / MB, 3),
        "peak_cli_private_mb": round_num(tracker.peak_cli_private / MB, 3),
        "peak_ffmpeg_ws_mb": round_num(tracker.peak_ffmpeg_ws / MB, 3),
        "peak_ffmpeg_private_mb": round_num(tracker.peak_ffmpeg_private / MB, 3),
        "peak_single_process_ws_mb": round_num(single_ws_bytes / MB, 3),
        "peak_single_process_private_mb": round_num(single_priv_bytes / MB, 3),
        "peak_single_process_sampled_ws_mb": round_num(tracker.peak_single_ws / MB, 3),
        "peak_single_process_sampled_private_mb": round_num(tracker.peak_single_private / MB, 3),
        "peak_os_process_wset_mb": (
            round_num(tracker.peak_os_wset / MB, 3) if tracker.peak_os_wset is not None else None
        ),
        "peak_os_process_pagefile_mb": (
            round_num(tracker.peak_os_pagefile / MB, 3) if tracker.peak_os_pagefile is not None else None
        ),
        "private_source": "vms_fallback" if tracker.private_fallback_used else "private",
        "peak_threads": tracker.peak_total_threads,
        "peak_cli_threads": tracker.peak_cli_threads,
        "peak_ffmpeg_threads": tracker.peak_ffmpeg_threads,
        "process_snapshots": tracker.snapshots,

        "logical_cpus": logical_cpus,
        "cli_cpu_sec": round_num(tracker.cpu_totals["cli"], 3),
        "ffmpeg_cpu_sec": round_num(tracker.cpu_totals["ffmpeg"], 3),
        "total_cpu_sec": round_num(total_cpu_sec, 3),
        "avg_cpu_cores": round_num(avg_cpu_cores, 3),
        "avg_cpu_pct_all_logical": round_num(avg_cpu_pct_all, 2),
        "peak_system_cpu_pct": round_num(peak_system_cpu, 2),
        "avg_system_cpu_pct": round_num(avg_system_cpu, 2),
        "system_cpu_samples": len(system_cpu_samples),

        "temp_disk_peak_bytes": peak_temp_bytes,
        "temp_disk_peak_mb": round_num(peak_temp_bytes / MB, 3),
        "temp_disk_samples": temp_disk_samples,
        "temp_leftover_count": len(leftover_temp),
        "temp_leftover": leftover_temp,
        "temp_cleaned": not leftover_temp,
        "write_bytes_total": write_total_bytes,
        "write_bytes_cli": tracker.write_totals["cli"],
        "write_bytes_ffmpeg": tracker.write_totals["ffmpeg"],
        "write_mb_total": round_num(write_total_bytes / MB, 3),
        "write_mb_cli": round_num(tracker.write_totals["cli"] / MB, 3),
        "write_mb_ffmpeg": round_num(tracker.write_totals["ffmpeg"] / MB, 3),

        "peak_concurrent_ffmpeg": tracker.peak_concurrent_ffmpeg,
    }
    record.update(gpu)
    record.update(stages)
    record["ffmpeg_process_count"] = stages["ffmpeg_process_count"]

    if not args.keep_outputs:
        remove_tree(run_dir)
    return record


# ---------------------------------------------------------------------------
# Aggregation, Markdown and console summaries
# ---------------------------------------------------------------------------

SUMMARY_METRICS = (
    "wall_sec",
    "speed_x",
    "peak_total_ws_mb",
    "peak_total_private_mb",
    "peak_cli_ws_mb",
    "peak_ffmpeg_ws_mb",
    "peak_single_process_ws_mb",
    "peak_threads",
    "gpu_peak_used_mb",
    "gpu_peak_delta_mb",
    "gpu_util_max_pct",
    "gpu_encoder_max_pct",
    "gpu_decoder_max_pct",
    "avg_cpu_cores",
    "avg_cpu_pct_all_logical",
    "peak_system_cpu_pct",
    "temp_disk_peak_mb",
    "write_mb_total",
    "ffmpeg_process_count",
    "attempts_total",
    "stage_seconds.chunk",
    "stage_seconds.mux",
    "stage_seconds.verify",
    "stage_seconds.uncovered",
    "stage_wall_fraction.chunk",
    "stage_wall_fraction.mux",
    "stage_wall_fraction.verify",
    "stage_wall_fraction.uncovered",
)


def metric_value(run, path):
    current = run
    for part in path.split("."):
        if not isinstance(current, dict):
            return None
        current = current.get(part)
    if isinstance(current, bool) or not isinstance(current, (int, float)):
        return None
    return float(current)


def compute_summary(runs):
    ok_runs = [run for run in runs if run.get("ok")]
    metrics = {}
    mean = {}
    for key in SUMMARY_METRICS:
        values = [value for run in ok_runs if (value := metric_value(run, key)) is not None]
        if values:
            entry = {
                "mean": round_num(sum(values) / len(values), 4),
                "median": round_num(statistics.median(values), 4),
                "min": round_num(min(values), 4),
                "max": round_num(max(values), 4),
                "n": len(values),
            }
        else:
            entry = {"mean": None, "median": None, "min": None, "max": None, "n": 0}
        metrics[key] = entry
        mean[key] = entry["mean"]
    return {
        "total_runs": len(runs),
        "ok_runs": len(ok_runs),
        "all_ok": bool(runs) and len(ok_runs) == len(runs),
        "basis": "ok runs" if ok_runs else "no ok runs",
        "metrics": metrics,
        "mean": mean,
    }


def _mean_of(runs, key):
    values = [value for run in runs if (value := metric_value(run, key)) is not None]
    return sum(values) / len(values) if values else None


MD_COLUMNS = (
    ("Run", None, 0),
    ("OK", None, 0),
    ("Wall s", "wall_sec", 3),
    ("Speed x", "speed_x", 3),
    ("Total WS MB", "peak_total_ws_mb", 1),
    ("Total priv MB", "peak_total_private_mb", 1),
    ("1-proc WS MB", "peak_single_process_ws_mb", 1),
    ("Threads", "peak_threads", 0),
    ("CPU cores", "avg_cpu_cores", 2),
    ("CPU % all", "avg_cpu_pct_all_logical", 1),
    ("Sys CPU max %", "peak_system_cpu_pct", 1),
    ("GPU peak MB", "gpu_peak_used_mb", 1),
    ("GPU delta MB", "gpu_peak_delta_mb", 1),
    ("GPU util max %", "gpu_util_max_pct", 1),
    ("GPU enc max %", "gpu_encoder_max_pct", 1),
    ("GPU dec max %", "gpu_decoder_max_pct", 1),
    ("Temp MB", "temp_disk_peak_mb", 1),
    ("Write MB", "write_mb_total", 1),
    ("FFmpeg", "ffmpeg_process_count", 0),
    ("Chunk s", "stage_seconds.chunk", 2),
    ("Mux s", "stage_seconds.mux", 2),
    ("Verify s", "stage_seconds.verify", 2),
    ("Uncov s", "stage_seconds.uncovered", 2),
    ("Encoder", None, 0),
    ("Attempts", "attempts_total", 0),
)


def _fmt_num(value, digits):
    if value is None:
        return "n/a"
    if digits == 0:
        return f"{value:.0f}"
    return f"{value:.{digits}f}"


def _fmt_pct(fraction):
    return "n/a" if fraction is None else f"{fraction * 100.0:.1f}%"


def _md_cell(text):
    return str(text).replace("|", "\\|").replace("\n", " ")


def build_markdown(result):
    info = result["project_info"]
    summary = result["summary"]
    runs = result["runs"]
    ok_runs = [run for run in runs if run.get("ok")]
    lines = []
    add = lines.append
    add(f"# BornCut render benchmark: {result['label']}")
    add("")
    add(f"- Project: `{result['project']}` ({info['included_cuts']} included cuts, "
        f"{info['montage_count']} montage(s), {info['montage_duration_sec']:.3f} s)")
    add(f"- CLI: `{result['cli']}`")
    actual = sorted({run.get('actual_encoder') for run in ok_runs if run.get('actual_encoder')})
    add(f"- Targets: {', '.join(result['targets'])} | Encoder requested: {result['encoder_requested']} | "
        f"Actual: {', '.join(actual) if actual else 'n/a'}")
    add(f"- Runs: {summary['total_runs']} ({summary['ok_runs']} OK) | Sample: {result['sample_ms']} ms | "
        f"Cooldown: {result['cooldown_sec']:g} s | Timeout: {result['timeout_sec']:g} s")
    add("- Memory units: MB = 1,000,000 bytes (decimal); GPU memory = nvidia-smi MiB x 1.048576 -> MB. "
        "Time in seconds.")
    add("- Total/cli/ffmpeg RAM peaks are sampled snapshot sums; single-process peaks use OS "
        "peak_wset/peak_pagefile when present. Mean row = mean of OK runs.")
    add("")
    add("## Runs (time s; memory MB decimal = 1,000,000 bytes; GPU MB = MiB x 1.048576)")
    add("")
    add("| " + " | ".join(col[0] for col in MD_COLUMNS) + " |")
    add("| " + " | ".join("---" for _ in MD_COLUMNS) + " |")

    def row_for_run(run):
        cells = []
        for title, key, digits in MD_COLUMNS:
            if title == "Run":
                cells.append(str(run["run"]))
            elif title == "OK":
                cells.append("yes" if run["ok"] else "FAIL")
            elif title == "Encoder":
                cells.append(_md_cell(run.get("actual_encoder") or "n/a"))
            else:
                cells.append(_fmt_num(metric_value(run, key), digits))
        return "| " + " | ".join(cells) + " |"

    for run in runs:
        add(row_for_run(run))

    mean = summary["mean"]
    mean_cells = []
    for title, key, digits in MD_COLUMNS:
        if title == "Run":
            mean_cells.append(f"Mean (OK n={summary['ok_runs']})")
        elif title == "OK":
            mean_cells.append(f"{summary['ok_runs']}/{summary['total_runs']}")
        elif title == "Encoder":
            mean_cells.append("-")
        else:
            mean_cells.append(_fmt_num(mean.get(key), digits))
    add("| " + " | ".join(mean_cells) + " |")
    add("")

    baseline = _mean_of(ok_runs, "gpu_baseline_mb")
    gpu_samples = _mean_of(ok_runs, "gpu_samples")
    add(f"- GPU baseline (mean of OK runs): {_fmt_num(baseline, 1)} MB; samples per OK run mean: "
        f"{_fmt_num(gpu_samples, 1)}.")
    add(f"- Stage share of wall (mean of OK runs): chunk {_fmt_pct(mean.get('stage_wall_fraction.chunk'))}, "
        f"mux {_fmt_pct(mean.get('stage_wall_fraction.mux'))}, verify "
        f"{_fmt_pct(mean.get('stage_wall_fraction.verify'))}, uncovered "
        f"{_fmt_pct(mean.get('stage_wall_fraction.uncovered'))}.")
    return "\n".join(lines) + "\n"


def print_run(record, total_runs):
    status = "OK" if record["ok"] else "FAIL"
    crash = f" | failures: {'; '.join(record['failures'])}" if record["failures"] else ""
    print(
        f"run {record['run']}/{total_runs} {status} | wall {record['wall_sec']:.3f} s | "
        f"speed {_fmt_num(record['speed_x'], 3)}x | RAM WS {_fmt_num(record['peak_total_ws_mb'], 1)} / "
        f"priv {_fmt_num(record['peak_total_private_mb'], 1)} MB | GPU peak "
        f"{_fmt_num(record['gpu_peak_used_mb'], 1)} (base {_fmt_num(record['gpu_baseline_mb'], 1)}, "
        f"delta {_fmt_num(record['gpu_peak_delta_mb'], 1)}) MB | GPU util/enc/dec max "
        f"{_fmt_num(record['gpu_util_max_pct'], 0)}/{_fmt_num(record['gpu_encoder_max_pct'], 0)}/"
        f"{_fmt_num(record['gpu_decoder_max_pct'], 0)}% | CPU {_fmt_num(record['avg_cpu_cores'], 2)} cores "
        f"({_fmt_num(record['avg_cpu_pct_all_logical'], 1)}% of {record['logical_cpus']}), sys max "
        f"{_fmt_num(record['peak_system_cpu_pct'], 0)}% | encoder {record['actual_encoder'] or 'n/a'}, "
        f"attempts {record['attempts_total']}, ffmpeg {record['ffmpeg_process_count']}{crash}"
    )
    stages = record["stage_seconds"]
    print(
        f"  stages chunk {stages['chunk']:.2f} s ({_fmt_pct(record['stage_wall_fraction']['chunk'])}) | "
        f"mux {stages['mux']:.2f} s | verify {stages['verify']:.2f} s | uncovered "
        f"{stages['uncovered']:.2f} s | temp peak {_fmt_num(record['temp_disk_peak_mb'], 1)} MB | "
        f"write {_fmt_num(record['write_mb_total'], 1)} MB | outputs {record['output_count']}/"
        f"{record['expected_outputs']} ({_fmt_num(record['output_total_mb'], 1)} MB)"
    )


def print_summary(result, json_path, md_path):
    summary = result["summary"]
    mean = summary["mean"]
    print("")
    print(f"summary ({summary['ok_runs']}/{summary['total_runs']} runs OK; basis: {summary['basis']}):")
    print(
        f"  wall {_fmt_num(mean['wall_sec'], 3)} s | speed {_fmt_num(mean['speed_x'], 3)}x | "
        f"RAM WS {_fmt_num(mean['peak_total_ws_mb'], 1)} / priv "
        f"{_fmt_num(mean['peak_total_private_mb'], 1)} MB | GPU peak/delta "
        f"{_fmt_num(mean['gpu_peak_used_mb'], 1)}/{_fmt_num(mean['gpu_peak_delta_mb'], 1)} MB | "
        f"CPU {_fmt_num(mean['avg_cpu_cores'], 2)} cores ({_fmt_num(mean['avg_cpu_pct_all_logical'], 1)}%)"
    )
    print(
        f"  stages chunk {_fmt_num(mean['stage_seconds.chunk'], 2)} s "
        f"({_fmt_pct(mean['stage_wall_fraction.chunk'])}) | mux {_fmt_num(mean['stage_seconds.mux'], 2)} s "
        f"({_fmt_pct(mean['stage_wall_fraction.mux'])}) | verify {_fmt_num(mean['stage_seconds.verify'], 2)} s "
        f"({_fmt_pct(mean['stage_wall_fraction.verify'])}) | uncovered "
        f"{_fmt_num(mean['stage_seconds.uncovered'], 2)} s ({_fmt_pct(mean['stage_wall_fraction.uncovered'])})"
    )
    print(f"json: {json_path}")
    if md_path is not None:
        print(f"md: {md_path}")


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

def positive_int(text):
    try:
        value = int(text)
    except ValueError:
        raise argparse.ArgumentTypeError(f"expected an integer, got {text!r}")
    if value < 1:
        raise argparse.ArgumentTypeError("must be >= 1")
    return value


def nonnegative_float(text):
    try:
        value = float(text)
    except ValueError:
        raise argparse.ArgumentTypeError(f"expected a number, got {text!r}")
    if not math.isfinite(value) or value < 0:
        raise argparse.ArgumentTypeError("must be a finite number >= 0")
    return value


def positive_float(text):
    try:
        value = float(text)
    except ValueError:
        raise argparse.ArgumentTypeError(f"expected a number, got {text!r}")
    if not math.isfinite(value) or value <= 0:
        raise argparse.ArgumentTypeError("must be a finite number > 0")
    return value


def parse_args(argv=None):
    parser = argparse.ArgumentParser(
        description="Benchmark BornCut CLI renders: wall time, speed, RAM, CPU, GPU, disk and stages.")
    parser.add_argument("--project", required=True, help="BornCut project JSON")
    parser.add_argument("--label", required=True, help="benchmark label (also used for folder/JSON names)")
    parser.add_argument("--encoder", choices=("auto", "nvenc", "x264"), default="auto",
                        help="encoder passed to the CLI (default: auto)")
    parser.add_argument("--targets", default="youtube",
                        help="comma list: youtube, vertical, discord:<MB> (default: youtube)")
    parser.add_argument("--runs", type=positive_int, default=3, help="number of runs (default: 3)")
    parser.add_argument("--cli", default=os.path.join("dist", "BornCut-cli.exe"),
                        help="path to BornCut-cli.exe (default: dist\\BornCut-cli.exe, relative to CWD)")
    parser.add_argument("--out-root", default=None,
                        help="root folder for logs/work folders and default JSON (default: %%TEMP%%\\borncut-bench)")
    parser.add_argument("--json", default=None,
                        help="JSON result path (default: <out-root>/<label>-benchmark.json)")
    parser.add_argument("--md", default=None, help="optional Markdown summary path")
    parser.add_argument("--sample-ms", type=positive_int, default=100,
                        help="process tree sample interval in ms (default: 100)")
    parser.add_argument("--cooldown", type=nonnegative_float, default=1.0,
                        help="sleep seconds between runs (default: 1)")
    parser.add_argument("--timeout", type=positive_float, default=3600.0,
                        help="per-run timeout in seconds (default: 3600)")
    parser.add_argument("--bitrate", type=float, default=None,
                        help="YouTube/Vertical bitrate in Mbps, 5..50 (passed to CLI)")
    parser.add_argument("--keep-outputs", action="store_true",
                        help="keep each run output folder instead of deleting it after recording")
    parser.add_argument("--allow-busy", action="store_true",
                        help="run even when ffmpeg.exe or BornCut*.exe processes are active")
    args = parser.parse_args(argv)
    if args.bitrate is not None and (
        not math.isfinite(args.bitrate) or not (5.0 <= args.bitrate <= 50.0)
    ):
        parser.error("--bitrate must be between 5 and 50 Mbps")
    return args


def write_text_file(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)


def main(argv=None):
    args = parse_args(argv)

    project_path = Path(args.project).expanduser()
    if not project_path.is_file():
        raise SystemExit(f"error: project file not found: {args.project}")
    project_path = project_path.resolve()
    cli_path = Path(args.cli).expanduser()
    if not cli_path.is_file():
        raise SystemExit(f"error: CLI executable not found: {args.cli} (use --cli to point at BornCut-cli.exe)")
    cli_path = cli_path.resolve()

    project, plan = load_project_plan(project_path)
    export = project.get("export") or {}
    try:
        targets = parse_targets(args.targets, export)
    except ValueError as exc:
        raise SystemExit(f"error: {exc}")
    logical_cpus = psutil.cpu_count(logical=True) or os.cpu_count() or 1
    plan["logical_cpus"] = logical_cpus

    print("note: busy check covers only ffmpeg.exe and BornCut*.exe; other heavy CPU processes are not detected.")
    busy = find_busy_processes()
    if busy:
        if not args.allow_busy:
            raise SystemExit(
                "error: render machine is busy: " + ", ".join(busy)
                + ". Close these processes or pass --allow-busy."
            )
        print("warning: --allow-busy set; active render processes: " + ", ".join(busy))

    out_root = (
        Path(args.out_root).expanduser() if args.out_root
        else Path(tempfile.gettempdir()) / "borncut-bench"
    ).resolve()
    stats_dir = out_root / safe_label(args.label)
    logs_dir = stats_dir / "logs"
    runs_dir = stats_dir / "runs"
    json_path = Path(args.json).expanduser().resolve() if args.json else out_root / f"{safe_label(args.label)}-benchmark.json"
    md_path = Path(args.md).expanduser().resolve() if args.md else None
    try:
        out_root.mkdir(parents=True, exist_ok=True)
        logs_dir.mkdir(parents=True, exist_ok=True)
        runs_dir.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise SystemExit(f"error: cannot create output folders under {out_root}: {exc}")

    info = project_info(plan, targets, logical_cpus)
    print(
        f"BornCut render benchmark: {args.label} | project: {project_path} "
        f"({plan['montage_count']} montage(s), {plan['montage_duration_sec']:.3f} s, "
        f"{info['expected_outputs']} expected output(s)) | targets: "
        f"{','.join(target_name(t) for t in targets)} | encoder: {args.encoder}"
    )

    runs = []
    for run_index in range(1, args.runs + 1):
        run_dir = runs_dir / f"run-{run_index}"
        remove_tree(run_dir)
        run_dir.mkdir(parents=True, exist_ok=True)
        log_path = logs_dir / f"run-{run_index}-cli.log"
        try:
            record = run_once(
                run_index, args, project_path, cli_path, plan, targets, run_dir, log_path
            )
        except OSError as exc:
            raise SystemExit(f"error: cannot run CLI for run {run_index}: {exc}")
        runs.append(record)
        print_run(record, args.runs)
        if run_index < args.runs and args.cooldown > 0:
            time.sleep(args.cooldown)

    summary = compute_summary(runs)
    result = {
        "tool": "benchmark_render.py",
        "schema": 1,
        "label": args.label,
        "generated_at": iso_utc(),
        "project": str(project_path),
        "cli": str(cli_path),
        "encoder_requested": args.encoder,
        "targets": [target_name(t) for t in targets],
        "target_flags": target_flags(targets),
        "bitrate_mbps": args.bitrate,
        "runs_requested": args.runs,
        "sample_ms": args.sample_ms,
        "cooldown_sec": args.cooldown,
        "timeout_sec": args.timeout,
        "keep_outputs": args.keep_outputs,
        "allow_busy": args.allow_busy,
        "out_root": str(out_root),
        "units": {
            "memory": "MB decimal = bytes / 1,000,000; GPU = nvidia-smi MiB * 1.048576 -> MB",
            "time": "seconds",
            "speed_x": "expected rendered duration / wall seconds",
            "ram_peaks": "total/cli/ffmpeg peaks are sampled snapshot sums; single-process peaks use "
                         "memory_info().peak_wset and peak_pagefile when present, plus sampled maxima",
            "gpu": "background nvidia-smi about every 200 ms; baseline before CLI launch; avg/max over samples",
            "stages": "sum of observed FFmpeg child lifetimes; uncovered = max(0, wall - sum); "
                      "chunk includes a single-pass encode when the montage has <= 12 cuts",
            "private": "memory_info().private, or vms fallback labelled in private_source",
        },
        "project_info": info,
        "runs": runs,
        "summary": summary,
    }

    try:
        write_text_file(json_path, json.dumps(result, indent=2, ensure_ascii=False) + "\n")
        if md_path is not None:
            write_text_file(md_path, build_markdown(result))
    except OSError as exc:
        sys.stderr.write(f"error: cannot write result: {exc}\n")
        return 1

    print_summary(result, json_path, md_path)
    return 0 if summary["all_ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
