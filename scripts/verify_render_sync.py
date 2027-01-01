"""Development verification of A/V sync and video time mapping for a real BornCut montage render.

Usage:
  python scripts/verify_render_sync.py <project.json> <montage.mp4> [--all-cuts] [--out <report.txt>]

The project must use `export.montage_mode == "all"` (one montage of every included shot in
project list order). Included shots mirror core `Project::shot_included` + `resolve_shot`:
enabled, raw span >= 0.10 s, source file known, source group enabled in `group_enabled`
(apex/valorant/unknown default true), then `clamp_range(start, end, file.duration)` exactly as
in core. Cuts are frame-exact at 60 fps: `start_frame = round(start*60)`,
`end_frame = round(end*60)`, `frames = max(1, end_frame - start_frame)`. A cut starts in the
montage at the cumulative frame count / 60; its source reference time is `start_frame / 60`
(what `build_render_plan` cuts: 60 fps grid start and `atrim=start=lead/60`).

Checks
------
* Output basics: codec / size / frame rate, `-count_frames` decoded frame count vs
  `sum(frames)`, full `ffmpeg -xerror -f null -` decode, audio stream info, and the decoded
  montage audio length vs `sum(frames) * 800` samples (tolerance +/- 2 ms = 96 samples).
  An AAC track always decodes to whole 1024-sample frames, so up to 1023 samples of trailing
  frame padding beyond the expected length is accepted in addition to the 2 ms tolerance
  (allowed diff: -96..+1119 samples); a shorter track or more than one extra AAC frame fails.
* Audio sync: 0.35 s windows at relative offsets 0.15 / 0.40 / 0.70 / 1.00 s clipped to
  `rel + 0.40 <= cut_duration` (plus, on the last cut, a near-end window at
  `cut_duration - 0.45 s` when it starts at >= 0.15 s). Montage window start is exact:
  `m_start = out_start_frame * 800 + round(rel * 48000)`. Each montage window is matched
  against the cut's per-cut expected reference at `o_start = round(rel * 48000)` by
  normalized cross-correlation over lags -2880..=+2880 samples (+/-60 ms at 48 kHz).

  SIGN CONVENTION: `offset_ms = -lag / 48.0`, so POSITIVE means the montage audio arrives
  LATER than the source timeline / video, NEGATIVE means EARLY. Outlier if
  `abs(offset_ms) > 10.0` ms or `corr < 0.85`.

* Source audio reference (PTS-faithful per-cut model): each measured source is decoded once
  per source path to raw mono 48 kHz float32 PCM (no `aresample=async=1` gap splicing) -
    ffmpeg -i source -vn -map 0:a:0 -ac 1 -ar 48000 -f f32le pipe:1
  and its audio packet PTS are read once with `ffprobe -select_streams a:0 -show_entries
  packet=pts_time -of csv=p=0`, converted to 48 kHz samples P[m]. For AAC 48 kHz sources
  `len(raw) == len(P) * 1024`; each cut's expected reference buffer (cut length =
  `frames * 800` samples, preallocated zeros) is synthesized from cut start source time
  T = `start_frame / 60` seconds = `start_frame * 800` samples:
    - n = largest packet index with `P[n] <= T` (`searchsorted(..., side="right") - 1`).
    - If `T < P[n] + 1024`, T is inside packet n: content starts at output 0 from raw index
      `n*1024 + (T - P[n])`, then packets n+1, n+2, ... follow.
    - Otherwise T is in a PTS gap before packet n+1 (or before the first packet): output
      starts with `P[n+1] - T` zeros (all silence if no next packet), then packet n+1
      content and packets n+2, ... follow. This applies to ANY gap size at the cut start,
      even < 15 ms: it is the ideal PTS timeline. The renderer drops leading gaps < 15 ms,
      so such cuts measure early by that gap (a real <= 4.69 ms jitter in the DVR corpus,
      well inside the 10 ms limit).
    - For each subsequent packet m in decoded order, `desired = P[m] - T` (absolute source
      packet PTS relative to the cut start) and `diff = desired - emitted_samples` (where
      emitted_samples is the current output cursor `pos`):
        * `diff >= 720` samples (15 ms): hard padding - move `pos` to `desired` (the zeros
          are preallocated, leaving absolute-PTS silence) and copy packet m there. This
          absorbs any accumulated sub-15 ms jitter drift before the gap, so the gap end is
          anchored at `P[m] - T`, not at `cursor + local_gap_extra`.
        * `diff <= -720` samples: hard trimming - skip `min(-diff, 1024)` samples at the
          head of packet m and copy the rest at the current `pos` (if the skip is 1024 the
          whole packet is dropped and `pos` is unchanged). Later packets recompute `diff`
          against the same `pos`, realigning to absolute PTS after accumulated overlap.
        * Otherwise (`|diff| < 720`, small jitter or overlap): append packet m contiguously
          at `pos` with no silence and no trim.
      Packet content is raw `[m*1024 : (m+1)*1024]` (minus any hard-trim head skip), clipped
      to out_n and raw length, in decoded packet order; if packets run out the remaining
      output stays zeros. With no accumulated drift `diff` equals the local packet gap, so
      normal cuts match the earlier behavior; after sub-15 ms jitter drift, hard
      compensation resyncs to absolute `P[m] - T` like the renderer's `aresample`
      (`min_hard_comp=0.015`, `max_soft_comp=0`).
  This avoids the old full-source reference's timeline shift when an initial sub-15 ms
  packet gap was collapsed and its stateful compensation hops.
  Fallback for exotic sources whose raw decode is not exactly `len(P) * 1024` samples (or
  PTS is unavailable/non-monotonic): the old full-source reference is used and noted in the
  report audio detail -
    ffmpeg -i source -vn -ac 1 -ar 48000
      -af "aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0"
      -f f32le pipe:1
  Measured cuts are grouped by source path so raw PCM for one source is loaded, used for
  that source's cuts, and released before the next source is loaded.
* Video time mapping on every measured cut: ~5 frames per cut (`k = 0, n//4, n//2, 3n//4,
  n-1`) decoded from the montage at 160x90 gray (`scale=160:90:flags=bicubic,format=gray`)
  and compared by luma PSNR with the source frame the renderer's 60 fps resampling shows at
  `(start_frame + k) / 60` plus the neighbouring 60 fps slots (-1 / +1). Source frames are
  looked up from the source video PTS list (`round(pts*60)` slot <= target slot, the `fps`
  filter's time mapping) and extracted with the same `-ss <t> -i source -frames:v 1 -vf
  scale=160:90:flags=bicubic,format=gray` probe style as scripts/verify_vfr_render.py,
  seeking between source frames so VFR gaps resolve to the frame the renderer holds.
  Failure if expected-time PSNR < 30 dB.

Default measured cuts: first included cut, last included cut, every included cut whose
source basename contains `03.43.48.13` (the VFR clip with source audio PTS gaps), and both
sides of every chunk boundary for every production renderer chunk size {2, 3, 4, 6}: for each
size s, 1-based project cut positions s & s + 1, 2s & 2s + 1, ... while the second position
exists, unioned across sizes in project order and deduplicated. Production chunk sizes cover
all encoder/decode-mode/orientation tunings (6 = NVENC+CUDA horizontal, 4 = NVENC+CUDA
vertical and NVENC+software horizontal, 3 = NVENC+software vertical and x264+CUDA horizontal,
2 = x264+CUDA vertical and x264+software horizontal). This spans the whole montage including
chunk boundaries independent of the render's actual chunking. `--all-cuts` measures every
included cut.

Exit code 0 when there are no failures (full decode ok, decoded frame count matches, audio
sample count within tolerance, no audio outliers, video expected PSNR >= 30 dB), 1 otherwise.

Development tool only: needs Python 3 + numpy and ffmpeg/ffprobe on PATH.
"""
import argparse
import json
import math
import os
import subprocess
import sys

