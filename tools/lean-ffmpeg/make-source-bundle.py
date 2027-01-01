#!/usr/bin/env python3
"""Build the corresponding-source zip for the lean GPL v2+ ffmpeg.exe.

Downloads (or reuses) the pinned upstream and Debian snapshot source files into
build/lean/, verifies every pinned SHA-256 and the Checksums-Sha256 blocks of the
Debian .dsc files, then writes a deterministic zip containing the build tools,
license/notice files, sources and SHA256SUMS.txt.

Usage:

    python tools/lean-ffmpeg/make-source-bundle.py [--output PATH]
    python tools/lean-ffmpeg/make-source-bundle.py --verify PATH
"""

from pathlib import Path
import argparse
import hashlib
import os
import re
import shutil
import sys
import time
import urllib.request
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from notice_common import ARCHIVES, sha256_file  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
BUILD = ROOT / "build" / "lean"
TOOLS = ROOT / "tools" / "lean-ffmpeg"
DEFAULT_OUTPUT = ROOT / "dist" / "BornCut-FFmpeg-source.zip"
DEBIAN_CACHE = BUILD / "debian-sources"

SNAPSHOT = "20261218T000000Z"
DEBIAN_BASE = (
    f"http://snapshot.debian.org/archive/debian/{SNAPSHOT}/pool/main"
)

TOOL_FILES = [
    "app-third-party-notices.txt",
    "build.sh",
    "Dockerfile",
    "THIRD-PARTY.md",
    "extract-mingw-doc.sh",
    "make-notices.py",
    "make-source-bundle.py",
    "notice-sources.txt",
    "notice_common.py",
    "scan-notice-sources.py",
    "smoke-test.ps1",
    "verify-source-bundle.ps1",
]

LICENSE_FILES = [
    "installer/licenses/FFMPEG-COPYING.GPLv2.txt",
    "installer/licenses/THIRD-PARTY-NOTICES.txt",
]

# project -> (bundle path, upstream URL, upstream filename)
UPSTREAM = {
    "ffmpeg": (
        "sources/ffmpeg-9.1.tar.xz",
        "https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz",
        "ffmpeg-9.1.tar.xz",
    ),
    "dav1d": (
        "sources/dav1d-6c7bee685677fd997a431302be4fea8ea4017606.tar.gz",
        "https://github.com/videolan/dav1d/archive/6c7bee685677fd997a431302be4fea8ea4017606.tar.gz",
        "dav1d-6c7bee685677fd997a431302be4fea8ea4017606.tar.gz",
    ),
    "nv": (
        "sources/nv-codec-headers-88fee5c37318c991a8762d423530f91681e32e3a.tar.gz",
        "https://github.com/FFmpeg/nv-codec-headers/archive/88fee5c37318c991a8762d423530f91681e32e3a.tar.gz",
        "nv-codec-headers-88fee5c37318c991a8762d423530f91681e32e3a.tar.gz",
    ),
    "x264": (
        "sources/x264-31e19f92f00c7003fa115047ce50978bc98c3a0d.tar.gz",
        "https://github.com/mirror/x264/archive/31e19f92f00c7003fa115047ce50978bc98c3a0d.tar.gz",
        "x264-31e19f92f00c7003fa115047ce50978bc98c3a0d.tar.gz",
    ),
    "zlib": (
        "sources/zlib-da607da739fa6047df13e66a2af6b8bec7c2a498.tar.gz",
        "https://github.com/madler/zlib/archive/da607da739fa6047df13e66a2af6b8bec7c2a498.tar.gz",
        "zlib-da607da739fa6047df13e66a2af6b8bec7c2a498.tar.gz",
    ),
    "lame": (
        "sources/lame-3.100.tar.gz",
        "https://origin.gstreamer.freedesktop.org/data/src/mirror/lame/lame-3.100.tar.gz",
        "lame-3.100.tar.gz",
    ),
}

