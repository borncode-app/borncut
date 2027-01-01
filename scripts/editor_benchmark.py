"""Windows timeline adapter experiment. Logs JSON lines; never launches a window."""

import argparse
import ctypes as c
import hashlib
import json
import math
import os
from pathlib import Path
import queue
import time
import xml.etree.ElementTree as ET

FPS = 60
WIDTH = 854
HEIGHT = 480


def emit(**record):
    print(json.dumps(record), flush=True)


def clips(project_path):
    project = json.loads(project_path.read_text(encoding="utf-8-sig"))
    if project.get("music"):
        raise ValueError("Use a song-free fixture")
    files = {item["id"]: item for item in project["files"]}
    groups = project.get("group_enabled", {})
    cursor = 0
    result = []
    for shot in project["shots"]:
        if not shot["enabled"] or shot["end"] - shot["start"] < 0.10:
            continue
        source = files.get(shot["source"])
        if not source or not groups.get(source.get("game", "unknown"), True):
            continue
        path = Path(source["path"])
        if not path.is_file():
            raise FileNotFoundError(path)
        start = math.floor(shot["start"] * FPS + 0.5)
        end = max(start + 1, math.floor(shot["end"] * FPS + 0.5))
        result.append((path, cursor, start, end))
        cursor += end - start
    if not result:
        raise ValueError("No included shots")
    return result, cursor


def mlt_xml(items, output):
    root = ET.Element("mlt", producer="timeline")
    ET.SubElement(root, "profile", width=str(WIDTH), height=str(HEIGHT),
                  progressive="1", sample_aspect_num="1", sample_aspect_den="1",
                  display_aspect_num="16", display_aspect_den="9",
                  frame_rate_num=str(FPS), frame_rate_den="1", colorspace="709")
    sources = {}
    for path, _, _, _ in items:
        if path not in sources:
            source = sources[path] = f"source{len(sources)}"
            node = ET.SubElement(root, "chain", id=source)
            ET.SubElement(node, "property", name="resource").text = str(path)
            ET.SubElement(node, "property", name="mlt_service").text = "avformat"
    playlist = ET.SubElement(root, "playlist", id="timeline")
    for path, _, start, end in items:
        ET.SubElement(playlist, "entry", producer=sources[path],
                      attrib={"in": str(start), "out": str(end - 1)})
    ET.ElementTree(root).write(output, encoding="utf-8", xml_declaration=True)


