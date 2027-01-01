#!/usr/bin/env bash
# Copies the Debian copyright/license files used by make-notices.py from the
# pinned builder container into build/lean/mingw-doc/.
set -euo pipefail

ROOT="${ROOT:-/work}"
OUT_DIR="$ROOT/build/lean/mingw-doc"

mkdir -p "$OUT_DIR"

copy_doc() {
    local src="$1"
    local dest="$2"
    if [ ! -f "$src" ]; then
        echo "Missing Debian documentation file in builder container: $src" >&2
        exit 1
    fi
    cp "$src" "$OUT_DIR/$dest"
}

copy_doc /usr/share/doc/gcc-mingw-w64-base/copyright gcc-mingw-w64-base.copyright.txt
copy_doc /usr/share/doc/mingw-w64-common/copyright mingw-w64-common.copyright.txt
copy_doc /usr/share/common-licenses/GPL-3 GPL-3.txt

echo "Extracted MinGW documentation files to $OUT_DIR"
