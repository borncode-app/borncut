# Documentation Index

> Navigation hub for all project documentation.
> Start here to find what you need.

---

## Quick Links

- [[CLAUDE]] — project hub (AI reads this first; `CLAUDE.md` mirrors `AGENTS.md`)
- [[README]] — user-facing introduction and usage
- [[decisions]] — design decisions log
- [[DESIGN]] — design system for the BornCut WinUI 3 app
- [[docs/third-party]] — third-party tools and licences

---

## Project

| Doc | Description |
|-----|-------------|
| `docs/project/overview.md` [[docs/project/overview]] | Purpose, users, tech stack, entry points, not-in-Draft-1 |
| `DESIGN.md` [[DESIGN]] | WinUI 3 design direction, layout, states, copy rules, screenshots |

## Architecture

| Doc | Description |
|-----|-------------|
| `docs/architecture/structure.md` [[docs/architecture/structure]] | Crates, modules, GUI screens/workers, threading, cache, CLI |

## Features

| Doc | Description |
|-----|-------------|
| `docs/features/clips-and-analysis.md` [[docs/features/clips-and-analysis]] | Add/scan clips, game classification, Apex round-3 detector (`apex@round3`), raw detection cache (`raw1`), hybrid NVDEC+software scan workers (max 3 active, CUDA→software retry), re-analysis policy, manual shots |
| `docs/features/review-and-trim.md` [[docs/features/review-and-trim]] | Shot list, thumbnails, shot preview/transport, timeline editor (edge trim, reorder, split, range removal, duplicate, Start/End here, knocks/beat markers, song strip, mute/levels), keyboard, missing sources |
| `docs/features/timeline-workflows.md` [[docs/features/timeline-workflows]] | Tutorial-to-feature checklist for the mouse-first timeline: trim/snap/ripple delete, Q/W trim, range removal, split/duplicate, zoom/waveforms, undo/redo, track mute/volume, add song/offset, knock markers, beat markers and kill alignment, statuses, validation evidence and gaps |
| `docs/features/export.md` [[docs/features/export]] | Montage modes, targets, song offset/mixing, levels and mutes, timeline edits in exports, render chain (probe-selected NVDEC+software decode, tuned chunks up to 6 cuts, audio PTS-gap fix), Discord sizing, verification, timeline editor export checks, final optimized render checks, historical round-3 checks |

## Integrations

| Doc | Description |
|-----|-------------|
| `docs/integrations/ffmpeg.md` [[docs/integrations/ffmpeg]] | Single `ffmpeg.exe`: discovery, call shapes (NVENC/NVDEC probes), time mapping, audio PTS-gap compensation, decode selection/tuning matrix and chunked rendering, below-normal render/verify, slim build component list |
| `docs/integrations/youtube-music.md` [[docs/integrations/youtube-music]] | yt-dlp + QuickJS-NG download, link rules, invocation, safe file names, real fetch |
| `docs/integrations/youtube-video.md` [[docs/integrations/youtube-video]] | Clip from a finished video or stream: links, range download, files, refusals |
| `docs/integrations/timeline-export.md` [[docs/integrations/timeline-export]] | FCP7 XML for Premiere/VEGAS/Resolve, structure, how timeline edits/song offset appear, markers (beat markers/mutes not exported), copy media, VFR notes, samples |
| `docs/integrations/resolve-benchmark-kit.md` [[docs/integrations/resolve-benchmark-kit]] | DaVinci Resolve 20.3 Free comparison kit: 124-cut Resolve XML, official codec limits, exact Free Deliver steps, process sampler, BornCut B1/B2 reference measurements, R1 not measured (Resolve not launched) |

## Build, Packaging & Testing

| Doc | Description |
|-----|-------------|
| `docs/build/build-and-release.md` [[docs/build/build-and-release]] | Cargo, `native\package.ps1`, code signing note, WiX MSI, `.githooks`, release checklist |
| `docs/testing/testing-strategy.md` [[docs/testing/testing-strategy]] | Cargo tests, fake FFmpeg / fake yt-dlp, VFR checks, round-3 Apex/cache/migration/audio-sync verification, manual GUI checklist, measured results |
| `docs/third-party.md` [[docs/third-party]] | yt-dlp, QuickJS-NG, FFmpeg, WiX licences and how each is obtained |

## Reference

| Doc | Description |
|-----|-------------|
| `docs/reference/constants.md` [[docs/reference/constants]] | Tunable constants: bitrates, limits, sizes, timeouts, render tuning matrix, NVDEC probe, hybrid analysis plan, timeline editor layout/core constants, export defaults and audio levels |
| `docs/reference/ui-strings.md` [[docs/reference/ui-strings]] | English UI strings for the app and CLI, including timeline toolbar, menus, track headers, markers and preview notices |

---

## External Resources

- [FFmpeg Documentation](https://ffmpeg.org/documentation.html)
- [windows-reactor](https://docs.rs/windows-reactor) — pinned WinUI 3 Rust crate (`0.101.0`)
- [windows-pickers](https://docs.rs/windows-pickers)
- [WiX Toolset](https://wixtoolset.org/docs/) — MSI authoring
- [yt-dlp](https://github.com/yt-dlp/yt-dlp) — YouTube downloader (Unlicense)
- [QuickJS-NG](https://github.com/quickjs-ng/quickjs) — JavaScript runtime for yt-dlp (MIT)
- [Final Cut Pro 7 XML Interchange Format](https://developer.apple.com/library/archive/documentation/AppleApplications/Reference/FinalCutPro_XML/) — timeline format

---

Related: [[CLAUDE]] | [[decisions]] | [[README]]
