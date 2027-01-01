# Lean FFmpeg third-party components

Facts below come from the pinned source archives downloaded by
`tools/lean-ffmpeg/build.sh` and from the Debian packages installed in the pinned build container.
BornCut 1.2.1 ships this lean `ffmpeg.exe`, a GPL version 2 or later binary built without
`--enable-small`. Its matching corresponding source is the
`BornCut-FFmpeg-source.zip` released next to each BornCut release and attached to the lean FFmpeg
workflow run. The release workflow does not rebuild FFmpeg.

| Component | Version / commit | Source URL | SHA-256 of archive we use | License as stated in source |
| --- | --- | --- | --- | --- |
| FFmpeg | 9.1 (`ffmpeg-9.1` release tarball) | https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz | `1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433` | `LICENSE.md`: LGPL v2.1+ by default; `--enable-gpl` changes FFmpeg's license to GPL v2+. Archive also contains `COPYING.GPLv2`, `COPYING.LGPLv2.1`, `COPYING.GPLv3`, `COPYING.LGPLv3`. |
| x264 | commit `31e19f92f00c7003fa115047ce50978bc98c3a0d` | https://github.com/mirror/x264/archive/31e19f92f00c7003fa115047ce50978bc98c3a0d.tar.gz | `d053c9d86988d6bc78237ca5205865c5ddf99c98ef4cd9927eec8f6d388f6dd9` | `x264.h`: GNU General Public License, version 2 or later ("either version 2 of the License, or (at your option) any later version"); `COPYING` is the GPL v2 text. |
| dav1d | 1.5.5 (`meson.build`), commit `6c7bee685677fd997a431302be4fea8ea4017606` | https://github.com/videolan/dav1d/archive/6c7bee685677fd997a431302be4fea8ea4017606.tar.gz | `725d0ebe5bd19316aaaeee84a170b0f6f3930fc7cf53fa0c5bbe3c86ba1c2b15` | `COPYING`: BSD 2-Clause, Copyright (c) 2018-2025 VideoLAN and dav1d authors. |
| zlib | 1.3.2 (`ZLIB_VERSION` in `zlib.h`), commit `da607da739fa6047df13e66a2af6b8bec7c2a498` | https://github.com/madler/zlib/archive/da607da739fa6047df13e66a2af6b8bec7c2a498.tar.gz | `b9258cf6254e7f7c37f1cd61dba943a1c5ea3cff5718c789834dac359094f5f7` | `LICENSE`: zlib license, Copyright (c) 1995-2026 Jean-loup Gailly and Mark Adler. |
| LAME | 3.100 (`libmp3lame`; upstream tarball mirrored by GStreamer) | https://origin.gstreamer.freedesktop.org/data/src/mirror/lame/lame-3.100.tar.gz | `ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e` | `COPYING`: GNU Library General Public License, version 2 (LGPL v2.0), Copyright (c) 1999 Mark Taylor et al. |
| nv-codec-headers | commit `88fee5c37318c991a8762d423530f91681e32e3a`; `README`: Video Codec SDK 13.0.19, minimum driver 570.0 (Windows and Linux) | https://github.com/FFmpeg/nv-codec-headers/archive/88fee5c37318c991a8762d423530f91681e32e3a.tar.gz | `a5f838f82e6208505102c2ce257673288846b18092f1f66368340b1338cd93f4` | No top-level `LICENSE`/`COPYING` file in archive. Each header carries a per-file MIT-style permission notice: `nvEncodeAPI.h`, `dynlink_cuviddec.h`, `dynlink_nvcuvid.h`: Copyright (c) 2010-2024 NVIDIA Corporation; `dynlink_cuda.h`, `dynlink_loader.h`: Copyright (c) 2016. |
| MinGW runtime (statically linked) | GCC 14.2.0 (`x86_64-w64-mingw32-gcc (GCC) 14-win32`); Debian packages `gcc-mingw-w64-x86-64-win32` / `-runtime` / `gcc-mingw-w64-base` `14.2.0-19+27+b1`, `mingw-w64-x86-64-dev` / `mingw-w64-common` `12.0.0-5` (snapshot `20261218T000000Z`) | Source packages from snapshot.debian.org `20261218T000000Z` (see the pinned Debian sources below) | Pinned and hashed by `make-source-bundle.py` (see below) | Debian package copyright: GCC runtime libraries (libgcc, etc.) GPL v3 or later with GCC Runtime Library Exception 3.1 (Copyright (C) 1986-2019 Free Software Foundation, Inc.); mingw-w64 files ZPL-2.1 (Copyright 2009-2016 the mingw-w64 project), with some files public-domain/Lucent per package copyright. |

