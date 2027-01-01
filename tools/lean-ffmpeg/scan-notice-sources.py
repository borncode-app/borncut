#!/usr/bin/env python3
"""Derive compiled source files from the completed build and scan them for notices.

Reads the build tree under build/lean/ (FFmpeg .d files, x264 lines in
build.log, dav1d compile_commands.json/build.ninja, zlib .o files), reads the
matching files from the pinned archives with tarfile, runs the shared notice
block extractor, and writes the deterministic manifest:

  tools/lean-ffmpeg/notice-sources.txt

Usage:

    python tools/lean-ffmpeg/scan-notice-sources.py [--check]
"""

from pathlib import Path
from collections import Counter
import json
import re
import sys
import tarfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from notice_common import ARCHIVES, extract_notice_blocks, verify_archive  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
BUILD = ROOT / "build" / "lean"
SRC = BUILD / "src"
LOG = BUILD / "build.log"
MANIFEST = Path(__file__).resolve().parent / "notice-sources.txt"

PROJECTS = ("ffmpeg", "x264", "dav1d", "zlib")
NON_X86_ARCH_DIRS = {"aarch64", "arm", "mips", "ppc", "riscv", "loongarch"}
DAV1D_EXCLUDED_TOP = {"tools", "tests", "examples"}

HEADER = """\
# Compiled source files that contain embedded permissive-license notices.
# Derived from the compiled-file scan (dependency files, Ninja graph and
# build logs) for the pinned archives; make-notices.py extracts the notice
# blocks from these files in each archive.
"""


def within(path, root):
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False


def resolve_include(name, current, roots):
    for base in [current.parent] + [Path(r) for r in roots]:
        candidate = base / name
        if candidate.is_file():
            return candidate.resolve()
    return None


def include_closure(files, roots, pattern, allowed_suffixes, exclude_path=None, traverse_suffixes=None):
    """Follow quoted/%include directives and return (kept, extra).

    `kept` is the input files plus discovered targets whose suffix is in
    `allowed_suffixes`. Targets whose suffix is in `traverse_suffixes` are read
    for further includes but not added to `kept`.
    """
    if traverse_suffixes is None:
        traverse_suffixes = ()
    start = set(files)
    seen = set(start)
    kept = set(start)
    queue = list(start)
    while queue:
        current = queue.pop()
        if not current.is_file():
            continue
        try:
            text = current.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for line in text.splitlines():
            match = pattern.match(line)
            if not match:
                continue
            target = resolve_include(match.group(1), current, roots)
            if target is None or target in seen:
                continue
            if exclude_path is not None and exclude_path(target):
                continue
            seen.add(target)
            queue.append(target)
            if target.suffix.lower() in allowed_suffixes:
                kept.add(target)
    return kept


def ffmpeg_files():
    root = (SRC / "ffmpeg").resolve()
    files = set()
    for dfile in root.rglob("*.d"):
        rel = dfile.relative_to(root)
        if rel.parts and rel.parts[0] == "ffbuild":
            continue
        text = dfile.read_text(encoding="utf-8", errors="replace").replace("\\\n", " ")
        for line in text.splitlines():
            if ":" not in line:
                continue
            _, deps = line.split(":", 1)
            for token in deps.split():
                candidate = (root / token).resolve()
                if (
                    candidate.is_file()
                    and within(candidate, root)
                    and candidate.suffix.lower() in (".c", ".h", ".asm", ".s")
                ):
                    files.add(candidate)
    asm = {f for f in files if f.suffix.lower() in (".asm", ".s")}
    asm_closure = include_closure(
        asm,
        [root],
        re.compile(r'^\s*%include\s+"([^"]+)"'),
        {".asm", ".s"},
    )
    return files | asm_closure


