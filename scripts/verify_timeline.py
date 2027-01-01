"""Checks a BornCut FCP7 XML timeline against the project it was exported from.

Usage: python scripts/verify_timeline.py <timeline.xml> <project.json> [--mode all|one-game|per-game]
       [--game apex|valorant|unknown] [--out-dir <dir of the xml>]
For a per-game XML pass --mode per-game --game <apex|valorant|unknown>.

Checks structure, rate, 60 fps frame round-trip of every cut, source path URLs, linked audio,
markers, disabled shots, and the song track (offset in/out and fade keyframes). Exit code 0
when every check passes.
"""
import json
import math
import os
import sys
import urllib.parse
import xml.etree.ElementTree as ET

FPS = 60
SONG_FADE_SECONDS = 2.0


def text(el, path):
    found = el.find(path)
    return (found.text or "").strip() if found is not None else ""


def frames_for(seconds):
    """Rust-style round-half-away-from-zero for non-negative seconds at 60 fps."""
    return int(math.floor(max(0.0, seconds) * FPS + 0.5))


def fail(message):
    print("FAIL:", message)
    sys.exit(1)


def main():
    args = sys.argv[1:]
    if len(args) < 2:
        fail("usage: verify_timeline.py <timeline.xml> <project.json> [--mode ..] [--game ..]")
    xml_path, project_path = args[0], args[1]
    opts = {}
    i = 2
    while i < len(args):
        opts[args[i].lstrip("-")] = args[i + 1] if i + 1 < len(args) else ""
        i += 2
    project = json.load(open(project_path, encoding="utf-8"))
    mode = opts.get("mode", "all")
    game = opts.get("game")
    out_dir = opts.get("out-dir", os.path.dirname(os.path.abspath(xml_path)))

    root = ET.parse(xml_path).getroot()
    assert root.tag == "xmeml" and root.attrib.get("version") == "5", "root must be xmeml v5"
    seq = root.find(".//sequence")
    assert seq is not None, "missing sequence"

    # Expected shots for the montage: included shots filtered by mode.
    def included(shot):
        if not shot.get("enabled", True):
            return False
        source = next((f for f in project["files"] if f["id"] == shot["source"]), None)
        if source is None or not os.path.isfile(source["path"]):
            return False
        groups = project.get("group_enabled", {})
        if not groups.get(source["game"], True):
            return False
        if shot["end"] - shot["start"] < 0.1 - 1e-9:
            return False
        return True

    def game_of(shot):
        return next(f["game"] for f in project["files"] if f["id"] == shot["source"])

    shots = [s for s in project["shots"] if included(s)]
    if mode == "one-game" or (mode == "per-game" and game):
        shots = [s for s in shots if game_of(s) == game]
    # mode == all, or per-game without --game: all included shots in project order.

    # Sequence basics.
    seq_rate = seq.find("rate")
    assert text(seq_rate, "timebase") == "60" and text(seq_rate, "ntsc") == "FALSE", "sequence rate must be 60/1 NDF"
    fmt = seq.find("media/video/format/samplecharacteristics")
    assert text(fmt, "width") == "1920" and text(fmt, "height") == "1080", "sequence must be 1920x1080"

    # FCP7 XML defines a <file> fully on first use and later references it by id only.
    file_defs = {}
    for f in root.iter("file"):
        fid = f.attrib.get("id")
        if fid and f.find("pathurl") is not None:
            file_defs[fid] = f

    seq_duration = int(text(seq, "duration"))
    video_tracks = seq.findall("media/video/track")
    assert len(video_tracks) == 1, f"expected 1 video track, got {len(video_tracks)}"
    clips = video_tracks[0].findall("clipitem")
    assert len(clips) == len(shots), f"clip count {len(clips)} != expected shots {len(shots)}"

    max_frame_error = 0.0
    for clip, shot in zip(clips, shots):
        name = text(clip, "name")
        assert name.startswith(shot.get("reason", "")), f"clip name {name!r} does not match shot reason {shot.get('reason')!r}"
        c_in, c_out = int(text(clip, "in")), int(text(clip, "out"))
        exp_in, exp_out = round(shot["start"] * FPS), round(shot["end"] * FPS)
        assert (c_in, c_out) == (exp_in, exp_out), f"{name}: in/out {(c_in, c_out)} != {(exp_in, exp_out)}"
        # Round-trip: frame index back to seconds must land within half a frame of the project range.
        err = max(abs(c_in / FPS - shot["start"]), abs(c_out / FPS - shot["end"]))
        max_frame_error = max(max_frame_error, err)
        assert err <= 0.5 / FPS + 1e-9, f"{name}: round-trip error {err}"
        start = int(text(clip, "start"))
        end = int(text(clip, "end"))
        assert end - start == c_out - c_in, f"{name}: timeline length differs from source in/out"

        file_el = clip.find("file")
        file_id = file_el.attrib.get("id")
        full_file = file_defs.get(file_id)
        assert full_file is not None, f"{name}: file id {file_id!r} has no full definition"
        pathurl = text(full_file, "pathurl")
        assert pathurl.startswith("file://localhost/"), f"{name}: unexpected pathurl {pathurl}"
        local = urllib.parse.unquote(pathurl[len("file://localhost/"):])
        if os.name == "nt" and local.startswith("/") and len(local) > 2 and local[2] == ":":
            local = local[1:]
        if local.startswith("\\\\") is False and local.startswith("/"):
            local = local[1:]
        norm = lambda p: os.path.normcase(os.path.normpath(p))
        src = next(f for f in project["files"] if f["id"] == shot["source"])
        expected_local = norm(src["path"])
        if opts.get("copy-media"):
            assert norm(os.path.dirname(local)) == norm(os.path.join(out_dir, "media")), (
                f"{name}: copied source not inside the media folder: {local}"
            )
            assert norm(os.path.basename(local)) == norm(os.path.basename(src["path"])), (
                f"{name}: copied file name differs: {local}"
            )
            assert os.path.isfile(local), f"{name}: copied source does not exist: {local}"
            assert os.path.getsize(local) == os.path.getsize(src["path"]), f"{name}: copied size differs"
        else:
            assert norm(local) == expected_local, f"{name}: pathurl {local!r} != source {src['path']!r}"
            assert os.path.isfile(local), f"{name}: source path does not exist: {local}"
        assert text(full_file, "rate/timebase") == "60", f"{name}: file rate must be 60"
        assert file_id, f"{name}: file has no id"

        # Links: video + its two audio channel clips at the same in/out.
        link_refs = [(text(l, "mediatype"), text(l, "linkclipref")) for l in clip.findall("link")]
        video_ref = clip.attrib["id"]
        assert ("video", video_ref) in link_refs, f"{name}: video clip does not link to itself"
        audio_tracks = seq.findall("media/audio/track")
        for mediatype, ref in link_refs:
            if mediatype != "audio":
                continue
            found = None
            for track in audio_tracks:
                for a in track.findall("clipitem"):
                    if a.attrib.get("id") == ref:
                        found = a
            assert found is not None, f"{name}: link points to missing audio clip {ref}"
            assert int(text(found, "in")) == c_in and int(text(found, "out")) == c_out, (
                f"{name}: linked audio {ref} range differs from video"
            )
            linked_file = found.find("file")
            assert linked_file is not None, f"{name}: linked audio {ref} has no file reference"
            assert linked_file.attrib.get("id") == file_id, (
                f"{name}: linked audio {ref} points at a different file"
            )

    # Markers: one per shot at its timeline position, comment carries game, kind and source range.
    markers = seq.findall("marker")
    assert len(markers) == len(shots), f"marker count {len(markers)} != {len(shots)}"
    cursor = 0
    for marker, shot in zip(markers, shots):
        comment = text(marker, "comment")
        game_name = {"apex": "Apex Legends", "valorant": "Valorant", "unknown": "Unknown"}[game_of(shot)]
        assert f"Game: {game_name};" in comment and "Kind: " in comment and "Source: " in comment, (
            f"marker comment incomplete: {comment}"
        )
        m_in, m_out = int(text(marker, "in")), int(text(marker, "out"))
        assert m_in == cursor, f"marker at frame {m_in}, expected timeline position {cursor}"
        assert m_out == -1, f"marker out should be -1, got {m_out}"
        assert text(marker, "name").endswith(f" - {game_name}"), f"marker name lacks game: {text(marker, 'name')}"
        cursor += round(shot["end"] * FPS) - round(shot["start"] * FPS)
    assert cursor == seq_duration, f"timeline length {cursor} != sequence duration {seq_duration}"

    # Song track: two channel clips with Audio Levels levels + fade keyframes. A song offset
    # trims the source in-point (<in> moves, the clip still starts at timeline frame 0), and fade
    # keyframes use source-time coordinates within [in, out].
    music = project.get("music")
    audio_tracks = seq.findall("media/audio/track")
    music_clips = [
        c for t in audio_tracks for c in t.findall("clipitem")
        if c.attrib.get("id", "").startswith("clipitem-m")
    ]
    total_secs = sum(s["end"] - s["start"] for s in shots)
    if music:
        assert len(music_clips) == 2, f"expected 2 song channel clips, got {len(music_clips)}"
        level = project.get("export", {}).get("music_level", 80) / 100.0
        try:
            song_duration = float(music.get("duration", 0.0))
        except (TypeError, ValueError):
            song_duration = 0.0
        if not math.isfinite(song_duration) or song_duration < 0.0:
            song_duration = 0.0
        try:
            offset = float(music.get("offset", 0.0))
        except (TypeError, ValueError):
            offset = 0.0
        if not math.isfinite(offset):
            offset = 0.0
        offset = min(max(offset, 0.0), song_duration)
        source_frames = max(1, frames_for(song_duration))
        # The exporter clamps <in> to source_frames - 1 so the clip is never empty.
        in_frame = min(frames_for(offset), max(0, source_frames - 1))
        clip_frames = min(source_frames - in_frame, max(1, seq_duration))
        remaining = max(0.0, song_duration - offset)
        fade_frames = min(
            frames_for(min(SONG_FADE_SECONDS, remaining / 2.0)),
            clip_frames,
        )
        for clip in music_clips:
            c_in, c_out = int(text(clip, "in")), int(text(clip, "out"))
            c_start, c_end = int(text(clip, "start")), int(text(clip, "end"))
            assert c_in == in_frame, f"song in {c_in} != expected {in_frame} (offset {offset:.3f} s)"
            assert c_out == in_frame + clip_frames, (
                f"song out {c_out} != in {in_frame} + clip frames {clip_frames}"
            )
            assert c_start == 0, f"song timeline start {c_start} != 0"
            assert c_end == clip_frames, f"song timeline end {c_end} != clip frames {clip_frames}"
            assert int(text(clip, "duration")) == source_frames, (
                f"song clip duration {text(clip, 'duration')} != source frames {source_frames}"
            )
            params = clip.findall("filter/effect/parameter")
            assert any(text(p, "name") == "Level" for p in params), "song clip lacks Audio Levels"
            keyframes = clip.findall("filter/effect/parameter/keyframe")
            if fade_frames >= 3:
                assert len(keyframes) == 2, f"expected 2 fade keyframes, got {len(keyframes)}"
                whens = [int(text(k, "when")) for k in keyframes]
                expected_whens = [c_out - fade_frames, c_out]
                assert whens == expected_whens, (
                    f"fade keyframes {whens} != {expected_whens} (song clip source time {c_in}..{c_out})"
                )
                for when in whens:
                    assert c_in <= when <= c_out, f"fade keyframe {when} outside song clip {c_in}..{c_out}"
                values = [float(text(k, "value")) for k in keyframes]
                assert abs(values[0] - level) < 1e-3 and abs(values[1]) < 1e-6, f"fade values {values}"
            else:
                assert not keyframes, f"song should not fade (fade frames {fade_frames}), got {keyframes}"
    else:
        assert not music_clips, "song clips present without project music"

    print(
        f"OK {os.path.basename(xml_path)}: {len(clips)} clips, sequence {seq_duration} frames "
        f"({total_secs:.2f} s), {len(markers)} markers, max frame round-trip error {max_frame_error * 1000:.2f} ms, "
        f"{'song included' if music else 'no song'}"
    )


if __name__ == "__main__":
    main()