DEBIAN_FILES = [
    (
        "sources/gcc-14_14.2.0.orig.tar.gz",
        f"{DEBIAN_BASE}/g/gcc-14/gcc-14_14.2.0.orig.tar.gz",
        "gcc-14_14.2.0.orig.tar.gz",
        "e162a5ef3f0077ecae598c6556908d2ab80841532df3398072a96a6df6e6aa29",
    ),
    (
        "sources/gcc-14_14.2.0-19.debian.tar.xz",
        f"{DEBIAN_BASE}/g/gcc-14/gcc-14_14.2.0-19.debian.tar.xz",
        "gcc-14_14.2.0-19.debian.tar.xz",
        "31cbab4bafa48aa1c540497bd8098cbcf98e673778f927651ed944709f687781",
    ),
    (
        "sources/gcc-14_14.2.0-19.dsc",
        f"{DEBIAN_BASE}/g/gcc-14/gcc-14_14.2.0-19.dsc",
        "gcc-14_14.2.0-19.dsc",
        "7db1e202cce66617e9134a662c877a3a773de5b612fd52179815877e0ecfb847",
    ),
    (
        "sources/gcc-mingw-w64_27.tar.xz",
        f"{DEBIAN_BASE}/g/gcc-mingw-w64/gcc-mingw-w64_27.tar.xz",
        "gcc-mingw-w64_27.tar.xz",
        "c1bf57cbe5f952ee5a7fa8b3e91dd031474e5ce61f468628f48b00e5bcbe8e30",
    ),
    (
        "sources/gcc-mingw-w64_27.dsc",
        f"{DEBIAN_BASE}/g/gcc-mingw-w64/gcc-mingw-w64_27.dsc",
        "gcc-mingw-w64_27.dsc",
        "492f2ba821e43a3d40817841bd32caa5d49673fe66921bf5ba9c8b81c391dfea",
    ),
    (
        "sources/mingw-w64_12.0.0.orig.tar.bz2",
        f"{DEBIAN_BASE}/m/mingw-w64/mingw-w64_12.0.0.orig.tar.bz2",
        "mingw-w64_12.0.0.orig.tar.bz2",
        "cc41898aac4b6e8dd5cffd7331b9d9515b912df4420a3a612b5ea2955bbeed2f",
    ),
    (
        "sources/mingw-w64_12.0.0-5.debian.tar.xz",
        f"{DEBIAN_BASE}/m/mingw-w64/mingw-w64_12.0.0-5.debian.tar.xz",
        "mingw-w64_12.0.0-5.debian.tar.xz",
        "27513ca9c5730bc58eadda089022979b40fa1a5c05893ca3e339345d8c832dba",
    ),
    (
        "sources/mingw-w64_12.0.0-5.dsc",
        f"{DEBIAN_BASE}/m/mingw-w64/mingw-w64_12.0.0-5.dsc",
        "mingw-w64_12.0.0-5.dsc",
        "534adcd192d222180ebdda13c8efa9270dcc94a560739944e8d91ea8b3f85ea1",
    ),
]

DSC_ARCHIVES = {
    "gcc-14_14.2.0-19.dsc": [
        "gcc-14_14.2.0.orig.tar.gz",
        "gcc-14_14.2.0-19.debian.tar.xz",
    ],
    "gcc-mingw-w64_27.dsc": ["gcc-mingw-w64_27.tar.xz"],
    "mingw-w64_12.0.0-5.dsc": [
        "mingw-w64_12.0.0.orig.tar.bz2",
        "mingw-w64_12.0.0-5.debian.tar.xz",
    ],
}


def expected_entries():
    entries = ["README.md", "SHA256SUMS.txt"]
    entries += [f"tools/lean-ffmpeg/{name}" for name in TOOL_FILES]
    entries += LICENSE_FILES
    entries += [UPSTREAM[project][0] for project in ("ffmpeg", "dav1d", "nv", "x264", "zlib", "lame")]
    entries += [item[0] for item in DEBIAN_FILES]
    return sorted(entries)