try:
    import numpy as np
except ImportError:
    sys.exit("error: this script needs numpy (pip install numpy)")

FPS = 60
SR = 48000
SAMPLES_PER_FRAME = SR // FPS  # 800
MIN_SHOT_SECONDS = 0.10

WINDOW_SAMPLES = int(0.35 * SR)  # 16800
MAX_LAG_SAMPLES = 2880           # +/- 60 ms
OFFSET_LIMIT_MS = 10.0
CORR_MIN = 0.85
REL_OFFSETS = (0.15, 0.40, 0.70, 1.00)
WINDOW_END_MARGIN = 0.40
NEAR_END_LEAD = 0.45
NEAR_END_MIN_START = 0.15

AUDIO_SAMPLE_TOLERANCE = 96  # 2 ms at 48 kHz
AAC_FRAME_SAMPLES = 1024     # AAC decoders emit whole frames: 0..1023 samples tail padding
HARD_GAP_SAMPLES = 720       # 15 ms hard gap threshold at 48 kHz (renderer aresample)

FRAME_W = 160
FRAME_H = 90
FRAME_BYTES = FRAME_W * FRAME_H
PSNR_MIN_DB = 30.0
PSNR_CAP = 99.0

VFR_MARKER = "03.43.48.13"
# Production renderer chunk_cuts tunings (render.rs): every chunk size a render can use.
DEFAULT_CHUNK_SIZES = (2, 3, 4, 6)


# ---------------------------------------------------------------------------
# Core timing mirrors (native/crates/core/src/model.rs, render.rs, lib.rs)
# ---------------------------------------------------------------------------

def seconds_to_frames(seconds):
    """Mirror core `seconds_to_frames`: non-finite -> 0, else round(max(0, s) * 60)."""
    if not math.isfinite(seconds):
        return 0
    return int(math.floor(max(seconds, 0.0) * FPS + 0.5))


def clamp_range(start, end, source_duration):
    """Mirror core `clamp_range`: clamp into 0..duration keeping >= 0.10 s when possible."""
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


def shorten(name, width=22):
    if len(name) <= width:
        return name
    return name[:width - 3] + "..."


def load_cuts(project_path):
    """Load the project and resolve included cuts the way `build_montages(All)` does."""
    try:
        with open(project_path, encoding="utf-8") as f:
            project = json.load(f)
    except (OSError, ValueError) as exc:
        raise SystemExit(f"error: cannot read project {project_path}: {exc}")
    if not isinstance(project, dict):
        raise SystemExit(f"error: project {project_path} is not a JSON object")

    export = project.get("export") or {}
    mode = export.get("montage_mode", "all")
    if mode != "all":
        raise SystemExit(
            f"error: export.montage_mode is {mode!r}; verify_render_sync.py only supports 'all' "
            "(a single montage of all included shots in project list order)")

    files = {}
    for file in project.get("files") or []:
        if isinstance(file, dict) and file.get("id") is not None:
            files[file["id"]] = file
    groups = project.get("group_enabled") or {}

    cuts = []
    total_frames = 0
    for shot in project.get("shots") or []:
        if not isinstance(shot, dict):
            continue
        # Project::shot_included: enabled, duration() >= MIN_SHOT_SECONDS, known file, group on.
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

        # resolve_shot: clamp_range then drop empty ranges.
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
        cut = {
            "number": len(cuts) + 1,
            "file_id": file.get("id"),
            "path": path,
            "source_name": name,
            "basename": os.path.basename(name),
            "start": start,
            "end": end,
            "duration": frames / FPS,
            "start_frame": start_frame,
            "end_frame": end_frame,
            "frames": frames,
            "out_start_frame": total_frames,
            "out_start_time": total_frames / FPS,
            "start_time": start_frame / FPS,
            "has_audio": bool(file.get("has_audio", False)),
            "is_vfr": VFR_MARKER in os.path.basename(name),
        }
        total_frames += frames
        cuts.append(cut)

    if not cuts:
        raise SystemExit("error: project has no included shots to export in montage_mode 'all'")
    missing = [cut for cut in cuts if not cut["path"] or not os.path.isfile(cut["path"])]
    if missing:
        details = "; ".join(f"cut {c['number']} ({c['source_name']}): {c['path'] or '<empty path>'}"
                            for c in missing)
        raise SystemExit(f"error: included source file is missing on disk: {details}")
    return project, cuts


def select_default_cuts(cuts, chunk_sizes=DEFAULT_CHUNK_SIZES):
    """Default sampled cuts in project order, deduplicated.

    Includes the first and last cuts, every VFR-source cut (`is_vfr`), and both sides of
    every chunk boundary for each size in `chunk_sizes` (1-based positions size & size + 1,
    2*size & 2*size + 1, ... while the second position exists), unioned across sizes.
    The default sizes (2, 3, 4, 6) are every production renderer chunk size: 6 = NVENC+CUDA
    horizontal, 4 = NVENC+CUDA vertical / NVENC+software horizontal, 3 = NVENC+software
    vertical / x264+CUDA horizontal, 2 = x264+CUDA vertical / x264+software horizontal.
    """
    if not cuts:
        return []
    sizes = tuple(chunk_sizes)
    if not sizes or any(size < 1 for size in sizes):
        raise ValueError("chunk_sizes must be non-empty and all >= 1")
    chosen_idx = {0, len(cuts) - 1}
    for i, cut in enumerate(cuts):
        if cut.get("is_vfr"):
            chosen_idx.add(i)
    for size in sizes:
        boundary = size
        while boundary < len(cuts):
            # 0-based indices boundary - 1 and boundary are 1-based positions boundary and
            # boundary + 1: both sides of the chunk boundary.
            chosen_idx.add(boundary - 1)
            chosen_idx.add(boundary)
            boundary += size
    return [cut for i, cut in enumerate(cuts) if i in chosen_idx]


# ---------------------------------------------------------------------------
# ffmpeg / ffprobe helpers
# ---------------------------------------------------------------------------

