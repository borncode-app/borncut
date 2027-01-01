"""Compares BornCut's Apex project against the POC events.csv / cuts.csv.

Usage: python scripts/compare_apex_events.py <project.json> <events.csv> [cuts.csv]

Events are matched per source by (kind, onset, end, score). Shots are matched per source by
(start frame), with the documented differences:
  * POC rows shorter than MIN_SHOT_SECONDS (0.10 s = 6 frames) are stored as 6 frames
    (the POC 0.05 s rows = 3 frames become 0.10 s).
  * POC category/reason strings map to BornCut ShotKind + labels.
Exit code 0 when every difference is one of the expected ones, 1 otherwise.
"""
import csv
import json
import sys
from collections import defaultdict

EVENT_MAP = {
    "knocked_down": "knocked_down",
    "eliminated": "eliminated",
    "assist_knocked_down": "assist",
}
MIN_FRAMES = 6
FPS = 60


def expected_kind(row):
    category = row["category"]
    if category == "own_fight":
        return "fight" if int(row["knock_count"]) >= 2 else "knocked_down"
    if category == "assist_knock":
        return "assist"
    if category == "elimination":
        return "eliminated"
    return category


def expected_reason(row):
    category = row["category"]
    if category == "own_fight":
        text = f"Fight ({int(row['knock_count'])} knocks)" if int(row["knock_count"]) >= 2 else "Knocked down"
        if "eliminated" in row["event_type"]:
            text += " + elimination"
        return text
    if category == "assist_knock":
        return "Assist"
    if category == "elimination":
        return "Eliminated" if row["reason"].startswith("elim_validated") else "Eliminated (unsupported)"
    return row["reason"]