def x264_files():
    root = (SRC / "x264").resolve()
    log = LOG.read_text(encoding="utf-8", errors="replace").splitlines()
    compiled_c = set()
    compiled_asm = set()
    for line in log:
        if "x86_64-w64-mingw32-gcc" in line:
            match = re.search(r"(?:^|\s)-c\s+(\S+\.c)(?:\s|$)", line)
            if match:
                candidate = (root / match.group(1)).resolve()
                if candidate.is_file() and within(candidate, root):
                    compiled_c.add(candidate)
        if re.match(r"^\s*nasm\s", line):
            match = re.search(r"\s-o\s+\S+\s+(\S+\.asm)(?:\s|$)", line)
            if match:
                candidate = (root / match.group(1)).resolve()
                if candidate.is_file() and within(candidate, root):
                    compiled_asm.add(candidate)

    opencl_extras = {"extras/cl.h", "extras/cl_platform.h"}

    def exclude(path):
        rel = path.relative_to(root)
        if any(part in NON_X86_ARCH_DIRS for part in rel.parts):
            return True
        return rel.as_posix() in opencl_extras

    # Follow included .c files (rdo.c/slicetype.c are textually included) for
    # header discovery, but keep only directly compiled .c files in the set.
    c_closure = include_closure(
        compiled_c,
        [root, root / "common", root / "common/x86", root / "encoder"],
        re.compile(r'^\s*#\s*include\s+"([^"]+)"'),
        {".h"},
        exclude_path=exclude,
    )
    # include_closure traverses all matched files regardless of allowed suffix,
    # so headers reached through included .c files are kept while the .c
    # targets themselves stay out of `kept`.
    asm_closure = include_closure(
        compiled_asm,
        [root, root / "common/x86"],
        re.compile(r'^\s*%include\s+"([^"]+)"'),
        {".asm"},
    )
    return c_closure | asm_closure


def dav1d_files():
    root = (SRC / "dav1d").resolve()
    build = root / "build"
    files = set()
    commands = json.loads((build / "compile_commands.json").read_text(encoding="utf-8"))
    for entry in commands:
        obj = build / entry["output"]
        if not obj.is_file():
            continue
        candidate = (build / entry["file"]).resolve()
        rel = candidate.relative_to(root)
        if (
            candidate.is_file()
            and candidate.suffix.lower() == ".c"
            and rel.parts[0] not in DAV1D_EXCLUDED_TOP
        ):
            files.add(candidate)

    ninja = (build / "build.ninja").read_text(encoding="utf-8", errors="replace")
    asm_edges = re.finditer(
        r"^build\s+(\S+):\s+CUSTOM_COMMAND_DEP\s+(\S+\.asm)\s+\|", ninja, re.M
    )
    compiled_asm = set()
    for match in asm_edges:
        obj = build / match.group(1)
        if not obj.is_file():
            continue
        candidate = (build / match.group(2)).resolve()
        if not candidate.is_file():
            continue
        rel = candidate.relative_to(root)
        if rel.parts[0] in DAV1D_EXCLUDED_TOP:
            continue
        compiled_asm.add(candidate)

    compat_headers = {
        (root / "include/compat/gcc/stdatomic.h").resolve(),
        (root / "include/compat/msvc/stdatomic.h").resolve(),
    }

    def exclude_c(path):
        rel = path.relative_to(root)
        if rel.parts[0] in DAV1D_EXCLUDED_TOP:
            return True
        return any(part in NON_X86_ARCH_DIRS for part in rel.parts)

    c_roots = [
        root,
        root / "src",
        root / "include",
        root / "include/compat",
        root / "include/compat/gcc",
        root / "include/compat/msvc",
    ]
    c_closure = include_closure(
        files,
        c_roots,
        re.compile(r'^\s*#\s*include\s*[<"]([^">]+)[">]'),
        {".h"},
        exclude_path=exclude_c,
    )
    # Keep both portability variants of <stdatomic.h> in the closure when the
    # sources include it; both carry permissive notices.
    if any(p in c_closure for p in compat_headers):
        c_closure |= {p for p in compat_headers if p.is_file()}

    asm_closure = include_closure(
        compiled_asm,
        [root, root / "src", root / "src/x86", root / "src/ext/x86"],
        re.compile(r'^\s*%include\s+"([^"]+)"'),
        {".asm"},
        exclude_path=lambda path: path.relative_to(root).parts[0] in DAV1D_EXCLUDED_TOP,
    )
    return c_closure | asm_closure


