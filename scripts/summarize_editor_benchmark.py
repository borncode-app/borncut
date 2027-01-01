"""Summarize the separate submission and graph-pull benchmark boundaries."""

import argparse
import csv
import json
import math
from pathlib import Path
import statistics


def resources(run):
    with (run / "root-process.csv").open(newline="", encoding="utf-8-sig") as stream:
        rows = list(csv.DictReader(stream))
    return {
        "last_sample_cpu_s": max(float(row["cpu_s"]) for row in rows if row["cpu_s"]),
        "peak_working_MiB": max(int(row["working_bytes"]) for row in rows) / 2**20,
        "peak_private_MiB": max(int(row["private_bytes"]) for row in rows) / 2**20,
    }


def mlt(text):
    records = [json.loads(line) for line in text.splitlines()]
    first = next(row for row in records if row["phase"] == "first")
    seeks = [row for row in records if row["phase"] == "seek"]
    times = sorted(row["elapsed_ms"] for row in seeks)
    steady = [row for row in records if row["phase"] == "steady"]
    intervals = [(b["elapsed_ms"] - a["elapsed_ms"], b["cut"])
                 for a, b in zip(steady, steady[1:])]
    return {
        "first_graph_image_ms": first["elapsed_ms"],
        "seek_median_ms": statistics.median(times),
        "seek_p95_ms": times[math.ceil(0.95 * len(times)) - 1],
        "seek_positions_matching": sum(row["target"] == row["frame"] for row in seeks),
        "pulls": len(steady),
        "pull_positions_matching": sum(row["frame"] == index for index, row in enumerate(steady)),
        "pulls_by_60s": sum(row["elapsed_ms"] < 60_000 for row in steady),
        "final_pull_ms": steady[-1]["elapsed_ms"],
        "longest_pull_gap_ms": max(gap for gap, _ in intervals),
        "longest_cut_pull_gap_ms": max(gap for gap, cut in intervals if cut),
    }


def clocked(text, cuts):
    records = [json.loads(line) for line in text.splitlines()]
    first = next(row for row in records if row["phase"] == "first")
    seeks = [row for row in records if row["phase"] == "seek"]
    times = sorted(row["elapsed_ms"] for row in seeks)
    visible = [row for row in records if row["phase"] == "steady" and row.get("rendered", True)]
    frames = {row["frame"] for row in visible}
    intervals = [
        (b["elapsed_ms"] - a["elapsed_ms"], any(a["frame"] < cut <= b["frame"] for cut in cuts))
        for a, b in zip(visible, visible[1:])
    ]
    return {
        "first_image_ms": first["elapsed_ms"],
        "seek_median_ms": statistics.median(times) if times else None,
        "seek_p95_ms": times[math.ceil(0.95 * len(times)) - 1] if times else None,
        "seek_positions_matching": sum(row["target"] == row["frame"] for row in seeks),
        "distinct": len(frames),
        "timeline_skips_within_span": max(frames) - min(frames) + 1 - len(frames),
        "first_frame": min(frames),
        "last_frame": max(frames),
        "distinct_by_60s": len({row["frame"] for row in visible if row["elapsed_ms"] < 60_000}),
        "last_frame_ms": visible[-1]["elapsed_ms"],
        "longest_gap_ms": max((gap for gap, _ in intervals), default=None),
        "longest_cut_gap_ms": max((gap for gap, cut in intervals if cut), default=None),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", type=Path)
    parser.add_argument("--manifest", type=Path, help="frames.json for clocked runs")
    args = parser.parse_args()
    cuts = set()
    if args.manifest:
        cuts = {row["timeline_in"] for row in json.loads(args.manifest.read_text(encoding="utf-8-sig"))}
    for run in sorted(args.runs.iterdir()):
        status = run / "process.txt"
        if not status.is_file():
            continue
        info = status.read_text(encoding="utf-8-sig").strip()
        if "exit=0 " not in info:
            print(json.dumps({"run": run.name, "process": info}))
            continue
        text = (run / "stdout.txt").read_text(encoding="utf-8-sig")
        if run.name.endswith(("-ges", "-mlt-realtime")):
            measurements = clocked(text, cuts)
        elif run.name.endswith("-mlt"):
            measurements = mlt(text)
        else:
            measurements = {"probe": [line for line in text.splitlines() if line.startswith(
                ("clips ", "cold_start_ms ", "exact_seek_wall_ms ", "steady ", "interval_ms ", "cuts "))]
            }
        print(json.dumps({"run": run.name, "process": info, **resources(run), **measurements}))


if __name__ == "__main__":
    main()