def readme_bytes():
    upstream_lines = []
    for project in ("ffmpeg", "dav1d", "nv", "x264", "zlib", "lame"):
        bundle_path, _url, upstream_name = UPSTREAM[project]
        cache_name = ARCHIVES[project]["filename"]
        upstream_lines.append(
            f"   - `{bundle_path}` -> `build/lean/{cache_name}` (upstream name `{upstream_name}`)"
        )
    text = f"""# BornCut FFmpeg corresponding source

This bundle contains the build inputs for the lean GPL version 2 or later
`ffmpeg.exe` distributed with BornCut, together with the Debian source
packages for the MinGW-w64 runtime files linked into that binary. The Debian
files come from the `snapshot.debian.org` timestamp `{SNAPSHOT}`.

Everything except `SHA256SUMS.txt` is listed with its SHA-256 in
`SHA256SUMS.txt`; verify the extracted files with `sha256sum -c SHA256SUMS.txt`.

## Rebuild

Requirements: Docker and PowerShell 7 (for the smoke test). The builder image
is pinned by digest in `tools/lean-ffmpeg/Dockerfile`.

1. Extract this zip and, from the extracted root, copy the six upstream
   archives into `build/lean/`:
{chr(10).join(upstream_lines)}
2. Build the pinned builder image:
   ```sh
   docker build --platform linux/amd64 -t born-lean-ffmpeg-builder -f tools/lean-ffmpeg/Dockerfile tools/lean-ffmpeg
   ```
3. Build `ffmpeg.exe` (GPL version 2 or later, without `--enable-small`):
   ```sh
   docker run --rm --name borncut-lean-ffmpeg -v "${{PWD}}:/work" -w /work -e JOBS=4 born-lean-ffmpeg-builder bash tools/lean-ffmpeg/build.sh
   ```
   The container also extracts the MinGW documentation files into
   `build/lean/mingw-doc/` and tees the full build output to
   `build/lean/build.log`.
4. Smoke test on Windows:
   ```powershell
   pwsh tools/lean-ffmpeg/smoke-test.ps1 -Ffmpeg dist/lean/ffmpeg.exe
   ```
5. Optional notice verification/regeneration from the completed build:
   ```sh
   python tools/lean-ffmpeg/scan-notice-sources.py
   python tools/lean-ffmpeg/make-notices.py
   ```
   `scan-notice-sources.py` rewrites `tools/lean-ffmpeg/notice-sources.txt`;
   `make-notices.py` rewrites `installer/licenses/FFMPEG-COPYING.GPLv2.txt` and
   `installer/licenses/THIRD-PARTY-NOTICES.txt`; the bundled copies are their
   committed output.

## Debian source files

The Debian source packages and their `.dsc` files are under `sources/`:

- `gcc-14_14.2.0.orig.tar.gz`, `gcc-14_14.2.0-19.debian.tar.xz`,
  `gcc-14_14.2.0-19.dsc`
- `gcc-mingw-w64_27.tar.xz`, `gcc-mingw-w64_27.dsc`
- `mingw-w64_12.0.0.orig.tar.bz2`, `mingw-w64_12.0.0-5.debian.tar.xz`,
  `mingw-w64_12.0.0-5.dsc`

The `.dsc` files' `Checksums-Sha256` blocks list the archive hashes recorded in
`make-source-bundle.py`.
"""
    return text.encode("utf-8")


def verify_sha(path, expected, label):
    path = Path(path)
    if not path.is_file():
        raise SystemExit(f"Missing {label}: {path}")
    actual = sha256_file(path)
    if actual.lower() != expected.lower():
        raise SystemExit(
            f"SHA-256 mismatch for {label} ({path}): expected {expected.lower()}, got {actual}"
        )
    return actual


def download(url, dest, expected_sha, label, attempts=4):
    dest = Path(dest)
    dest.parent.mkdir(parents=True, exist_ok=True)
    last_error = None
    for attempt in range(1, attempts + 1):
        part = dest.with_name(dest.name + ".part")
        try:
            print(f"Downloading {label} (attempt {attempt}/{attempts})...")
            request = urllib.request.Request(
                url, headers={"User-Agent": "BornCut-source-bundle/1.0"}
            )
            with urllib.request.urlopen(request, timeout=120) as response, part.open("wb") as output:
                shutil.copyfileobj(response, output, length=1024 * 1024)
            actual = sha256_file(part)
            if actual.lower() != expected_sha.lower():
                raise ValueError(
                    f"SHA-256 mismatch: expected {expected_sha.lower()}, got {actual}"
                )
            os.replace(part, dest)
            return
        except Exception as error:  # noqa: BLE001 - retry any network/hash failure
            last_error = error
            try:
                part.unlink()
            except OSError:
                pass
            if attempt < attempts:
                delay = 2 * attempt
                print(f"  {error}; retrying in {delay}s")
                time.sleep(delay)
    raise SystemExit(f"Failed to download {label} from {url}: {last_error}")