Build-only tools (not distributed with the binary) recorded by `build.sh` from the same Debian snapshot:
binutils-mingw-w64-x86-64 `2.44-3+12+b1` (GNU ld 2.44), nasm `2.16.03-1` (NASM
2.16.03), meson `1.7.0-1` (1.7.0).

## Build configuration

`tools/lean-ffmpeg/build.sh` configures FFmpeg with `--enable-gpl`, no `--enable-version3`, no
nonfree code and no `--enable-small`, targeting Windows x64 with static MinGW-w64 runtime. Network
support is disabled (`--disable-network`): BornCut's YouTube code downloads HLS parts itself with
Rust HTTP and only asks FFmpeg to mux local files, while yt-dlp performs its own downloads. Enabled
encoders are exactly `libx264`, `h264_nvenc`, `aac`, `mjpeg`, `pcm_s16le`, `pcm_f32le`, `rawvideo`
and `libmp3lame`; NVDEC is enabled (`--enable-nvdec`, without cuvid decoders) for the app's probe
and optional CUDA decode path. Decoders, demuxers, muxers and filters remain the built-in set.

## Pinned source archives and corresponding source

`tools/lean-ffmpeg/make-source-bundle.py` builds `dist/BornCut-FFmpeg-source.zip`; the
`Lean FFmpeg` workflow uploads it as `lean-ffmpeg-source`. Each BornCut release publishes that zip
next to the MSI and portable zip and includes its hash in `SHA256SUMS.txt`. It reuses or downloads
the six upstream archives into `build/lean/`, downloads the eight Debian snapshot files into
`build/lean/debian-sources/`, verifies every pinned SHA-256, and parses each `.dsc`
`Checksums-Sha256` block to assert its archive hashes agree with the pins. A mismatch fails the
bundle.

The update procedure is in `docs/integrations/ffmpeg.md` under **Updating ffmpeg.exe** and at the
top of `.github/workflows/lean-ffmpeg.yml`: run the workflow, download both artifacts, publish the
source zip on a dedicated non-`v*` GitHub release, then commit the new `ffmpeg.exe`,
`installer/ffmpeg.sha256` and regenerated `installer/licenses` files together. Never ship a new
binary with an old source bundle.

The six upstream archives are pinned in `notice_common.py` and `build.sh`; the bundle names them:

- `sources/ffmpeg-9.1.tar.xz` (`1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433`)
- `sources/dav1d-6c7bee685677fd997a431302be4fea8ea4017606.tar.gz` (`725d0ebe5bd19316aaaeee84a170b0f6f3930fc7cf53fa0c5bbe3c86ba1c2b15`)
- `sources/nv-codec-headers-88fee5c37318c991a8762d423530f91681e32e3a.tar.gz` (`a5f838f82e6208505102c2ce257673288846b18092f1f66368340b1338cd93f4`)
- `sources/x264-31e19f92f00c7003fa115047ce50978bc98c3a0d.tar.gz` (`d053c9d86988d6bc78237ca5205865c5ddf99c98ef4cd9927eec8f6d388f6dd9`)
- `sources/zlib-da607da739fa6047df13e66a2af6b8bec7c2a498.tar.gz` (`b9258cf6254e7f7c37f1cd61dba943a1c5ea3cff5718c789834dac359094f5f7`)
- `sources/lame-3.100.tar.gz` (`ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e`)

The eight Debian snapshot files come from
`http://snapshot.debian.org/archive/debian/20261218T000000Z/pool/main/` and are pinned to the
versions `build.sh` checks against the installed `gcc-14` (`14.2.0-19`), gcc-mingw-w64 (`27`) and
mingw-w64 (`12.0.0-5`) packages:

