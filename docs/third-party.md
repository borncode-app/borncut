# Third-Party Tools and Licences

BornCut Draft 1 does not bundle or redistribute any of the tools below except FFmpeg, which is
staged into the local `dist\` folder from the developer's machine (`native\package.ps1`) and is not in
this repository. Nothing here is legal advice; check each project's own licence text before
distributing a build.

| Tool | Role | Licence | How BornCut gets it |
| --- | --- | --- | --- |
| **FFmpeg** (`ffmpeg.exe`) | Probing, classification frames, HUD scan, rendering, verification, MP3 conversion | LGPL/GPL depending on build (with `libx264` and `libmp3lame` the usual Windows builds are GPL v3) | Not in the repository. The shipped build is gyan.dev 7.1.1 "essentials", pinned by SHA-256 in `installer\ffmpeg.sha256`; `native\package.ps1` copies it from the repo root or `PATH` into `dist\`, refuses another build and warns if none is found. A distributor must meet the FFmpeg licence (source offer, build details) for the binary shipped. `ffprobe.exe` is not used or copied. |
| **yt-dlp** (`yt-dlp.exe`) | Downloading YouTube audio as MP3 | Unlicense (public domain dedication) | Never bundled. "Get yt-dlp" / `BornCut-cli get-yt-dlp` downloads the unmodified `yt-dlp.exe` asset from the latest `yt-dlp/yt-dlp` GitHub release after checking its SHA-256 against the release asset digest, and saves it in `%LOCALAPPDATA%\BornCut\`. |
| **QuickJS-NG** (`qjs.exe`) | JavaScript runtime yt-dlp uses for YouTube's player scripts | MIT | Never bundled. Downloaded from the latest `quickjs-ng/quickjs` GitHub release (`qjs-windows-x86_64.exe`, version >= 0.12.0), SHA-256 verified, saved as `qjs.exe` next to `yt-dlp.exe`. |
| **WiX Toolset 3.11** | Building the MSI installer | Microsoft Reciprocal License (MS-RL) / Common Public License (CPL) for the toolset | Build-time only. `installer\build-msi.ps1` downloads `wix311-binaries.zip` to `installer\.tools\` (git-ignored) and checks SHA-256 `2C1888D5D1DBA377FC7FA14444CF556963747FF9A0A289A3599CF09DA03B9E2E`. Not shipped in `dist\` or the MSI. |
| **windows-reactor**, **windows-pickers**, **windows**, **windows-sys** | Rust bindings and WinUI 3 wrapper | MIT / Apache-2.0 (Microsoft `windows-*` crates); see crates.io for windows-reactor | Cargo dependencies pinned to `=0.101.0`. The Windows App SDK runtime DLLs are staged into `dist\` by `windows-reactor-setup` as part of the self-contained build. |
| **Rust crates** (`serde`, `serde_json`, `sha2`) | Serialization, SHA-256 | MIT / Apache-2.0 | Cargo dependencies. |

## YouTube content

BornCut only downloads a song when the user supplies a link and presses Fetch. The user is
responsible for having the right to download and use that content. The app sends no cookies, no
account and no browser session to YouTube.

## Draft 1 reasoning

- **QuickJS-NG over Node/Deno/Bun**: `qjs.exe` is a single ~2 MB signed-release asset with no installer,
  no PATH changes and no npm; yt-dlp supports it through `--js-runtimes quickjs:<path>`. Bundling it
  was rejected because it would pin a runtime inside this repository; downloading the official
  unmodified asset with digest verification keeps the repo clean and lets the user update yt-dlp alone.
- **Official yt-dlp.exe only**: it is a single-file executable and already contains yt-dlp-ejs, so no
  separate script bundle or `--remote-components` download is needed. QuickJS-NG is passed explicitly
  with `--no-js-runtimes --js-runtimes quickjs:<full path>`.
- **No remote components**: `--remote-components` is never passed and yt-dlp's cache of remote
  components is not used, so a song fetch only contacts the video page and the media host.
- **FFmpeg not downloaded automatically**: it is much larger than yt-dlp + QuickJS and is already a
  documented requirement of the app (as in BornCompress).

---

Related: [[docs/integrations/youtube-music]] | [[docs/integrations/ffmpeg]] | [[docs/build/build-and-release]]

## Prototype only (not shipped): mpv

| Tool | Role | Licence | How BornCut gets it |
| --- | --- | --- | --- |
| **mpv** (`mpv.exe`, libmpv dev package) | Prototype A (EDL playback measurement) only | The full mpv build is GPL-flagged; the `mpv-dev-lgpl` package is LGPL. Check the licence text in the archive before any distribution. | Not in `dist\`, not in the MSI, and no mpv code is in the app. Downloaded from the `zhongfly/mpv-winbuild` release `2026-12-29-58b912f0c0` and SHA-256 checked (`mpv-x86_64-20261229-git-58b912f0c0.7z` `7EECA733661C5915B0000762364EBEB77B86FC29250FE0487AEC1097A3ADAD13`; `mpv-dev-lgpl-x86_64-20261229-git-58b912f0c0.7z` `82862D7FE56656B42EE7FCB1645424A489803AEF7E033AC8C7A40C4BFE8ECFA0`). Kept under `test-output\preview-proto\` (git-ignored). |

If mpv is adopted later, use only the LGPL package, record its hash here, and review the LGPL obligations first.