def ensure_file(url, dest, expected_sha, label):
    dest = Path(dest)
    if dest.is_file():
        actual = sha256_file(dest)
        if actual.lower() == expected_sha.lower():
            print(f"Using cached {label}: {dest}")
            return
        print(f"Cached {label} has wrong SHA-256; downloading again: {dest}")
    download(url, dest, expected_sha, label)
    verify_sha(dest, expected_sha, label)


def parse_dsc_checksums(text):
    entries = {}
    in_block = False
    for line in text.splitlines():
        if not in_block:
            if re.match(r"^Checksums-Sha256:\s*$", line):
                in_block = True
            continue
        if not line or line[0] not in " \t":
            break
        parts = line.split()
        if len(parts) >= 3:
            entries[parts[2]] = parts[0].lower()
    return entries


def prepare_sources():
    files = {}
    for project in ("ffmpeg", "dav1d", "nv", "x264", "zlib", "lame"):
        meta = ARCHIVES[project]
        bundle_path, url, _upstream_name = UPSTREAM[project]
        cache = BUILD / meta["filename"]
        ensure_file(url, cache, meta["sha256"], f"{project} archive")
        files[bundle_path] = cache

    debian_hashes = {}
    for bundle_path, url, filename, expected_sha in DEBIAN_FILES:
        cache = DEBIAN_CACHE / filename
        ensure_file(url, cache, expected_sha, f"Debian source {filename}")
        files[bundle_path] = cache
        debian_hashes[filename] = expected_sha

    for dsc_name, archives in DSC_ARCHIVES.items():
        dsc_path = DEBIAN_CACHE / dsc_name
        checksums = parse_dsc_checksums(dsc_path.read_text(encoding="utf-8", errors="replace"))
        if not checksums:
            raise SystemExit(f"No Checksums-Sha256 block in {dsc_path}")
        for archive_name in archives:
            if archive_name not in checksums:
                raise SystemExit(
                    f"{dsc_name} Checksums-Sha256 does not list {archive_name}"
                )
            if checksums[archive_name] != debian_hashes[archive_name]:
                raise SystemExit(
                    f"{dsc_name} Checksums-Sha256 hash for {archive_name} is "
                    f"{checksums[archive_name]}, expected {debian_hashes[archive_name]}"
                )
    print(f"Verified {len(DEBIAN_FILES)} Debian snapshot files and {len(DSC_ARCHIVES)} .dsc checksum blocks")
    return files