def zlib_files():
    root = (SRC / "zlib").resolve()
    files = set()
    for obj in root.glob("*.o"):
        candidate = (root / f"{obj.stem}.c").resolve()
        if candidate.is_file():
            files.add(candidate)

    def exclude(path):
        rel = path.relative_to(root)
        return "contrib" in rel.parts

    return include_closure(
        files,
        [root],
        re.compile(r'^\s*#\s*include\s+"([^"]+)"'),
        {".h"},
        exclude_path=exclude,
    )


def archive_relative(path, root):
    return path.relative_to(root).as_posix()


def scan_projects():
    selectors = {
        "ffmpeg": ffmpeg_files,
        "x264": x264_files,
        "dav1d": dav1d_files,
        "zlib": zlib_files,
    }
    coverage = {}
    notices = {}
    stats = {}
    for project in PROJECTS:
        root = (SRC / project).resolve()
        files = selectors[project]()
        rels = sorted(archive_relative(path, root) for path in files)
        coverage[project] = rels
        try:
            verify_archive(project, BUILD)
        except ValueError as error:
            raise SystemExit(str(error))
        meta = ARCHIVES[project]
        prefix = meta["prefix"] + "/"
        wanted = set(rels)
        found = {}
        blocks_total = 0
        missing_in_archive = []
        with tarfile.open(BUILD / meta["filename"], "r:*") as archive:
            for member in archive.getmembers():
                if not member.isfile() or not member.name.startswith(prefix):
                    continue
                rel = member.name[len(prefix):]
                if rel not in wanted:
                    continue
                data = archive.extractfile(member).read()
                blocks = extract_notice_blocks(data)
                if blocks:
                    found[rel] = blocks
                    blocks_total += len(blocks)
                wanted.discard(rel)
        missing_in_archive = sorted(wanted)
        notices[project] = sorted(found)
        stats[project] = {
            "coverage": len(rels),
            "suffixes": Counter(Path(rel).suffix.lower() for rel in rels),
            "notice_files": len(found),
            "blocks": blocks_total,
            "missing_in_archive": missing_in_archive,
        }
        print(
            f"{project}: coverage {len(rels)} files ("
            + ", ".join(
                f"{count} {suffix}"
                for suffix, count in sorted(stats[project]["suffixes"].items())
            )
            + f"); notice files {len(found)}, blocks {blocks_total}"
        )
        if missing_in_archive:
            print(
                "  not in archive (generated during build): "
                + ", ".join(missing_in_archive)
            )
    return notices, stats


def render_manifest(notices):
    sections = []
    for project in PROJECTS:
        lines = [f"[{project}]"] + notices[project]
        sections.append("\n".join(lines))
    return HEADER + "\n\n".join(sections) + "\n"


def main(argv):
    check_only = "--check" in argv[1:]
    notices, stats = scan_projects()
    text = render_manifest(notices).encode("utf-8")
    total_coverage = sum(item["coverage"] for item in stats.values())
    total_notice_files = sum(item["notice_files"] for item in stats.values())
    total_blocks = sum(item["blocks"] for item in stats.values())
    print(
        f"total: coverage {total_coverage} files; notice files {total_notice_files}, "
        f"blocks {total_blocks}"
    )
    if check_only:
        current = MANIFEST.read_bytes() if MANIFEST.is_file() else b""
        if current == text:
            print(f"{MANIFEST} is up to date")
            return 0
        print(f"{MANIFEST} differs from the derived manifest", file=sys.stderr)
        return 1
    MANIFEST.write_bytes(text)
    print(f"wrote {MANIFEST} ({len(notices['ffmpeg'])} ffmpeg, {len(notices['x264'])} x264, "
          f"{len(notices['dav1d'])} dav1d, {len(notices['zlib'])} zlib files)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