def main():
    project_path, events_path = sys.argv[1], sys.argv[2]
    cuts_path = sys.argv[3] if len(sys.argv) > 3 else None
    with open(project_path, encoding="utf-8") as f:
        project = json.load(f)
    file_name = {f["id"]: f["name"] for f in project["files"]}
    file_duration = {f["name"]: f["duration"] for f in project["files"]}

    problems = []
    notes = []

    # ---- Events -----------------------------------------------------------
    poc_events = defaultdict(list)
    with open(events_path, encoding="utf-8-sig", newline="") as f:
        for row in csv.DictReader(f):
            poc_events[row["source"]].append(row)
    bc_events = defaultdict(list)
    for event in project.get("events", []):
        name = file_name.get(event["source"])
        kind = EVENT_MAP.get(event["kind"], event["kind"])
        bc_events[name].append(event | {"mapped_kind": kind})

    event_total_poc = sum(len(v) for v in poc_events.values())
    event_total_bc = sum(len(v) for v in bc_events.values())
    print(f"events: POC {event_total_poc}, BornCut {event_total_bc}")
    event_mismatches = 0
    clamped_events = 0
    for source in sorted(set(poc_events) | set(bc_events)):
        poc = sorted(poc_events.get(source, []), key=lambda r: (float(r["onset_sec"]), float(r["end_sec"]), r["event_type"]))
        bc = bc_events.get(source, [])
        used = [False] * len(bc)
        for row in poc:
            kind = EVENT_MAP[row["event_type"]]
            onset = float(row["onset_sec"])
            end = float(row["end_sec"])
            if kind == "assist":
                score = float(row["assist_score"])
            elif kind == "eliminated":
                score = float(row["peak_elim_score"])
            else:
                score = float(row["peak_kd_score"])
            # BornCut clamps every event end to the media duration reported by ffmpeg -i, while the
            # POC CSV can show an end past the end of the file (e.g. 120.500 for a 120.48 s clip).
            expected_end = min(end, file_duration.get(source, end))
            found = None
            for i, event in enumerate(bc):
                if used[i]:
                    continue
                if (event["mapped_kind"] == kind and abs(event["start"] - onset) < 0.001
                        and abs(event["end"] - expected_end) < 0.001):
                    found = i
                    break
            if found is None:
                event_mismatches += 1
                print(f"  EVENT MISSING in BornCut: {source} {row['event_type']} {onset:.3f}-{end:.3f} (event_id {row['event_id']})")
                continue
            used[found] = True
            event = bc[found]
            if abs(event["score"] - score) > 0.0006:
                event_mismatches += 1
                print(f"  EVENT SCORE differs: {source} {row['event_type']} {onset:.3f}: POC {score} vs BornCut {event['score']}")
            if abs(event["start"] - onset) > 1e-6 or end - expected_end > 1e-6:
                notes.append(f"event end clamped to duration {file_duration[source]:.2f} s: {source} {row['event_type']} POC end {end:.3f} -> BornCut {event['end']:.3f} (event_id {row['event_id']})")
                clamped_events += 1
            elif abs(event["end"] - end) > 1e-6:
                notes.append(f"event time rounded: {source} {row['event_type']} {onset:.3f}-{end:.3f} vs {event['start']:.6f}-{event['end']:.6f}")
        for i, event in enumerate(bc):
            if not used[i]:
                event_mismatches += 1
                print(f"  EVENT EXTRA in BornCut: {source} {event['mapped_kind']} {event['start']:.3f}-{event['end']:.3f}")
    print(f"event mismatches: {event_mismatches} (ends clamped to the file duration: {clamped_events})")
    print("event kinds: POC", {k: sum(1 for v in poc_events.values() for r in v if EVENT_MAP[r['event_type']] == k) for k in ("knocked_down", "assist", "eliminated")},
          "| BornCut", {k: sum(1 for v in bc_events.values() for e in v if e['mapped_kind'] == k) for k in ("knocked_down", "assist", "eliminated")})

    # ---- Shots (cuts.csv) --------------------------------------------------
    if cuts_path:
        poc_cuts = defaultdict(list)
        with open(cuts_path, encoding="utf-8-sig", newline="") as f:
            for row in csv.DictReader(f):
                poc_cuts[row["source"]].append(row)
        bc_shots = defaultdict(list)
        for shot in project.get("shots", []):
            name = file_name.get(shot["source"])
            start_frame = round(shot["start"] * FPS)
            end_frame = round(shot["end"] * FPS)
            bc_shots[name].append(shot | {"start_frame": start_frame, "end_frame": end_frame})
        print()
        print(f"shots: POC cuts.csv {sum(len(v) for v in poc_cuts.values())}, BornCut {sum(len(v) for v in bc_shots.values())}")
        shot_problems = 0
        kinds = defaultdict(int)
        converted = 0
        clamped = 0
        for source in sorted(set(poc_cuts) | set(bc_shots)):
            poc = sorted(poc_cuts.get(source, []), key=lambda r: (int(r["in_frame"]), int(r["out_frame"])))
            bc = bc_shots.get(source, [])
            used = [False] * len(bc)
            for row in poc:
                in_frame = int(row["in_frame"])
                out_frame = int(row["out_frame"])
                poc_frames = out_frame - in_frame
                frames = max(poc_frames, MIN_FRAMES)
                if frames != poc_frames:
                    converted += 1
                if in_frame + frames > round(file_duration[source] * FPS):
                    # clamp to the source end
                    limit = int(round(file_duration[source] * FPS))
                    if in_frame < limit:
                        frames = limit - in_frame
                    else:
                        frames = max(1, limit - in_frame)
                    clamped += 1
                out_frame = in_frame + frames
                kind = expected_kind(row)
                found = None
                for i, shot in enumerate(bc):
                    if used[i]:
                        continue
                    if shot["start_frame"] == in_frame:
                        found = i
                        break
                if found is None:
                    shot_problems += 1
                    print(f"  SHOT MISSING in BornCut: {source} in={in_frame} ({row['category']}) POC cut {row['cut_id']}")
                    continue
                used[found] = True
                shot = bc[found]
                kinds[shot["kind"]] += 1
                enabled = row["enabled"] == "1"
                if shot["start_frame"] != in_frame or shot["end_frame"] != out_frame:
                    shot_problems += 1
                    print(f"  SHOT RANGE differs: {source} POC {in_frame}-{out_frame} (was {poc_frames} frames) vs BornCut {shot['start_frame']}-{shot['end_frame']} cut {row['cut_id']}")
                if shot["kind"] != kind:
                    shot_problems += 1
                    print(f"  SHOT KIND differs: {source} in={in_frame} POC {kind} ({row['category']}) vs BornCut {shot['kind']} cut {row['cut_id']}")
                if shot["enabled"] != enabled:
                    shot_problems += 1
                    print(f"  SHOT ENABLED differs: {source} in={in_frame} POC {row['enabled']} ({row['category']}/{row['reason'][:30]}) vs BornCut {shot['enabled']} cut {row['cut_id']}")
                if shot["reason"] != expected_reason(row):
                    shot_problems += 1
                    print(f"  SHOT REASON differs: {source} in={in_frame} POC {row['reason'][:40]!r} -> expected {expected_reason(row)!r} vs BornCut {shot['reason']!r}")
                if abs(shot["score"] - float(row["score"])) > 0.0006:
                    shot_problems += 1
                    print(f"  SHOT SCORE differs: {source} in={in_frame} POC {row['score']} vs BornCut {shot['score']}")
            for i, shot in enumerate(bc):
                if not used[i]:
                    shot_problems += 1
                    print(f"  SHOT EXTRA in BornCut: {source} {shot['start_frame']}-{shot['end_frame']} {shot['kind']} {shot['reason']!r}")
        print(f"shot mismatches: {shot_problems} (short rows extended to 0.10 s: {converted}, clamped: {clamped})")
        print("BornCut shot kinds:", dict(sorted(kinds.items())))
        counts = defaultdict(int)
        for shot in project.get("shots", []):
            counts[(shot["kind"], shot["enabled"])] += 1
        print("BornCut kind/enabled:", {f"{k[0]}/{'on' if k[1] else 'off'}": v for k, v in sorted(counts.items())})
        poc_enabled = sum(1 for v in poc_cuts.values() for r in v if r["enabled"] == "1")
        print(f"enabled shots: POC {poc_enabled}, BornCut {sum(1 for s in project['shots'] if s['enabled'])}")
        if shot_problems:
            problems.append("shots")

    if notes:
        print()
        print(f"{len(notes)} notes:")
        for line in notes[:12]:
            print("  ", line)
    if event_mismatches:
        problems.append("events")
    print()
    print("COMPARE RESULT:", "OK (only expected differences)" if not problems and not event_mismatches else "MISMATCHES FOUND")
    sys.exit(0 if not problems else 1)


if __name__ == "__main__":
    main()
