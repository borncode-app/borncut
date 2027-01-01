"""Shared pinned archive metadata and notice extraction for lean FFmpeg tools.

Used by make-notices.py and scan-notice-sources.py so both read the same pinned
archives and detect the same permissive-license notices.
"""

from pathlib import Path
import hashlib
import re

ARCHIVES = {
    "ffmpeg": {
        "filename": "ffmpeg.tar.xz",
        "prefix": "ffmpeg-9.1",
        "sha256": "1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433",
    },
    "x264": {
        "filename": "x264.tar.gz",
        "prefix": "x264-31e19f92f00c7003fa115047ce50978bc98c3a0d",
        "sha256": "d053c9d86988d6bc78237ca5205865c5ddf99c98ef4cd9927eec8f6d388f6dd9",
    },
    "dav1d": {
        "filename": "dav1d.tar.gz",
        "prefix": "dav1d-6c7bee685677fd997a431302be4fea8ea4017606",
        "sha256": "725d0ebe5bd19316aaaeee84a170b0f6f3930fc7cf53fa0c5bbe3c86ba1c2b15",
    },
    "nv": {
        "filename": "nv.tar.gz",
        "prefix": "nv-codec-headers-88fee5c37318c991a8762d423530f91681e32e3a",
        "sha256": "a5f838f82e6208505102c2ce257673288846b18092f1f66368340b1338cd93f4",
    },
    "zlib": {
        "filename": "zlib.tar.gz",
        "prefix": "zlib-da607da739fa6047df13e66a2af6b8bec7c2a498",
        "sha256": "b9258cf6254e7f7c37f1cd61dba943a1c5ea3cff5718c789834dac359094f5f7",
    },
    "lame": {
        "filename": "lame.tar.gz",
        "prefix": "lame-3.100",
        "sha256": "ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e",
    },
}

# Existing permissive-license clauses plus explicit attribution/license wording
# from files the first scan missed. Broad "based on"/"derived from" wording is
# deliberately not matched so ordinary code comments do not look like notices.
NOTICE_RE = re.compile(
    rb"Permission is hereby granted|Permission to use, copy, modify|"
    rb"Redistribution and use in source and binary forms|Permission is granted|"
    rb"Boost Software License|"
    rb"This copyright notice must be maintained|"
    rb"based on BSD[- ]licensed dsd2pcm|"
    rb"Distributed under the \(new\) BSD License|"
    rb"BSD[- ]licensed SHA-2 code|"
    rb"Based on MIT[- ]licensed",
    re.I,
)

# Backwards-compatible alias for callers that used the old name.
CLAUSE_RE = NOTICE_RE


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_sha256(path, expected, description=None):
    path = Path(path)
    label = description or str(path)
    if not path.is_file():
        raise ValueError(f"missing {label}")
    actual = sha256_file(path)
    if actual.lower() != expected.lower():
        raise ValueError(
            f"SHA-256 mismatch for {label}: expected {expected.lower()}, got {actual}"
        )
    return actual


def verify_archive(project, build_dir):
    meta = ARCHIVES[project]
    path = Path(build_dir) / meta["filename"]
    return verify_sha256(path, meta["sha256"], f"{project} archive {path}")


def extract_notice_blocks(data):
    """Return comment blocks containing a license notice, verbatim.

    Handles C block comments (/* ... */), consecutive // comment lines and
    consecutive ; comment lines (NASM style).
    """
    lines = data.splitlines(keepends=True)
    blocks = []
    i = 0
    while i < len(lines):
        stripped = lines[i].lstrip()
        if stripped.startswith(b"/*"):
            start = i
            j = i
            while j < len(lines) and b"*/" not in lines[j]:
                j += 1
            if j < len(lines):
                block = b"".join(lines[start : j + 1])
                if NOTICE_RE.search(block):
                    blocks.append(block)
                i = j + 1
                continue
        elif stripped.startswith(b";"):
            start = i
            j = i
            while j < len(lines) and lines[j].lstrip().startswith(b";"):
                j += 1
            block = b"".join(lines[start:j])
            if NOTICE_RE.search(block):
                blocks.append(block)
            i = j
            continue
        elif stripped.startswith(b"//"):
            start = i
            j = i
            while j < len(lines) and lines[j].lstrip().startswith(b"//"):
                j += 1
            block = b"".join(lines[start:j])
            if NOTICE_RE.search(block):
                blocks.append(block)
            i = j
            continue
        i += 1
    return blocks