- `gcc-14_14.2.0.orig.tar.gz` `e162a5ef3f0077ecae598c6556908d2ab80841532df3398072a96a6df6e6aa29`
- `gcc-14_14.2.0-19.debian.tar.xz` `31cbab4bafa48aa1c540497bd8098cbcf98e673778f927651ed944709f687781`
- `gcc-14_14.2.0-19.dsc` `7db1e202cce66617e9134a662c877a3a773de5b612fd52179815877e0ecfb847`
- `gcc-mingw-w64_27.tar.xz` `c1bf57cbe5f952ee5a7fa8b3e91dd031474e5ce61f468628f48b00e5bcbe8e30`
- `gcc-mingw-w64_27.dsc` `492f2ba821e43a3d40817841bd32caa5d49673fe66921bf5ba9c8b81c391dfea`
- `mingw-w64_12.0.0.orig.tar.bz2` `cc41898aac4b6e8dd5cffd7331b9d9515b912df4420a3a612b5ea2955bbeed2f`
- `mingw-w64_12.0.0-5.debian.tar.xz` `27513ca9c5730bc58eadda089022979b40fa1a5c05893ca3e339345d8c832dba`
- `mingw-w64_12.0.0-5.dsc` `534adcd192d222180ebdda13c8efa9270dcc94a560739944e8d91ea8b3f85ea1`

The bundle contains `README.md` (rebuild instructions), `SHA256SUMS.txt` (sha256sum-compatible list of
every other entry), the `tools/lean-ffmpeg/` build/notice/scan/smoke-test/verifier files,
`installer/licenses/FFMPEG-COPYING.GPLv2.txt`, `installer/licenses/THIRD-PARTY-NOTICES.txt`, the six
upstream archives and the eight Debian files under `sources/`. Entries are sorted with fixed timestamps
and written atomically. `make-source-bundle.py --verify <zip>` and
`tools/lean-ffmpeg/verify-source-bundle.ps1 -Path <zip>` check the exact entry list, non-empty entries,
`SHA256SUMS.txt` coverage and every listed hash.

## Resulting binary license

FFmpeg's `./configure` output for this build reports:

```text
License: GPL version 2 or later
```

The lean `ffmpeg.exe` therefore is a GPL version 2 or later binary (FFmpeg with `--enable-gpl`,
the GPL v2 or later x264 library, and the LGPL v2.0 LAME library). Its `ffmpeg -L` output prints the
GNU General Public License version 2 or later notice. The installer copies `COPYING.GPLv2` from the
FFmpeg 9.1 source archive verbatim as `FFMPEG-COPYING.GPLv2.txt` and the component notices as
`THIRD-PARTY-NOTICES.txt` next to `ffmpeg.exe`.

## Notice generation and compiled-source scan

`tools/lean-ffmpeg/notice_common.py` is shared by `make-notices.py` and `scan-notice-sources.py`. It
holds the pinned metadata (filename, tar prefix, SHA-256) for all six archived projects including
`nv-codec-headers` and `lame`, the widened license-notice regex and the verbatim comment-block
extractor for C `/* ... */` blocks, `//` blocks and `;` blocks. `make-notices.py` verifies the
SHA-256 of all six archives and of the three files in `build/lean/mingw-doc/`
(`gcc-mingw-w64-base.copyright.txt`, `mingw-w64-common.copyright.txt`, `GPL-3.txt`) before writing
either output file; a missing or changed file fails with instructions to rerun
`tools/lean-ffmpeg/extract-mingw-doc.sh`. `build.sh` calls `extract-mingw-doc.sh` with `ROOT="$ROOT"`
after creating `build/lean/` and tees its complete output to `build/lean/build.log` for the scan.

`tools/lean-ffmpeg/make-notices.py` writes both files in `installer/licenses/` from the pinned source
archives in `build/lean/` and the Debian copyright files extracted into `build/lean/mingw-doc/` by
`extract-mingw-doc.sh` from the pinned builder image. The committed
`installer/licenses/THIRD-PARTY-NOTICES.txt` is its exact output and includes LAME's LGPL v2 text and
all embedded permissive notices from the compiled FFmpeg, x264, dav1d and zlib sources.

`tools/lean-ffmpeg/scan-notice-sources.py` derives the compiled source set from `build/lean/`, scans
the archive bytes with `tarfile` and the shared extractor, and writes the deterministic
`tools/lean-ffmpeg/notice-sources.txt` (`--check` verifies it without writing). The workflow runs it
with `--check` and regenerates the notices to assert the committed copies match a clean build.