def ges_xml(items, output):
    """Serialize matching frame boundaries; use absolute endpoints to avoid gaps."""
    def stamp(frame):
        return (frame * 1_000_000_000 + FPS // 2) // FPS

    root = ET.Element("ges", version="0.7")
    project = ET.SubElement(root, "project")
    assets = ET.SubElement(project, "ressources")
    sources = {path: path.resolve().as_uri() for path, _, _, _ in items}
    for uri in sources.values():
        ET.SubElement(assets, "asset", id=uri, attrib={"extractable-type-name": "GESUriClip"})
    timeline = ET.SubElement(project, "timeline")
    for index, (kind, name, caps) in enumerate((
        (2, "audio", "rate=(int)48000, channels=(int)2"),
        (4, "video", f"width=(int){WIDTH}, height=(int){HEIGHT}, framerate=(fraction){FPS}/1"),
    )):
        restriction = f"{name}/x-raw, {caps}"
        escaped = restriction.replace(",", r"\,").replace(" ", r"\ ").replace("=", r"\=")
        escaped = escaped.replace("(", r"\(").replace(")", r"\)")
        ET.SubElement(timeline, "track", caps=f"{name}/x-raw", attrib={
            "track-type": str(kind), "track-id": str(index),
            "properties": f'properties, restriction-caps=(string)"{escaped}";',
        })
    layer = ET.SubElement(timeline, "layer", priority="0")
    for index, (path, cursor, start, end) in enumerate(items):
        ET.SubElement(layer, "clip", id=str(index), attrib={
            "asset-id": sources[path], "type-name": "GESUriClip", "layer-priority": "0",
            "track-types": "6", "start": str(stamp(cursor)), "inpoint": str(stamp(start)),
            "duration": str(stamp(cursor + end - start) - stamp(cursor)), "rate": "0",
        })
    ET.ElementTree(root).write(output, encoding="utf-8", xml_declaration=True)


def bind(dll, name, result, *args):
    function = getattr(dll, name)
    function.restype = result
    function.argtypes = args
    return function


class Mlt:
    """Direct synchronous graph pull; neither a real audio clock nor a swap chain."""

    def __init__(self, runtime, xml):
        os.environ.update(MLT_REPOSITORY=str(runtime / "lib/mlt"),
                          MLT_DATA=str(runtime / "share/mlt"))
        self.directory = os.add_dll_directory(str(runtime))
        if not bind(c.WinDLL("kernel32"), "SetDllDirectoryW", c.c_int, c.c_wchar_p)(str(runtime)):
            raise RuntimeError("Cannot set the isolated MLT DLL search directory")
        dll = c.CDLL(str(runtime / "libmlt-7.dll"))
        self.dll = dll
        p, i, s = c.c_void_p, c.c_int, c.c_char_p
        setenv = bind(c.CDLL("msvcrt"), "_putenv", i, s)
        setenv(f"MLT_DATA={runtime / 'share/mlt'}".encode())
        if not bind(dll, "mlt_factory_init", p, s)(str(runtime / "lib/mlt").encode()):
            raise RuntimeError("MLT factory failed")
        profile = bind(dll, "mlt_profile_init", p, s)(None)
        self.producer = bind(dll, "mlt_factory_producer", p, p, s, s)(
            profile, b"xml", str(xml).encode("utf-8"))
        if not self.producer:
            raise RuntimeError("MLT could not load timeline XML")
        self.length = bind(dll, "mlt_producer_get_playtime", i, p)(self.producer)
        self.service = bind(dll, "mlt_producer_service", p, p)(self.producer)
        self.seek = bind(dll, "mlt_producer_seek", i, p, i)
        self.get = bind(dll, "mlt_service_get_frame", i, p, c.POINTER(p), i)
        self.image = bind(dll, "mlt_frame_get_image", i, p, c.POINTER(p),
                          c.POINTER(i), c.POINTER(i), c.POINTER(i), i)
        self.audio = bind(dll, "mlt_frame_get_audio", i, p, c.POINTER(p),
                          c.POINTER(i), c.POINTER(i), c.POINTER(i), c.POINTER(i))
        self.close = bind(dll, "mlt_frame_close", None, p)
        self.position = bind(dll, "mlt_frame_get_position", i, p)
        self.original_position = bind(dll, "mlt_frame_original_position", i, p)
        self.original_producer = bind(dll, "mlt_frame_get_original_producer", p, p)
        self.cut_parent = bind(dll, "mlt_producer_cut_parent", p, p)
        self.producer_properties = bind(dll, "mlt_producer_properties", p, p)
        self.properties = bind(dll, "mlt_frame_properties", p, p)
        self.get_int = bind(dll, "mlt_properties_get_int", i, p, s)
        self.get_string = bind(dll, "mlt_properties_get", s, p, s)

    def frame(self, target=None, fingerprint=False, check_source=None):
        if target is not None and self.seek(self.producer, target):
            raise RuntimeError(f"MLT seek failed: {target}")
        frame = c.c_void_p()
        if self.get(self.service, c.byref(frame), 0) or not frame:
            raise RuntimeError("MLT frame acquisition failed")
        try:
            if self.get_int(self.properties(frame), b"test_image"):
                raise RuntimeError("MLT returned a placeholder")
            pixels = c.c_void_p()
            fmt, width, height = map(c.c_int, (2, WIDTH, HEIGHT))
            if self.image(frame, c.byref(pixels), c.byref(fmt), c.byref(width),
                          c.byref(height), 0) or not pixels:
                raise RuntimeError("MLT image decode failed")
            pcm = c.c_void_p()
            audio_format, rate, channels, count = map(c.c_int, (1, 48000, 2, 800))
            if self.audio(frame, c.byref(pcm), c.byref(audio_format), c.byref(rate),
                          c.byref(channels), c.byref(count)) or not pcm:
                raise RuntimeError("MLT audio decode failed")
            digest = None
            if fingerprint:
                if (width.value, height.value, fmt.value) != (WIDTH, HEIGHT, 2):
                    raise RuntimeError(f"Unexpected image: {width.value}x{height.value} format {fmt.value}")
                digest = hashlib.sha256(c.string_at(pixels, WIDTH * HEIGHT * 4)).hexdigest()
            if check_source:
                path, source_frame = check_source
                producer = self.original_producer(frame)
                if not producer:
                    raise RuntimeError(f"Missing source producer for {target}")
                props = self.producer_properties(self.cut_parent(producer))
                resource = self.get_string(props, b"resource")
                actual = self.original_position(frame)
                if not resource or Path(resource.decode()).resolve() != path.resolve() or actual != source_frame:
                    raise RuntimeError(f"Source mismatch at {target}: {resource!r}:{actual}, "
                                       f"expected {path}:{source_frame}")
            return self.position(frame), digest
        finally:
            self.close(frame)


def run_mlt(runtime, xml, items, total, seconds):
    started = time.perf_counter()
    engine = Mlt(runtime, xml)
    if engine.length != total:
        raise RuntimeError(f"MLT duration mismatch: {engine.length} != {total}")
    position, _ = engine.frame(0)
    emit(phase="first", elapsed_ms=(time.perf_counter() - started) * 1000, frame=position)
    for index in range(40):
        target = (index * 7919 + 13) % total
        started = time.perf_counter()
        position, _ = engine.frame(target)
        emit(phase="seek", target=target, frame=position,
             elapsed_ms=(time.perf_counter() - started) * 1000)
    cuts = {clip[1] for clip in items}
    position, digest = engine.frame(0, fingerprint=True)
    emit(phase="steady", frame=position, elapsed_ms=0, cut=True, digest=digest)
    started = time.perf_counter()
    for target in range(1, min(total, round(seconds * FPS))):
        cut = target in cuts
        position, digest = engine.frame(fingerprint=cut)
        remaining = started + target / FPS - time.perf_counter()
        if remaining > 0:
            time.sleep(remaining)
        emit(phase="steady", frame=position, expected=target, cut=cut, digest=digest,
             elapsed_ms=(time.perf_counter() - started) * 1000)


def verify_mlt(runtime, xml, items, total):
    engine = Mlt(runtime, xml)
    if engine.length != total:
        raise RuntimeError(f"MLT duration mismatch: {engine.length} != {total}")
    verified = 0
    for path, cursor, start, end in items:
        for offset in sorted({0, end - start - 1}):
            position, digest = engine.frame(cursor + offset, fingerprint=True,
                                            check_source=(path, start + offset))
            if position != cursor + offset:
                raise RuntimeError(f"Unexpected timeline position {position}")
            emit(phase="mapping", frame=position, source=str(path),
                 source_frame=start + offset, digest=digest)
            verified += 1
    emit(phase="verified", samples=verified, duration_frames=total)


def run_mlt_realtime(runtime, xml, items, total, seconds):
    """Run SDL2 consumer read-ahead with explicitly checked dummy drivers."""
    started = time.perf_counter()
    engine = Mlt(runtime, xml)
    if engine.length != total:
        raise RuntimeError(f"MLT duration mismatch: {engine.length} != {total}")
    dll = engine.dll
    p, i, s = c.c_void_p, c.c_int, c.c_char_p
    sdl = c.CDLL(str(runtime / "SDL2.dll"))
    setenv = bind(sdl, "SDL_setenv", i, s, s, i)
    for variable, value in (
        (b"SDL_VIDEODRIVER", b"dummy"), (b"SDL_AUDIODRIVER", b"dummy"),
        (b"SDL_RENDER_DRIVER", b"software"),
    ):
        if setenv(variable, value, 1):
            raise RuntimeError(f"Could not isolate SDL: {variable!r}")
    for subsystem in ("Video", "Audio"):
        initialize = bind(sdl, f"SDL_{subsystem}Init", i, s)
        driver = bind(sdl, f"SDL_GetCurrent{subsystem}Driver", s)
        if initialize(b"dummy") or driver() != b"dummy":
            raise RuntimeError(f"SDL {subsystem} dummy driver unavailable: {driver()!r}")
    description = (
        f"width={WIDTH}\nheight={HEIGHT}\nframe_rate_num={FPS}\nframe_rate_den=1\n"
        "progressive=1\nsample_aspect_num=1\nsample_aspect_den=1\n"
        "display_aspect_num=16\ndisplay_aspect_den=9\ncolorspace=709\n"
    )
    profile = bind(dll, "mlt_profile_load_string", p, s)(description.encode())
    if not profile or bind(dll, "mlt_profile_fps", c.c_double, p)(profile) != FPS:
        raise RuntimeError("Could not create the SDL2 consumer benchmark profile")
    consumer = bind(dll, "mlt_factory_consumer", p, p, s, p)(profile, b"sdl2", None)
    if not consumer:
        raise RuntimeError("MLT SDL2 consumer unavailable")
    properties = bind(dll, "mlt_consumer_properties", p, p)(consumer)
    set_int = bind(dll, "mlt_properties_set_int", i, p, s, i)
    for key, value in (
        (b"real_time", 1), (b"buffer", 12), (b"prefill", 6), (b"width", WIDTH),
        (b"height", HEIGHT), (b"frequency", 48000), (b"channels", 2),
    ):
        set_int(properties, key, value)
    if bind(dll, "mlt_consumer_connect", i, p, p)(consumer, engine.service):
        raise RuntimeError("Could not connect MLT SDL2 consumer")
    to_frame = bind(dll, "mlt_event_data_to_frame", p, p)
    events = queue.SimpleQueue()
    callback = c.CFUNCTYPE(None, p, p, p)

    @callback
    def on_show(_properties, _listener, data):
        frame = to_frame(data)
        rendered = engine.get_int(engine.properties(frame), b"rendered") != 0
        events.put((time.perf_counter(), engine.position(frame), rendered))

    if not bind(dll, "mlt_events_listen", p, p, p, s, callback)(
        properties, None, b"consumer-frame-show", on_show
    ):
        raise RuntimeError("Could not listen for SDL2 frame events")
    consumer_started = time.perf_counter()
    if bind(dll, "mlt_consumer_start", i, p)(consumer):
        raise RuntimeError("Could not start MLT SDL2 consumer")
    first = None
    cuts = {item[1] for item in items}
    try:
        while True:
            now, position, rendered = events.get(timeout=12)
            if first is None:
                if not rendered:
                    if now - consumer_started >= 12:
                        raise RuntimeError("SDL2 consumer did not render a picture in 12 seconds")
                    continue
                first = now
                emit(phase="first", frame=position, elapsed_ms=(now - started) * 1000,
                     consumer_start_ms=(now - consumer_started) * 1000)
            if now - first >= seconds or position >= total - 1:
                break
            emit(phase="steady", frame=position, rendered=rendered, cut=position in cuts,
                 elapsed_ms=(now - first) * 1000)
    finally:
        bind(dll, "mlt_consumer_stop", i, p)(consumer)
        bind(dll, "mlt_consumer_close", None, p)(consumer)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--mlt", type=Path, help="Shotcut portable root")
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--verify-mlt", action="store_true", help="verify both ends of each cut")
    parser.add_argument("--realtime-mlt", action="store_true", help="SDL2 consumer with dummy drivers")
    args = parser.parse_args()
    if (args.verify_mlt or args.realtime_mlt) and not args.mlt:
        parser.error("MLT modes require --mlt")
    args.output.mkdir(parents=True, exist_ok=False)
    data = args.output.resolve() / "data"
    data.mkdir()
    os.environ["BORNCUT_DATA_DIR"] = str(data)
    items, total = clips(args.project)
    emit(phase="timeline", clips=len(items), frames=total, fps=FPS, width=WIDTH, height=HEIGHT)
    manifest = [{"path": str(path), "timeline_in": cursor, "source_in": start, "source_out": end}
                for path, cursor, start, end in items]
    (args.output / "frames.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    xml = (args.output / "timeline.mlt").resolve()
    mlt_xml(items, xml)
    ges_xml(items, args.output / "timeline.xges")
    if args.verify_mlt:
        verify_mlt(args.mlt.resolve(), xml, items, total)
    elif args.realtime_mlt:
        run_mlt_realtime(args.mlt.resolve(), xml, items, total, args.seconds)
    elif args.mlt:
        run_mlt(args.mlt.resolve(), xml, items, total, args.seconds)


if __name__ == "__main__":
    main()
