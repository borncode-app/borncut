"""GES clocked headless video/audio benchmark using an extracted official runtime."""

import argparse
import ctypes as c
import math
import os
from pathlib import Path
import time

from editor_benchmark import FPS, WIDTH, HEIGHT, bind, clips, emit

SECOND = 1_000_000_000
TIME, PAUSED, PLAYING, NULL = 3, 3, 4, 1
FLUSH_ACCURATE = 3
PTR, INT, STR, U64 = c.c_void_p, c.c_int, c.c_char_p, c.c_uint64


class MiniObject(c.Structure):
    _fields_ = [
        ("type", c.c_size_t), ("refcount", INT), ("lockstate", INT),
        ("flags", c.c_uint), ("copy", PTR), ("dispose", PTR), ("free", PTR),
        ("private_uint", c.c_uint), ("private_pointer", PTR),
    ]


class Buffer(c.Structure):
    _fields_ = [("object", MiniObject), ("pool", PTR), ("pts", U64)]


class Error(c.Structure):
    _fields_ = [("domain", c.c_uint), ("code", INT), ("message", STR)]


def ns(frame):
    return (frame * SECOND + FPS // 2) // FPS


class Ges:
    def __init__(self, root, items, total, registry):
        base = root / "bin"
        plugins = root / "lib/gstreamer-1.0"
        scanner = root / "libexec/gstreamer-1.0/gst-plugin-scanner.exe"
        for inherited in ("GST_PLUGIN_PATH", "GST_PLUGIN_PATH_1_0", "GST_DEBUG_FILE"):
            os.environ.pop(inherited, None)
        os.environ.update(
            PATH=str(base) + os.pathsep + str(Path(os.environ["SystemRoot"]) / "System32"),
            GST_PLUGIN_SYSTEM_PATH_1_0=str(plugins),
            GST_PLUGIN_SCANNER_1_0=str(scanner), GST_REGISTRY_1_0=str(registry),
            GST_DEBUG=os.environ.get("GST_DEBUG", "1"),
        )
        self.directory = os.add_dll_directory(str(base))
        # The Windows plugin loader also uses the calling process's DLL search path.
        if not bind(c.WinDLL("kernel32"), "SetDllDirectoryW", INT, c.c_wchar_p)(str(base)):
            raise RuntimeError("Unable to isolate GStreamer DLL search")
        gst = c.CDLL(str(base / "gstreamer-1.0-0.dll"))
        ges = c.CDLL(str(base / "ges-1.0-0.dll"))
        app = c.CDLL(str(base / "gstapp-1.0-0.dll"))
        bind(gst, "gst_init", None, PTR, PTR)(None, None)
        if not bind(ges, "ges_init", INT)():
            raise RuntimeError("ges_init failed")
        self.state = bind(gst, "gst_element_set_state", INT, PTR, INT)
        self.seek = bind(gst, "gst_element_seek_simple", INT, PTR, INT, INT, c.c_int64)
        self.preroll = bind(app, "gst_app_sink_try_pull_preroll", PTR, PTR, U64)
        self.pull = bind(app, "gst_app_sink_try_pull_sample", PTR, PTR, U64)
        self.sample_buffer = bind(gst, "gst_sample_get_buffer", PTR, PTR)
        self.sample_unref = bind(gst, "gst_sample_unref", None, PTR)
        self.bus = bind(gst, "gst_element_get_bus", PTR, PTR)
        self.pop = bind(gst, "gst_bus_timed_pop_filtered", PTR, PTR, U64, INT)
        self.parse_error = bind(gst, "gst_message_parse_error", None, PTR, c.POINTER(PTR), c.POINTER(STR))
        self.dump = bind(gst, "gst_debug_bin_to_dot_file", None, PTR, INT, STR)
        timeline = bind(ges, "ges_timeline_new", PTR)()
        add_track = bind(ges, "ges_timeline_add_track", INT, PTR, PTR)
        caps_from = bind(gst, "gst_caps_from_string", PTR, STR)
        caps_unref = bind(gst, "gst_caps_unref", None, PTR)
        restrict = bind(ges, "ges_track_set_restriction_caps", None, PTR, PTR)
        for kind, restriction in (
            ("audio", "audio/x-raw,rate=48000,channels=2"),
            ("video", f"video/x-raw,width={WIDTH},height={HEIGHT},framerate={FPS}/1"),
        ):
            track = bind(ges, f"ges_{kind}_track_new", PTR)()
            caps = caps_from(restriction.encode())
            restrict(track, caps)
            caps_unref(caps)
            if not add_track(timeline, track):
                raise RuntimeError(f"Failed to add {kind} track")
        layer = bind(ges, "ges_timeline_append_layer", PTR, PTR)(timeline)
        request = bind(ges, "ges_uri_clip_asset_request_sync", PTR, STR, c.POINTER(PTR))
        add = bind(ges, "ges_layer_add_asset", PTR, PTR, PTR, U64, U64, U64, INT)
        get_asset_id = bind(ges, "ges_asset_get_id", STR, PTR)
        field = [bind(ges, f"ges_timeline_element_get_{name}", U64, PTR)
                 for name in ("start", "inpoint", "duration")]
        assets = {}
        for index, (path, start, source_in, source_out) in enumerate(items):
            uri = path.resolve().as_uri().encode()
            if uri not in assets:
                error = PTR()
                asset = request(uri, c.byref(error))
                if not asset:
                    detail = c.cast(error, c.POINTER(Error)).contents.message if error else None
                    raise RuntimeError(f"Cannot discover {uri!r}: {detail!r}")
                if get_asset_id(asset).lower() != uri.lower():
                    raise RuntimeError(f"Unexpected asset URI for {uri!r}")
                assets[uri] = asset
            stamps = (ns(start), ns(source_in), ns(start + source_out - source_in) - ns(start))
            clip = add(layer, assets[uri], *stamps, 6)
            if not clip or tuple(get(clip) for get in field) != stamps:
                raise RuntimeError(f"Wrong GES clip mapping at index {index}: {stamps}")
        bind(ges, "ges_timeline_commit", INT, PTR)(timeline)
        duration = bind(ges, "ges_timeline_get_duration", U64, PTR)(timeline)
        if duration != ns(total):
            raise RuntimeError(f"Wrong GES duration: {duration} != {ns(total)}")
        emit(phase="mapping", clips=len(items), duration_ns=duration, frames=total)
        self.pipeline = bind(ges, "ges_pipeline_new", PTR)()
        parse = bind(gst, "gst_parse_launch", PTR, STR, PTR)
        caps = f"video/x-raw,format=RGBA,width={WIDTH},height={HEIGHT},framerate={FPS}/1"
        self.sink = parse(f'appsink sync=true qos=false caps="{caps}" max-buffers=4'.encode(), None)
        audio = parse(b"fakesink sync=true", None)
        if not self.sink or not audio:
            raise RuntimeError("Failed to construct clocked sinks")
        bind(ges, "ges_pipeline_preview_set_video_sink", None, PTR, PTR)(self.pipeline, self.sink)
        bind(ges, "ges_pipeline_preview_set_audio_sink", None, PTR, PTR)(self.pipeline, audio)
        if not bind(ges, "ges_pipeline_set_timeline", INT, PTR, PTR)(self.pipeline, timeline):
            raise RuntimeError("Failed to attach timeline")

    def picture(self, paused):
        sample = (self.preroll if paused else self.pull)(self.sink, 10 * SECOND)
        if not sample:
            self.fail("preroll timeout" if paused else "playback sample timeout")
        try:
            buffer = self.sample_buffer(sample)
            if not buffer:
                raise RuntimeError("Sample had no buffer")
            pts = c.cast(buffer, c.POINTER(Buffer)).contents.pts
            if pts == 2**64 - 1:
                raise RuntimeError("Sample had no PTS")
            return pts
        finally:
            self.sample_unref(sample)

    def fail(self, reason):
        message = self.pop(self.bus(self.pipeline), 0, 2)
        if message:
            error, debug = PTR(), STR()
            self.parse_error(message, c.byref(error), c.byref(debug))
            reason += f": {c.cast(error, c.POINTER(Error)).contents.message!r}; {debug.value!r}"
        raise RuntimeError(reason)

    def change(self, state):
        if not self.state(self.pipeline, state):
            self.fail(f"GStreamer state change failed: {state}")

    def jump(self, frame):
        if not self.seek(self.pipeline, TIME, FLUSH_ACCURATE, ns(frame)):
            self.fail(f"Accurate seek failed: {frame}")
        return self.picture(True)


def frame_at(pts):
    return (pts * FPS + SECOND // 2) // SECOND


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("runtime", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--registry", type=Path)
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--limit-clips", type=int)
    parser.add_argument("--verify-cuts", action="store_true")
    parser.add_argument("--dump-graph", action="store_true")
    parser.add_argument("--seek-frame", type=int, action="append",
                        help="seek only to the specified frames, in order")
    parser.add_argument("--play-from", type=int, default=0)
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    os.environ["BORNCUT_DATA_DIR"] = str(output)
    os.environ["GST_DEBUG_DUMP_DOT_DIR"] = str(output)
    items, total = clips(args.project)
    if args.limit_clips:
        items = items[:args.limit_clips]
        _, start, first, last = items[-1]
        total = start + last - first
    emit(phase="timeline", clips=len(items), frames=total, fps=FPS, width=WIDTH, height=HEIGHT)
    started = time.perf_counter()
    engine = Ges(args.runtime.resolve(), items, total,
                 args.registry.resolve() if args.registry else output / "registry.bin")
    try:
        engine.change(PAUSED)
        pts = engine.picture(True)
        emit(phase="first", pts_ns=pts, frame=frame_at(pts),
             elapsed_ms=(time.perf_counter() - started) * 1000)
        if args.dump_graph:
            engine.dump(engine.pipeline, 15, b"first-picture")
        if args.verify_cuts:
            mismatches = 0
            samples = 0
            for path, start, first, last in items:
                for offset in sorted({0, last - first - 1}):
                    target = start + offset
                    pts = engine.jump(target)
                    actual = frame_at(pts)
                    mismatches += actual != target
                    samples += 1
                    if args.dump_graph and actual != target:
                        engine.dump(engine.pipeline, 15, f"cut-mismatch-{target}".encode())
                    emit(phase="cut-check", target=target, frame=actual, pts_ns=pts,
                         mapped_source=str(path), mapped_source_frame=first + offset)
            emit(phase="verified", samples=samples, timestamp_mismatches=mismatches)
            if mismatches:
                raise RuntimeError("Some cut endpoint timestamps did not match")
            return
        targets = args.seek_frame or [(index * 7919 + 13) % total for index in range(40)]
        for index, target in enumerate(targets):
            if not 0 <= target < total:
                parser.error(f"Seek frame outside the timeline: {target}")
            started = time.perf_counter()
            pts = engine.jump(target)
            emit(phase="seek", target=target, frame=frame_at(pts), pts_ns=pts,
                 elapsed_ms=(time.perf_counter() - started) * 1000)
            if args.dump_graph and frame_at(pts) != target:
                engine.dump(engine.pipeline, 15, f"seek-mismatch-{index}-{target}".encode())
        if args.seek_frame:
            return
        if not 0 <= args.play_from < total:
            parser.error(f"Playback start outside the timeline: {args.play_from}")
        engine.jump(args.play_from)
        engine.change(PLAYING)
        started = time.perf_counter()
        cuts = {item[1] for item in items}
        maximum = min(total, args.play_from + math.ceil(args.seconds * FPS))
        for _ in range(maximum - args.play_from):
            pts = engine.picture(False)
            frame = frame_at(pts)
            if frame >= maximum:
                break
            emit(phase="steady", pts_ns=pts, frame=frame, cut=frame in cuts,
                 elapsed_ms=(time.perf_counter() - started) * 1000)
    finally:
        engine.change(NULL)


if __name__ == "__main__":
    main()