def ffprobe_stream(path, select, entries, count_frames=False):
    cmd = ["ffprobe", "-v", "error"]
    if count_frames:
        cmd.append("-count_frames")
    cmd += ["-select_streams", select, "-show_entries", f"stream={entries}", "-of", "json", path]
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        return None, proc.stderr.strip() or f"ffprobe exit {proc.returncode}"
    try:
        streams = json.loads(proc.stdout or "{}").get("streams", [])
    except ValueError as exc:
        return None, f"bad ffprobe output: {exc}"
    if not streams:
        return None, "stream not found"
    return streams[0], None


def decode_montage_audio(montage):
    cmd = ["ffmpeg", "-v", "error", "-nostdin", "-i", montage, "-vn", "-ac", "1", "-ar", str(SR),
           "-f", "f32le", "pipe:1"]
    proc = subprocess.run(cmd, capture_output=True)
    if proc.returncode != 0:
        return None, proc.stderr.decode("utf-8", "replace").strip() or f"ffmpeg exit {proc.returncode}"
    raw = proc.stdout
    return np.frombuffer(raw[: len(raw) // 4 * 4], dtype="<f4").astype(np.float32), None


def decode_source_raw_audio(source):
    """Decode a source to raw mono 48 kHz float32 PCM in decoded packet order (no PTS splicing)."""
    cmd = ["ffmpeg", "-v", "error", "-nostdin", "-i", source, "-vn", "-map", "0:a:0",
           "-ac", "1", "-ar", str(SR), "-f", "f32le", "pipe:1"]
    proc = subprocess.run(cmd, capture_output=True)
    if proc.returncode != 0:
        return None, proc.stderr.decode("utf-8", "replace").strip() or f"ffmpeg exit {proc.returncode}"
    raw = proc.stdout
    return np.frombuffer(raw[: len(raw) // 4 * 4], dtype="<f4").astype(np.float32), None


def probe_audio_packet_pts(source):
    """Audio packet PTS in 48 kHz samples (int64, packet order), from ffprobe pts_time."""
    cmd = ["ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries", "packet=pts_time",
           "-of", "csv=p=0", source]
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        return None, proc.stderr.strip() or f"ffprobe exit {proc.returncode}"
    pts = []
    for line in proc.stdout.splitlines():
        token = line.strip().split(",")[0].strip()
        if not token:
            continue
        if token.upper() == "N/A":
            return None, "audio packet PTS unavailable (N/A)"
        try:
            seconds = float(token)
        except ValueError:
            return None, f"bad audio packet PTS {token!r}"
        if not math.isfinite(seconds):
            return None, f"non-finite audio packet PTS {token!r}"
        pts.append(int(round(seconds * SR)))
    if not pts:
        return None, "no audio packets"
    return np.asarray(pts, dtype=np.int64), None


def decode_source_audio(source):
    """Legacy fallback: decode full source on its PTS timeline, filling gaps as silence."""
    cmd = ["ffmpeg", "-v", "error", "-nostdin", "-i", source, "-vn", "-ac", "1", "-ar", str(SR),
           "-af", "aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0",
           "-f", "f32le", "pipe:1"]
    proc = subprocess.run(cmd, capture_output=True)
    if proc.returncode != 0:
        return None, proc.stderr.decode("utf-8", "replace").strip() or f"ffmpeg exit {proc.returncode}"
    raw = proc.stdout
    return np.frombuffer(raw[: len(raw) // 4 * 4], dtype="<f4").astype(np.float32), None


def load_source_audio(source):
    """Load per-source audio model and a fallback note, or an error note.

    Returns (model, note):
      {"kind": "pts", "raw": raw PCM float32, "pts": packet PTS int64 samples}, None
      {"kind": "fallback", "audio": full-source aresample audio}, fallback reason note
      {"kind": "error", "error": detail}, detail
    """
    pts, pts_err = probe_audio_packet_pts(source)
    reason = None
    if pts is None:
        reason = f"packet PTS unavailable: {pts_err}"
    elif len(pts) > 1 and np.any(np.diff(pts) < 0):
        reason = "packet PTS not monotonic"
    else:
        raw, raw_err = decode_source_raw_audio(source)
        if raw is None:
            reason = f"raw audio decode failed: {raw_err}"
        elif len(raw) != len(pts) * AAC_FRAME_SAMPLES:
            reason = (f"raw PCM {len(raw)} samples != {len(pts)} packets x "
                      f"{AAC_FRAME_SAMPLES}")
            raw = None
        else:
            return {"kind": "pts", "raw": raw, "pts": pts}, None

    audio, err = decode_source_audio(source)
    if audio is None:
        error = f"{reason}; fallback aresample decode failed: {err or 'no samples'}"
        return {"kind": "error", "error": error}, error
    note = f"{reason}; using fallback full-source aresample reference"
    return {"kind": "fallback", "audio": audio}, note


def build_cut_reference(raw_pcm, packet_pts, start_sample, num_samples):
    """Synthesize one cut's PTS-faithful reference audio (pure function).

    raw_pcm: raw decoded mono 48 kHz float32 PCM (packets concatenated, len == len(P)*1024).
    packet_pts: packet PTS in 48 kHz samples (monotonic non-decreasing int array).
    start_sample: cut start source time T in 48 kHz samples (= start_frame * 800).
    num_samples: output length in samples (= cut frames * 800).

    Returns a new float32 array of length num_samples. Zeros are preallocated, so leading
    silence, hard-padding silence and a zero tail after packets end are automatic. At the
    cut start the anchor is the latest packet n with P[n] <= T: if T is inside its 1024
    samples content starts from raw n*1024 + (T - P[n]) at output 0; otherwise T lies in a
    PTS gap (any size) and content starts after P[n+1] - T leading zeros.

    Later packets follow in decoded order. With current output cursor `pos` (emitted
    samples), packet m has `desired = P[m] - T` and `diff = desired - pos`:
      * diff >= 720 (15 ms): hard padding, set pos = desired (zeros preallocated) and copy
        packet m, so content starts at absolute P[m] - T;
      * diff <= -720: hard trimming, skip min(-diff, 1024) head samples of packet m and copy
        the rest at the unchanged pos (a 1024 skip drops the packet entirely);
      * else |diff| < 720: small jitter/overlap, append packet m contiguously at pos.
    Sub-15 ms jitter drift accumulated since the cut start is thus corrected at the next
    hard compensation boundary.
    """
    out_n = max(0, int(num_samples))
    out = np.zeros(out_n, dtype=np.float32)
    pts = np.asarray(packet_pts, dtype=np.int64)
    if out_n == 0 or len(pts) == 0:
        return out
    raw = np.asarray(raw_pcm, dtype=np.float32)

    t = int(start_sample)
    n = int(np.searchsorted(pts, t, side="right")) - 1
    if n >= 0 and t < int(pts[n]) + AAC_FRAME_SAMPLES:
        # T is inside packet n: anchored at output 0, timeline desired start is 0.
        src = n * AAC_FRAME_SAMPLES + (t - int(pts[n]))
        take = min((n + 1) * AAC_FRAME_SAMPLES - src, out_n, len(raw) - src)
        pos = max(0, take)
        if take > 0:
            out[0:take] = raw[src:src + take]
        m = n + 1
    else:
        # T is in a PTS gap before packet n+1 (or before the first packet).
        nxt = n + 1
        if nxt >= len(pts):
            return out
        lead = int(pts[nxt]) - t
        if lead >= out_n:
            return out
        pos = max(0, lead)
        src = nxt * AAC_FRAME_SAMPLES
        take = min(AAC_FRAME_SAMPLES, out_n - pos, len(raw) - src)
        if take > 0:
            out[pos:pos + take] = raw[src:src + take]
            pos += take
        m = nxt + 1

    while m < len(pts) and pos < out_n:
        desired = int(pts[m]) - t
        diff = desired - pos
        packet_start = m * AAC_FRAME_SAMPLES
        skip = 0
        if diff >= HARD_GAP_SAMPLES:
            # Hard padding: pad to the packet's absolute PTS relative to T.
            pos = desired
            if pos >= out_n:
                break
        elif diff <= -HARD_GAP_SAMPLES:
            # Hard trimming: drop up to one packet head so content realigns to PTS.
            skip = min(-diff, AAC_FRAME_SAMPLES)
        # else |diff| < HARD_GAP_SAMPLES: small jitter/overlap appends contiguously.
        src = packet_start + skip
        take = min(AAC_FRAME_SAMPLES - skip, out_n - pos, len(raw) - src)
        if take > 0:
            out[pos:pos + take] = raw[src:src + take]
            pos += take
        m += 1
    return out


def match_window(m_audio, s_audio, m_start, s_start):
    """Best normalized cross-correlation of a montage window against source lags +/-2880.

    Returns (corr, lag_samples, offset_ms); offset_ms = -lag / 48 (positive = montage late).
    """
    w = WINDOW_SAMPLES
    m = m_audio[m_start:m_start + w]
    if len(m) < w:
        m = np.concatenate([m, np.zeros(w - len(m), dtype=m.dtype)])
    cm = m.astype(np.float64)
    cm -= cm.mean()
    norm_m = float(np.sqrt(np.dot(cm, cm)))
    if norm_m <= 1e-12:
        return 0.0, 0, 0.0

    seg_start = s_start - MAX_LAG_SAMPLES
    seg = np.zeros(w + 2 * MAX_LAG_SAMPLES, dtype=np.float64)
    a = max(seg_start, 0)
    b = min(seg_start + len(seg), len(s_audio))
    if b > a:
        seg[a - seg_start:b - seg_start] = s_audio[a:b].astype(np.float64)

    # Numerator dot(cm, window) for every lag through FFT cross-correlation; cm sums to zero so
    # subtracting each source window's mean does not change the numerator.
    nfft = 1 << (len(seg) + w - 1).bit_length()
    full = np.fft.irfft(np.fft.rfft(seg, nfft) * np.conj(np.fft.rfft(cm, nfft)), nfft)
    numerator = full[: len(seg) - w + 1]

    csum = np.empty(len(seg) + 1, dtype=np.float64)
    csum[0] = 0.0
    np.cumsum(seg, out=csum[1:])
    csq = np.empty(len(seg) + 1, dtype=np.float64)
    csq[0] = 0.0
    np.cumsum(seg * seg, out=csq[1:])
    win_sum = csum[w:] - csum[:-w]
    win_sq = csq[w:] - csq[:-w]
    variance = win_sq - (win_sum * win_sum) / w
    np.maximum(variance, 0.0, out=variance)
    denominator = norm_m * np.sqrt(variance)
    corr = np.zeros_like(numerator)
    valid = denominator > 1e-12
    corr[valid] = numerator[valid] / denominator[valid]

    k = int(np.argmax(corr))
    lag = k - MAX_LAG_SAMPLES
    return float(corr[k]), lag, -lag / (SR / 1000.0)


def cut_windows(cut, is_last):
    """Relative window offsets for a measured cut, as (rel_seconds, kind) pairs."""
    duration = cut["duration"]
    windows = []
    for rel in REL_OFFSETS:
        if rel + WINDOW_END_MARGIN <= duration + 1e-9:
            windows.append((rel, "rel"))
    if is_last:
        near = duration - NEAR_END_LEAD
        if near >= NEAR_END_MIN_START - 1e-9 and all(abs(near - r) > 1e-6 for r, _ in windows):
            windows.append((near, "near_end"))
    return windows


def build_source_video_index(source):
    """Per-source video frame PTS list mapped to rounded 60 fps slots (fps-filter resampling).

    Reads video packet PTS (`packet=pts_time`), which equals frame presentation timestamps for
    one-frame-per-packet streams and avoids decoding the whole source (ffprobe `frame=pts_time`
    decodes every frame and is ~80x slower on a 1080p clip).
    """
    cmd = ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time",
           "-of", "csv=p=0", source]
    proc = subprocess.run(cmd, capture_output=True, text=True)
    pts = []
    if proc.returncode == 0:
        for line in proc.stdout.splitlines():
            token = line.strip().split(",")[0].strip()
            if not token or token == "N/A":
                continue
            try:
                pts.append(float(token))
            except ValueError:
                pass
    if not pts:
        return {"pts": None, "frames": {}, "fallback": True}
    pts.sort()
    pts_arr = np.array(pts, dtype=np.float64)
    slots = np.floor(pts_arr * FPS + 0.5).astype(np.int64)
    uniq_slots, first_idx = np.unique(slots, return_index=True)
    return {"pts": pts_arr, "uniq_slots": uniq_slots, "first_idx": first_idx, "frames": {},
            "fallback": False}


def fetch_gray_frame(source, seek_seconds):
    cmd = ["ffmpeg", "-v", "error", "-nostdin", "-ss", f"{seek_seconds:.6f}", "-i", source,
           "-frames:v", "1", "-vf", f"scale={FRAME_W}:{FRAME_H}:flags=bicubic,format=gray",
           "-f", "rawvideo", "pipe:1"]
    proc = subprocess.run(cmd, capture_output=True)
    if proc.returncode != 0 or len(proc.stdout) != FRAME_BYTES:
        return None
    return proc.stdout


def source_gray_for_slot(source, index, slot):
    """Source frame shown by the 60 fps resampling at `slot` (= round(time*60)), cached."""
    cache = index["frames"]
    if index["pts"] is None:
        # Fallback when the PTS list is unavailable: literal time seek like verify_vfr_render.py.
        key = ("slot", int(slot))
        if key not in cache:
            t = max(0.0, slot / FPS)
            cmd = ["ffmpeg", "-v", "error", "-nostdin", "-ss", f"{t:.4f}", "-i", source,
                   "-frames:v", "1", "-vf", f"scale={FRAME_W}:{FRAME_H}:flags=bicubic,format=gray",
                   "-f", "rawvideo", "pipe:1"]
            proc = subprocess.run(cmd, capture_output=True)
            cache[key] = proc.stdout if proc.returncode == 0 and len(proc.stdout) == FRAME_BYTES else None
        return cache[key]

    pos = int(np.searchsorted(index["uniq_slots"], int(slot), side="right")) - 1
    if pos < 0:
        pos = 0
    idx = int(index["first_idx"][pos])
    if idx in cache:
        return cache[idx]
    pts = index["pts"]
    # Seek strictly between the previous and target source frames so `-ss` lands on `idx`.
    seek = 0.0 if idx == 0 else max(0.0, (pts[idx - 1] + pts[idx]) / 2.0)
    cache[idx] = fetch_gray_frame(source, seek)
    return cache[idx]


def decode_montage_cut_gray(montage, out_start_frame, frames):
    """Decode one cut's montage frames at 160x90 gray rawvideo (seek slightly before the cut)."""
    seek = max(0.0, out_start_frame / FPS - 0.001)
    cmd = ["ffmpeg", "-v", "error", "-nostdin", "-ss", f"{seek:.6f}", "-i", montage,
           "-frames:v", str(frames), "-vf", f"scale={FRAME_W}:{FRAME_H}:flags=bicubic,format=gray",
           "-f", "rawvideo", "pipe:1"]
    proc = subprocess.run(cmd, capture_output=True)
    if proc.returncode != 0:
        return None, proc.stderr.decode("utf-8", "replace").strip() or f"ffmpeg exit {proc.returncode}"
    return proc.stdout, None


def psnr_db(a, b):
    diff = a.astype(np.float64) - b.astype(np.float64)
    mse = float(np.mean(diff * diff))
    if mse <= 0.0:
        return PSNR_CAP
    return 10.0 * math.log10((255.0 * 255.0) / mse)


# ---------------------------------------------------------------------------
# Measurements
# ---------------------------------------------------------------------------

def measure_audio(montage, measured, montage_audio, montage_audio_error):
    for cut in measured:
        cut["audio"] = []
        cut["audio_skipped"] = not cut["has_audio"]
        cut["audio_reference"] = None
        cut["audio_reference_note"] = ""

    # Group by source path so raw PCM for one source is released before the next is loaded.
    groups = {}
    for cut in measured:
        if not cut["audio_skipped"]:
            groups.setdefault(cut["path"], []).append(cut)

    last_number = measured[-1]["number"] if measured else None
    for path, group in groups.items():
        model, model_note = load_source_audio(path)
        for cut in group:
            is_last = cut["number"] == last_number
            windows = cut_windows(cut, is_last)
            if model["kind"] == "error":
                cut["audio_reference"] = "error"
                cut["audio_reference_note"] = model_note or ""
                for rel, kind in windows:
                    if montage_audio is None:
                        note = f"montage audio decode failed: {montage_audio_error}"
                    else:
                        note = f"source audio decode failed: {model['error'] or 'no samples'}"
                    cut["audio"].append({
                        "cut_no": cut["number"], "rel": rel, "kind": kind, "measured": False,
                        "ok": False, "corr": None, "lag": None, "offset_ms": None, "note": note,
                    })
                continue

            if model["kind"] == "pts":
                cut["audio_reference"] = "pts"
                cut_ref = build_cut_reference(
                    model["raw"], model["pts"],
                    cut["start_frame"] * SAMPLES_PER_FRAME,
                    cut["frames"] * SAMPLES_PER_FRAME)
                s_audio = cut_ref
                s_base = 0
            else:
                cut["audio_reference"] = "fallback"
                cut["audio_reference_note"] = model_note or ""
                s_audio = model["audio"]
                s_base = cut["start_frame"] * SAMPLES_PER_FRAME

            for rel, kind in windows:
                record = {"cut_no": cut["number"], "rel": rel, "kind": kind, "measured": False, "ok": False,
                          "corr": None, "lag": None, "offset_ms": None, "note": ""}
                if montage_audio is None:
                    record["note"] = f"montage audio decode failed: {montage_audio_error}"
                elif s_audio is None or len(s_audio) == 0:
                    record["note"] = "source audio decode failed: no samples"
                else:
                    rel_offset = int(round(rel * SR))
                    m_start = cut["out_start_frame"] * SAMPLES_PER_FRAME + rel_offset
                    o_start = rel_offset if model["kind"] == "pts" else s_base + rel_offset
                    corr, lag, offset_ms = match_window(montage_audio, s_audio, m_start, o_start)
                    record.update({
                        "measured": True,
                        "corr": corr,
                        "lag": lag,
                        "offset_ms": offset_ms,
                        "ok": abs(offset_ms) <= OFFSET_LIMIT_MS and corr >= CORR_MIN,
                    })
                cut["audio"].append(record)
            s_audio = None
            cut_ref = None
        model = None


def measure_video(montage, measured):
    source_indices = {}
    for cut in measured:
        raw, err = decode_montage_cut_gray(montage, cut["out_start_frame"], cut["frames"])
        got = 0 if raw is None else len(raw) // FRAME_BYTES
        cut["video_decoded"] = got
        cut["video_error"] = err
        if cut["path"] not in source_indices:
            source_indices[cut["path"]] = build_source_video_index(cut["path"])
        index = source_indices[cut["path"]]
        cut["video_fallback"] = index["fallback"]
        samples = []
        n = cut["frames"]
        ks = sorted(set([0, n // 4, n // 2, (3 * n) // 4, n - 1]))
        for k in ks:
            slot = cut["start_frame"] + k
            montage_frame = None
            if raw is not None and k < got:
                montage_frame = np.frombuffer(raw[k * FRAME_BYTES:(k + 1) * FRAME_BYTES], dtype=np.uint8)
            psnrs = {}
            for d in (-1, 0, 1):
                source_gray = source_gray_for_slot(cut["path"], index, slot + d)
                if montage_frame is None or source_gray is None:
                    psnrs[d] = None
                else:
                    psnrs[d] = psnr_db(montage_frame, np.frombuffer(source_gray, dtype=np.uint8))
            available = [(d, v) for d, v in psnrs.items() if v is not None]
            best = max(available, key=lambda dv: (dv[1], -abs(dv[0]), -dv[0]))[0] if available else None
            expected = psnrs[0]
            samples.append({
                "cut_no": cut["number"],
                "k": k,
                "slot": slot,
                "t": slot / FPS,
                "psnrs": psnrs,
                "best": best,
                "ok": expected is not None and expected >= PSNR_MIN_DB,
            })
        cut["video"] = samples


# ---------------------------------------------------------------------------
# Statistics and report
# ---------------------------------------------------------------------------

def audio_stats(windows):
    valid = [w for w in windows if w["measured"]]
    if not valid:
        return None
    offsets = np.array([w["offset_ms"] for w in valid], dtype=np.float64)
    corrs = np.array([w["corr"] for w in valid], dtype=np.float64)
    abs_off = np.abs(offsets)
    worst_i = int(np.argmax(abs_off))
    return {
        "n": len(valid),
        "unmeasured": len(windows) - len(valid),
        "outliers": sum(1 for w in valid if not w["ok"]),
        "off_min": float(offsets.min()),
        "off_median": float(np.median(offsets)),
        "off_max": float(offsets.max()),
        "p95_abs": float(np.percentile(abs_off, 95)),
        "worst_abs": float(abs_off[worst_i]),
        "worst_signed": float(offsets[worst_i]),
        "worst_window": valid[worst_i],
        "corr_min": float(corrs.min()),
        "corr_p10": float(np.percentile(corrs, 10)),
        "corr_median": float(np.median(corrs)),
    }


def video_stats(samples):
    good = [s for s in samples if s["psnrs"][0] is not None]
    if not good:
        return None
    values = np.array([s["psnrs"][0] for s in good], dtype=np.float64)
    return {
        "n": len(samples),
        "with_psnr": len(good),
        "failed": sum(1 for s in samples if not s["ok"]),
        "min": float(values.min()),
        "median": float(np.median(values)),
        "best_counts": {d: sum(1 for s in samples if s["best"] == d) for d in (-1, 0, 1)},
        "min_sample": good[int(np.argmin(values))],
    }


def group_lines(label, group_cuts):
    lines = []
    if len(group_cuts) == 1:
        cut = group_cuts[0]
        lines.append(f"{label} (cut {cut['number']}, {shorten(cut['source_name'], 34)}):")
    else:
        numbers = ", ".join(str(c["number"]) for c in group_cuts)
        lines.append(f"{label} ({len(group_cuts)} cuts: {numbers}):")
    windows = [w for c in group_cuts for w in c.get("audio", [])]
    stats = audio_stats(windows)
    skipped = [c["number"] for c in group_cuts if c.get("audio_skipped")]
    if stats:
        unmeasured = stats["unmeasured"]
        outlier_text = str(stats["outliers"] + unmeasured)
        lines.append(
            f"  audio: {stats['n']} windows, {outlier_text} outliers, offset min {stats['off_min']:+.2f} / "
            f"median {stats['off_median']:+.2f} / max {stats['off_max']:+.2f} ms, "
            f"p95|offset| {stats['p95_abs']:.2f} ms, worst|offset| {stats['worst_abs']:.2f} ms, "
            f"corr min {stats['corr_min']:.4f}")
    else:
        extra = f" (has_audio=false on cuts {', '.join(map(str, skipped))})" if skipped else ""
        lines.append(f"  audio: no measured windows{extra}")
    samples = [s for c in group_cuts for s in c.get("video", [])]
    vstats = video_stats(samples)
    if vstats:
        worst = vstats["min_sample"]
        counts = vstats["best_counts"]
        lines.append(
            f"  video: {vstats['with_psnr']}/{vstats['n']} samples with PSNR, {vstats['failed']} below "
            f"{PSNR_MIN_DB:.0f} dB, expected PSNR min {vstats['min']:.1f} dB (cut {worst['cut_no']} k={worst['k']}), "
            f"best +0 {counts[0]}/{vstats['n']}, -1 {counts[-1]}, +1 {counts[1]}")
    else:
        lines.append("  video: no PSNR samples")
    return lines


def fmt_db(value):
    return "  n/a" if value is None else f"{value:5.1f}"


def build_report(args, project, cuts, measured, out_info, m_audio, selected_vfr_cuts):
    lines = []
    add = lines.append
    failures = []

    # ---- header ----------------------------------------------------------
    add("BornCut render sync verification")
    add(f"project: {os.path.abspath(args.project)}")
    add(f"montage: {os.path.abspath(args.montage)}")
    sizes = ", ".join(str(size) for size in DEFAULT_CHUNK_SIZES)
    sel = ("all cuts (--all-cuts)" if args.all_cuts else
           f"default (first, last, both sides of every chunk boundary for production chunk sizes "
           f"{sizes}, VFR-source cuts)")
    add(f"selection: montage_mode=all, included cuts {len(cuts)}, measured cuts {len(measured)} - {sel}")
    add("")

    # ---- output basics ---------------------------------------------------
    add("== Output ==")
    video = out_info["video"]
    expected_frames = out_info["expected_frames"]
    if video is None:
        add(f"video: MISSING ({out_info['video_error']})")
        failures.append(f"output video stream: {out_info['video_error']}")
    else:
        nb_frames = video.get("nb_frames")
        nb_read = video.get("nb_read_frames")
        add(f"video: codec={video.get('codec_name', '?')} {video.get('width', '?')}x{video.get('height', '?')} "
            f"r_frame_rate={video.get('r_frame_rate', '?')} avg_frame_rate={video.get('avg_frame_rate', '?')} "
            f"nb_frames={nb_frames} nb_read_frames={nb_read} expected_frames={expected_frames}")
        if out_info["video_probe_error"]:
            failures.append(f"output video probe: {out_info['video_probe_error']}")
        try:
            read_count = int(str(nb_read))
        except (TypeError, ValueError):
            read_count = None
        if read_count is None:
            failures.append(f"decoded frame count unavailable (nb_read_frames={nb_read})")
        elif read_count != expected_frames:
            failures.append(f"decoded frame count {read_count} != expected {expected_frames}")
            add(f"FAIL: decoded frames {read_count} != expected {expected_frames}")
        else:
            add(f"decoded frames: {read_count} == expected {expected_frames} OK")
        try:
            declared = int(str(nb_frames))
        except (TypeError, ValueError):
            declared = None
        if declared is not None and declared != expected_frames:
            failures.append(f"container nb_frames {declared} != expected {expected_frames}")

    if out_info["decode_ok"]:
        add("full decode: OK (ffmpeg -v error -xerror -nostdin -i montage -f null - exit 0)")
    else:
        detail = out_info["decode_error"].splitlines()[0] if out_info["decode_error"] else ""
        add(f"full decode: FAIL (exit {out_info['decode_exit']}) {detail}".rstrip())
        failures.append(f"full decode failed (exit {out_info['decode_exit']}): {detail}")

    audio = out_info["audio"]
    if audio is None:
        add(f"audio stream: MISSING ({out_info['audio_error']})")
        failures.append(f"output audio stream: {out_info['audio_error']}")
    else:
        add(f"audio stream: codec={audio.get('codec_name', '?')} sample_rate={audio.get('sample_rate', '?')} "
            f"channels={audio.get('channels', '?')} duration={audio.get('duration', '?')} "
            f"start_time={audio.get('start_time', '?')}")

    expected_samples = expected_frames * SAMPLES_PER_FRAME
    if m_audio is None:
        add(f"montage audio decode: FAIL ({out_info['montage_audio_error']})")
        failures.append(f"montage audio decode failed: {out_info['montage_audio_error']}")
    else:
        got_samples = int(len(m_audio))
        diff = got_samples - expected_samples
        diff_ms = diff / (SR / 1000.0)
        tol_ms = AUDIO_SAMPLE_TOLERANCE / (SR / 1000.0)
        max_padding = AAC_FRAME_SAMPLES - 1
        min_samples = expected_samples - AUDIO_SAMPLE_TOLERANCE
        max_samples = expected_samples + max_padding + AUDIO_SAMPLE_TOLERANCE
        within = min_samples <= got_samples <= max_samples
        padding = max(0, min(diff, max_padding))
        tail_note = f", AAC tail padding {padding} of 0..{max_padding}" if diff >= 0 else ""
        add(f"montage audio (mono 48 kHz f32): {got_samples} samples, expected {expected_samples} "
            f"({expected_frames} frames x {SAMPLES_PER_FRAME}), diff {diff:+d} samples ({diff_ms:+.2f} ms{tail_note}), "
            f"allowed {min_samples}..{max_samples} (-{AUDIO_SAMPLE_TOLERANCE}..+{max_padding + AUDIO_SAMPLE_TOLERANCE} "
            f"samples = {tol_ms:.2f} ms tolerance around AAC frame padding): {'OK' if within else 'FAIL'}")
        if not within:
            failures.append(f"montage audio sample count {got_samples} outside allowed {min_samples}..{max_samples} "
                            f"(expected {expected_samples}, diff {diff:+d} samples = {diff_ms:+.2f} ms; "
                            f"2 ms tolerance + 0..{max_padding} samples AAC tail padding)")
    add("")

    # ---- cuts table ------------------------------------------------------
    add("== Included cuts (montage order) ==")
    add("  #  source                              start      end      sf     ef  frames  out_start  measured  tags")
    for cut in cuts:
        tags = []
        if cut["is_vfr"]:
            tags.append("VFR")
        if not cut["has_audio"]:
            tags.append("no-audio")
        add(f"{cut['number']:3d}  {shorten(cut['source_name'], 34):34s}  {cut['start']:8.3f} {cut['end']:8.3f}  "
            f"{cut['start_frame']:6d} {cut['end_frame']:6d} {cut['frames']:6d}  {cut['out_start_time']:9.3f}  "
            f"{'yes' if cut.get('measured') else 'no ':3s}       {' '.join(tags)}")
    total_frames = sum(c["frames"] for c in cuts)
    add(f"total: {len(cuts)} cuts, {total_frames} frames = {total_frames / FPS:.3f} s")
    add("")

    # ---- audio detail ----------------------------------------------------
    add("== Audio sync ==")
    add("sign: offset_ms = -lag_samples / 48.0; + = montage audio arrives LATER than source timeline/video, - = EARLY")
    add("windows: 0.35 s at rel 0.15/0.40/0.70/1.00 s (rel + 0.40 <= cut_duration); last cut also near-end")
    add("         (start = cut_duration - 0.45 s, ends 0.10 s before cut end) when start >= 0.15 s")
    add("search: lags -2880..+2880 samples (+/-60 ms) at 48 kHz, normalized cross-correlation;")
    add("        outlier if |offset| > 10.0 ms or corr < 0.85")
    add("source reference: PTS-faithful per-cut reference from raw mono 48 kHz PCM + audio packet PTS;")
    add("        cut start T = start_frame*800 anchored at the packet covering T (leading silence of")
    add("        P[next]-T when T is in a PTS gap, any gap size); later packets use diff =")
    add("        (P[m]-T) - emitted_samples: diff >= 720 (15 ms) pads to absolute P[m]-T, diff <= -720")
    add("        trims the packet head (min(-diff, 1024)), otherwise contiguous in decoded order;")
    add("        sub-15 ms jitter drift is corrected at hard gaps; fallback = legacy full-source")
    add("        aresample, noted per cut below")
    for cut in measured:
        if cut["audio_skipped"]:
            add(f"cut {cut['number']:2d} [{shorten(cut['source_name'])}]: skipped (source has_audio=false)")
            continue
        if cut.get("audio_reference") == "fallback":
            add(f"cut {cut['number']:2d} [{shorten(cut['source_name'])}]: source reference FALLBACK - "
                f"{cut.get('audio_reference_note', '')}")
        for w in cut["audio"]:
            suffix = " (near end)" if w["kind"] == "near_end" else ""
            prefix = f"cut {cut['number']:2d} [{shorten(cut['source_name'])}] rel {w['rel']:6.3f} s{suffix}:"
            if w["measured"]:
                verdict = "OK" if w["ok"] else "OUTLIER"
                add(f"{prefix} corr {w['corr']:.4f}  offset {w['offset_ms']:+7.2f} ms  {verdict}")
            else:
                add(f"{prefix} not measurable ({w['note']})  OUTLIER")
    add("")

    # ---- video detail ----------------------------------------------------
    add("== Video time mapping ==")
    add("method: montage cut frames decoded at 160x90 gray; source frame = 60 fps resampling at")
    add("        slot = round((start_frame + k)/60 * 60) (largest source frame with round(pts*60) <= slot);")
    add("        d=-1 / d=+1 are the neighbouring 60 fps slots; failure if expected PSNR < 30.0 dB")
    for cut in measured:
        if cut["video_fallback"]:
            add(f"cut {cut['number']:2d}: source video PTS unavailable, used literal time-seek fallback")
        for s in cut["video"]:
            p = s["psnrs"]
            best = "n/a" if s["best"] is None else f"{s['best']:+d}"
            expected = p[0]
            exp_text = "n/a" if expected is None else f"{expected:5.1f} dB"
            add(f"cut {cut['number']:2d} [{shorten(cut['source_name'])}] k={s['k']:4d} src {s['t']:8.4f} s: "
                f"expected {exp_text}  best {best}  (d=-1 {fmt_db(p[-1])}, d=+1 {fmt_db(p[1])} dB)  "
                f"{'OK' if s['ok'] else 'FAIL'}")
    add("")

    # ---- failures from audio / video ------------------------------------
    for cut in measured:
        if cut.get("video_decoded", cut["frames"]) != cut["frames"]:
            detail = f" ({cut['video_error']})" if cut.get("video_error") else ""
            failures.append(f"cut {cut['number']} [{cut['source_name']}]: decoded {cut.get('video_decoded')} "
                            f"of {cut['frames']} montage frames at 160x90{detail}")
        for w in cut["audio"]:
            if not w["measured"]:
                failures.append(f"audio cut {cut['number']} [{cut['source_name']}] rel {w['rel']:.3f} s: "
                                f"not measurable ({w['note']})")
            elif not w["ok"]:
                reasons = []
                if abs(w["offset_ms"]) > OFFSET_LIMIT_MS:
                    reasons.append(f"|offset| {abs(w['offset_ms']):.2f} ms > {OFFSET_LIMIT_MS:.1f} ms")
                if w["corr"] < CORR_MIN:
                    reasons.append(f"corr {w['corr']:.4f} < {CORR_MIN}")
                kind = " (near end)" if w["kind"] == "near_end" else ""
                failures.append(f"audio cut {cut['number']} [{cut['source_name']}] rel {w['rel']:.3f} s{kind}: "
                                f"offset {w['offset_ms']:+.2f} ms, {'; '.join(reasons)}")
        for s in cut["video"]:
            if not s["ok"]:
                if s["psnrs"][0] is None:
                    failures.append(f"video cut {cut['number']} [{cut['source_name']}] k={s['k']} "
                                    f"src {s['t']:.4f} s: expected source frame or montage frame unavailable")
                else:
                    best = "n/a" if s["best"] is None else f"{s['best']:+d}"
                    best_val = "n/a" if s["best"] is None else f"{s['psnrs'][s['best']]:.1f} dB"
                    failures.append(f"video cut {cut['number']} [{cut['source_name']}] k={s['k']} "
                                    f"src {s['t']:.4f} s: expected PSNR {s['psnrs'][0]:.1f} dB < {PSNR_MIN_DB:.1f} dB "
                                    f"(best offset {best} at {best_val})")

    all_windows = [w for c in measured for w in c.get("audio", [])]
    all_samples = [s for c in measured for s in c.get("video", [])]
    a_stats = audio_stats(all_windows)
    v_stats = video_stats(all_samples)

    if a_stats is None:
        failures.append("no audio windows could be measured (no measurable cut audio)")
    if v_stats is None:
        failures.append("no video PSNR samples could be measured")

    # ---- summary ---------------------------------------------------------
    add("== Summary ==")
    measured_numbers = ", ".join(str(c["number"]) for c in measured)
    add(f"cuts: included {len(cuts)}, measured {len(measured)} ({measured_numbers})")
    if a_stats:
        unmeasured = a_stats["unmeasured"]
        add(f"audio windows: measured {a_stats['n']}, outliers {a_stats['outliers'] + unmeasured} "
            f"(outlier thresholds |offset| <= {OFFSET_LIMIT_MS:.1f} ms, corr >= {CORR_MIN})")
        worst = a_stats["worst_window"]
        add(f"offset ms (+ = late, - = early): min {a_stats['off_min']:+.2f}, median {a_stats['off_median']:+.2f}, "
            f"max {a_stats['off_max']:+.2f}, p95(|offset|) {a_stats['p95_abs']:.2f}, worst |offset| {a_stats['worst_abs']:.2f}")
        add(f"worst |offset|: {a_stats['worst_abs']:.2f} ms at cut {worst['cut_no']} rel {worst['rel']:.3f} s "
            f"({a_stats['worst_signed']:+.2f} ms)")
        add(f"corr: min {a_stats['corr_min']:.4f}, p10 {a_stats['corr_p10']:.4f}, median {a_stats['corr_median']:.4f}")
    else:
        add("audio windows: none measured")
        add("offset ms: n/a")
        add("corr: n/a")
    if v_stats:
        counts = v_stats["best_counts"]
        add(f"video PSNR at expected time: {v_stats['with_psnr']}/{v_stats['n']} samples, {v_stats['failed']} below "
            f"{PSNR_MIN_DB:.0f} dB, min {v_stats['min']:.1f} dB, median {v_stats['median']:.1f} dB; "
            f"best offset +0 {counts[0]}/{v_stats['n']}, -1 {counts[-1]}, +1 {counts[1]}")
    else:
        add("video PSNR at expected time: no samples")
    add("")
    for line in group_lines("MONTAGE START", [cuts[0]]):
        add(line)
    for line in group_lines("MONTAGE END", [cuts[-1]]):
        add(line)
    vfr_all = [c for c in cuts if c["is_vfr"]]
    if not vfr_all:
        add(f"VFR-SOURCE CUTS: none in project (no source basename contains {VFR_MARKER})")
    elif not selected_vfr_cuts:
        add(f"VFR-SOURCE CUTS: none measured (project cuts {', '.join(str(c['number']) for c in vfr_all)})")
    else:
        for line in group_lines(f"VFR-SOURCE CUTS ({VFR_MARKER})", selected_vfr_cuts):
            add(line)
    add("")

    # ---- failures / result ----------------------------------------------
    add("== Failures ==")
    if failures:
        for failure in failures:
            add(f"- {failure}")
    else:
        add("none")
    add("")
    add("RESULT: PASS" if not failures else f"RESULT: FAIL ({len(failures)} failure(s))")
    return lines, failures


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

def parse_args(argv):
    parser = argparse.ArgumentParser(
        description="Verify A/V sync and video time mapping of a BornCut montage render.")
    parser.add_argument("project", help="BornCut project JSON (schema 1, montage_mode 'all')")
    parser.add_argument("montage", help="rendered montage MP4")
    sizes = ", ".join(str(size) for size in DEFAULT_CHUNK_SIZES)
    parser.add_argument("--all-cuts", action="store_true",
                        help="measure every included cut (default: first, last, both sides of every "
                             f"chunk boundary for production chunk sizes {sizes}, VFR-source cuts)")
    parser.add_argument("--out", help="also write the report to this file")
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(argv)
    if not os.path.isfile(args.montage):
        raise SystemExit(f"error: montage file not found: {args.montage}")
    project, cuts = load_cuts(args.project)

    if args.all_cuts:
        measured = list(cuts)
    else:
        measured = select_default_cuts(cuts)
    for cut in cuts:
        cut["measured"] = cut["number"] in {c["number"] for c in measured}

    # ---- output basics ---------------------------------------------------
    out_info = {"expected_frames": sum(c["frames"] for c in cuts)}
    video, v_err = ffprobe_stream(
        args.montage, "v:0",
        "codec_name,width,height,r_frame_rate,avg_frame_rate,nb_frames,nb_read_frames,duration",
        count_frames=True)
    out_info["video"] = video
    out_info["video_probe_error"] = v_err

    decode = subprocess.run(
        ["ffmpeg", "-v", "error", "-xerror", "-nostdin", "-i", args.montage, "-f", "null", "-"],
        capture_output=True, text=True)
    out_info["decode_exit"] = decode.returncode
    out_info["decode_ok"] = decode.returncode == 0
    out_info["decode_error"] = decode.stderr.strip()

    audio, a_err = ffprobe_stream(args.montage, "a:0", "codec_name,sample_rate,channels,duration,start_time")
    out_info["audio"] = audio
    out_info["audio_error"] = a_err

    m_audio, m_err = decode_montage_audio(args.montage)
    out_info["montage_audio_error"] = m_err

    # ---- measurements ----------------------------------------------------
    measure_audio(args.montage, measured, m_audio, m_err)
    for cut in cuts:
        if "audio" not in cut:
            cut["audio"] = []
            cut["audio_skipped"] = not cut["has_audio"]
    measure_video(args.montage, measured)
    for cut in cuts:
        if "video" not in cut:
            cut["video"] = []

    selected_vfr = [c for c in measured if c["is_vfr"]]
    lines, failures = build_report(args, project, cuts, measured, out_info, m_audio, selected_vfr)
    text = "\n".join(lines) + "\n"
    sys.stdout.write(text)
    if args.out:
        try:
            with open(args.out, "w", encoding="utf-8") as f:
                f.write(text)
        except OSError as exc:
            sys.stderr.write(f"error: cannot write report {args.out}: {exc}\n")
            return 1
    return 0 if not failures else 1


if __name__ == "__main__":
    sys.exit(main())