def build_bundle(output):
    output = Path(output)
    source_files = prepare_sources()
    entries = {}
    for name in TOOL_FILES:
        path = TOOLS / name
        if not path.is_file():
            raise SystemExit(f"Missing tool file: {path}")
        entries[f"tools/lean-ffmpeg/{name}"] = path
    for name in LICENSE_FILES:
        path = ROOT / name
        if not path.is_file():
            raise SystemExit(f"Missing license file: {path}")
        entries[name] = path
    entries.update(source_files)
    entries["README.md"] = readme_bytes()

    hashes = {}
    for name, value in sorted(entries.items()):
        if isinstance(value, Path):
            if not value.is_file():
                raise SystemExit(f"Missing bundle input: {value}")
            hashes[name] = sha256_file(value)
        else:
            hashes[name] = hashlib.sha256(value).hexdigest()
    sums = "".join(f"{hashes[name]}  {name}\n" for name in sorted(hashes))
    entries["SHA256SUMS.txt"] = sums.encode("utf-8")
    hashes["SHA256SUMS.txt"] = hashlib.sha256(entries["SHA256SUMS.txt"]).hexdigest()

    expected = set(expected_entries())
    if set(entries) != expected:
        missing = sorted(expected - set(entries))
        extra = sorted(set(entries) - expected)
        raise SystemExit(f"Internal bundle list mismatch; missing={missing}, extra={extra}")

    output.parent.mkdir(parents=True, exist_ok=True)
    temp = output.with_name(output.name + ".tmp")
    try:
        with zipfile.ZipFile(temp, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for name in sorted(entries):
                info = zipfile.ZipInfo(name, date_time=(2026, 12, 29, 0, 0, 0))
                info.compress_type = zipfile.ZIP_DEFLATED
                info.create_system = 3
                info.external_attr = (0o100644 & 0xFFFF) << 16
                value = entries[name]
                if isinstance(value, Path):
                    with value.open("rb") as src, archive.open(info, "w") as dst:
                        shutil.copyfileobj(src, dst, length=1024 * 1024)
                else:
                    archive.writestr(info, value)
        os.replace(temp, output)
    except BaseException:
        try:
            temp.unlink()
        except OSError:
            pass
        raise

    digest = sha256_file(output)
    size = output.stat().st_size
    print(f"wrote {output}")
    print(f"  files: {len(entries)}")
    print(f"  size: {size} bytes ({size / (1024 * 1024):.2f} MiB)")
    print(f"  sha256: {digest}")
    return 0


def verify_bundle(path):
    path = Path(path)
    if not path.is_file():
        raise SystemExit(f"Source bundle not found: {path}")
    expected = expected_entries()
    expected_set = set(expected)
    try:
        archive = zipfile.ZipFile(path)
    except (zipfile.BadZipFile, OSError) as error:
        raise SystemExit(f"Invalid source bundle {path}: {error}")
    with archive:
        infos = {}
        for info in archive.infolist():
            name = info.filename
            if name in infos:
                raise SystemExit(f"Duplicate zip entry: {name}")
            infos[name] = info
        missing = sorted(expected_set - set(infos))
        if missing:
            raise SystemExit("Missing entries: " + ", ".join(missing))
        extra = sorted(set(infos) - expected_set)
        if extra:
            raise SystemExit("Unexpected entries: " + ", ".join(extra))
        for name in expected:
            if infos[name].file_size <= 0:
                raise SystemExit(f"Empty entry: {name}")
        sums = archive.read("SHA256SUMS.txt").decode("utf-8")
        if not sums.strip():
            raise SystemExit("SHA256SUMS.txt is empty")
        listed = {}
        for line in sums.splitlines():
            if not line.strip():
                continue
            match = re.match(r"^([0-9a-fA-F]{64}) [ *](.+)$", line)
            if not match:
                raise SystemExit(f"Malformed SHA256SUMS.txt line: {line}")
            name = match.group(2)
            if name == "SHA256SUMS.txt":
                raise SystemExit("SHA256SUMS.txt must not list itself")
            if name in listed:
                raise SystemExit(f"Duplicate SHA256SUMS.txt entry: {name}")
            listed[name] = match.group(1).lower()
        expected_listed = expected_set - {"SHA256SUMS.txt"}
        missing_sums = sorted(expected_listed - set(listed))
        if missing_sums:
            raise SystemExit("SHA256SUMS.txt missing: " + ", ".join(missing_sums))
        extra_sums = sorted(set(listed) - expected_listed)
        if extra_sums:
            raise SystemExit("SHA256SUMS.txt lists unexpected: " + ", ".join(extra_sums))
        for name in sorted(listed):
            actual = hashlib.sha256(archive.read(name)).hexdigest()
            if actual != listed[name]:
                raise SystemExit(
                    f"SHA-256 mismatch for {name}: expected {listed[name]}, got {actual}"
                )
    print(f"Verified {path}: {len(expected)} files, SHA-256 {sha256_file(path)}")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT), help="Output zip path")
    parser.add_argument("--verify", metavar="ZIP", help="Verify an existing zip")
    args = parser.parse_args(argv)
    if args.verify:
        return verify_bundle(args.verify)
    return build_bundle(args.output)


if __name__ == "__main__":
    raise SystemExit(main())
