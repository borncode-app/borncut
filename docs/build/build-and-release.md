# Build, Packaging and Release

> Cargo workspace, `native\package.ps1`, the branch candidate assembly, the WiX MSI, and the release checks. Draft 1 has no CI workflow, no code signing and no update feed.

---

## Requirements

- Windows 10/11 x64
- Rust 1.95+ (edition 2024) with the MSVC toolchain
- Windows 10/11 SDK `rc.exe` (embeds icon + version resource; `gui\build.rs` looks in `C:\Program Files (x86)\Windows Kits\10\bin`)
- `ffmpeg.exe` in the repository root or on `PATH` to stage it into `dist\`
- PowerShell 7 (`pwsh`) for the hooks and release check (Windows PowerShell 5.1 runs `package.ps1` and `build-msi.ps1` too)
- Network only for the first `build-msi.ps1` run (WiX download)

## Workspace

```text
native/
├── Cargo.toml            # version 0.1.0, members: core, gui, cli; release = opt-level 3, thin LTO, 1 CGU, strip
├── .cargo/config.toml    # +crt-static so the exes do not need VCRUNTIME140.dll
├── package.ps1           # cargo build --release + lean dist\
└── crates/{core,gui,cli}
.cargo/config.toml        # same +crt-static for the workspace root
```

The version lives only in `native/Cargo.toml` (`[workspace.package] version = "0.1.0"`).
`gui/build.rs` embeds it in the exe resource; `installer/build-msi.ps1` reads it for the MSI
`Version`; `scripts/check-release.ps1` verifies every document agrees with it.

`gui/build.rs`:

1. `windows_reactor_setup::as_self_contained()` stages the WinUI 3 runtime beside the exe.
2. Delay-loads `api-ms-win-appmodel-runtime-l1-1-5.dll` (`/DELAYLOAD:...` + `delayimp.lib`), the same
   Windows 10 fix BornCompress uses: `windows-reactor` imports `TryCreatePackageDependency` /
   `AddPackageDependency`, which Windows 10 lacks, and a self-contained app never calls them.
3. Embeds `assets\brand\borncut.ico` and a `VERSIONINFO` resource (CompanyName BornCode, ProductName
   BornCut, File/ProductVersion `0.1.0.0`) with the newest `rc.exe` it finds.

## Build and stage `dist\`

```powershell
.\native\package.ps1
```

- Runs `cargo build --release --workspace` unless `-SkipBuild` is passed.
- Refuses `BornCut.exe` / `BornCut-cli.exe` that mention `vcruntime` or `msvcp` DLLs (static CRT check).
- Recreates `dist\` with: `BornCut.exe`, `BornCut-cli.exe`, the windows-reactor runtime files (all
  top-level DLLs except `Microsoft.Web.WebView2.Core.dll`, plus only the `en-us` and `Microsoft.UI.Xaml`
  folders), `assets\brand\borncut.ico`, both loading lockups (`borncut-logo.png` and
  `borncut-light.png`), and `ffmpeg.exe` (from the repo root, else `PATH`; a warning if
  neither exists). `ffprobe.exe`, `yt-dlp.exe`, `qjs.exe`, `.pdb`, `.lib`, `.d`, `.rlib` and the fake
  test binaries are never staged.
- Prints `Staged N files, X MB -> dist`.

The staged `dist\` is the runnable app: `dist\BornCut.exe`, `dist\BornCut-cli.exe`.

`package.ps1` always recreates `dist\`. For the `timeline` branch candidate (not `package.ps1`):

```powershell
cargo build --release --workspace   # run in native\ -> native\target\release\BornCut.exe + BornCut-cli.exe
powershell -NoProfile -ExecutionPolicy Bypass -File test-output\timeline\assemble_dist_timeline.ps1
```

`assemble_dist_timeline.ps1` is a gitignored evidence helper (hard-coded to this checkout). It
recreates `dist-timeline\` from the release directory: `BornCut.exe`, `BornCut-cli.exe`, the
WinUI runtime files (same filter as `package.ps1`), `assets\brand\borncut.ico` under
`assets\brand\` and `ffmpeg.exe` copied from `dist\`. It does not touch `dist\`. `dist-timeline\`
is ignored via `.gitignore` (`/dist-timeline/` next to `/dist/`). Debug builds for development
land at `native\target\debug\BornCut.exe`.

## Installer (WiX 3.11 MSI)

```powershell
.\installer\build-msi.ps1            # runs package.ps1 first if dist\ is missing
```

- Downloads `wix311-binaries.zip` to `installer\.tools\` once and checks SHA-256
  `2C1888D5D1DBA377FC7FA14444CF556963747FF9A0A289A3599CF09DA03B9E2E`.
- `installer\BornCut.wxs`: per-user MSI (no admin), install folder `%LOCALAPPDATA%\Programs\BornCut`,
  UpgradeCode `{43211B8A-FCC2-4AFC-AF0E-3D37A520267B}`, `MajorUpgrade Schedule="afterInstallExecute"
  AllowSameVersionUpgrades="yes"`, `REINSTALLMODE=amus` (rewrites unversioned `ffmpeg.exe`),
  `MSIFASTINSTALL=3`, Start Menu and Desktop shortcuts, ARP icon. Uninstall removes the program only:
  projects and settings stay in `%LOCALAPPDATA%\BornCut` and `%APPDATA%\BornCut`. An older per-machine
  install cannot be upgraded by a per-user package, so setup stops and asks for it to be uninstalled.
  Unsigned: Windows SmartScreen may warn.
- `-DistDir <folder>` builds from that folder and never runs `package.ps1`; `-OutDir <folder>` sets
  where the MSI and WiX files go.
- `installer\Ui.wxs`: adapted BornCompress custom pages (Welcome, Install, Progress, Done,
  Maintenance, Removed, Cancelled, Failed, In Use, Confirm Cancel) with BornCut names and the
  placeholder `installer\assets\hero.bmp`.
- `build-msi.ps1` generates `installer\out\Files.wxs` from whatever is in `dist\` (deterministic IDs:
  `cmp_<path with non-alphanumerics as _>`, `fil_<...>`, `dir_<folder>`) and links
  `installer\out\BornCut-Setup.msi` (compressed CAB `EmbedCab="yes"`).

**The MSI is built only; the build script never runs, installs or uninstalls it.** For the
`timeline` branch it was checked by reading its tables and by an administrative extract
(`msiexec /a`), whose files matched the staged folder. Install, upgrade and uninstall have not been
run.

## FFmpeg

The app ships gyan.dev FFmpeg 7.1.1 "essentials" (GPLv3, 87 MB); its licence and a source notice
are in `installer\licenses\` and are copied into the dist.

To fetch it, download
`https://github.com/GyanD/codexffmpeg/releases/download/7.1.1/ffmpeg-7.1.1-essentials_build.zip`
(SHA-256 `04861D3339C5EBE38B56C19A15CF2C0CC97F5DE4FA8910E4D47E5E6404E4A2D4`, the value in Microsoft's `winget-pkgs` manifest
`Gyan.FFmpeg.Essentials` 7.1.1) and copy `bin\ffmpeg.exe` to the repository root. Its SHA-256 is in
`installer\ffmpeg.sha256`; `package.ps1` and `build-msi.ps1` refuse any other `ffmpeg.exe`.

Options measured on 2026-12-31:

| Build | `ffmpeg.exe` | Result |
| --- | --- | --- |
| 7.1.1 full (shipped up to next15) | 148.2 MB | |
| 7.1.1 essentials | 87.4 MB | Same decoded hashes, hardware decode and NVENC; no `libdav1d`, so AV1 decodes 2 to 3.6 times slower. **Shipped**: the slower AV1 is accepted. |
| 7.1.1 full shared | not measured | Same libraries as DLLs; not expected to be much smaller. |
| Own build | | No `make`, `pkg-config` or MSYS2 on the build machine. |

### Current build records (2026-12-30, round 3 + render/analysis optimization, `0.1.0`)

Rebuilt after the final render/analysis optimization (code commit `6fcbbf0`; the later test-only
`fake_ffmpeg.rs` HUD-branch fix `ee7176e` does not change any binary).

- `.\native\package.ps1`: exit 0, staged **39 files, 211,924,607 bytes (211.9 MB)** in `dist\`.
  `dist\BornCut.exe` 5,456,896 bytes, SHA-256
  `4B39C6BE3B9047FDBFA447808AE3A2005A607F9707FBAD9D422EF82C20424520`;
  `dist\BornCut-cli.exe` 1,655,808 bytes, SHA-256
  `872D585255191B68E2DFAC5AB1D069D89A85D74BF63B7A59263DEB9C0D4C2743`;
  `dist\ffmpeg.exe` 148,234,240 bytes.
- `.\installer\build-msi.ps1 -SkipPackage`: exit 0, `installer\out\BornCut-Setup.msi`
  **70,508,544 bytes (70.5 MB)**, SHA-256
  `22EB4DC063F71078AB69A1A3823D8E430BA618B4B580EA4A158282116D91476F`, version 0.1.0, **built but
  not executed** (no install, repair or uninstall run).
- Verification for this build: `cargo fmt --all -- --check` clean, `cargo clippy --workspace
  --all-targets -- -D warnings` clean, `cargo test --workspace` **191 passed** (borncut-core unit
  150, runner integration 13, borncut-gui unit 28), 0 failed; `scripts\test_verify_render_sync.py`
  **22 tests** pass, `py_compile` clean. Final benchmark, all-cuts sync, equal-bitrate quality,
  hybrid analysis, VFR/Discord and UI probe evidence are in `docs/testing/testing-strategy.md`
  (Round 3, final optimization section).

### Timeline preview and Clips song build (2026-12-30, `0.1.0`)

The refreshed `dist-timeline/` has 39 files (212,649,426 bytes). `BornCut.exe`
SHA-256: `274D4FC971EF1F3843AA04E81D080814F3DB4809875AD99B122690EC2CEC5F23`;
`BornCut-cli.exe`: `EDA1F8472B6B43C3877ADC21B710B7AC29CB72F2F880FE1D4F3FF5707157083F`.
All nine embedded icon images match the upright `assets/brand/borncut.ico`.
Playback and Clips test evidence is under `test-output/timeline/playfix/`.

### Previous timeline branch build (2026-12-30, code at `e13b847`, `0.1.0`)

Branch `timeline`, code/release commit `e13b8477f128b890a36272fe30bcb03d2bea555f` (`GUI: keep timeline zoom steady
while trimming in Fit mode`; parent `474df29`; 2 files, 122 insertions(+), 1 deletion(-)); docs commits follow.
Base `main` `b965498` and `dist\` are untouched (`main` stays at `b965498`).

- Debug build used for GUI probes: `native\target\debug\BornCut.exe` (rebuilt after the upright
  brand correction; its `RT_ICON`/`RT_GROUP_ICON` resources match `assets\brand\borncut.ico`).
- Release build: `cargo build --release --workspace` in `native\` produced
  `native\target\release\BornCut.exe` **6,150,656 bytes**, SHA-256
  `99F1C13869C208702ECF82EAFE2E179C7FCB84FD79908A0E5AD61C64A31F8550`, and
  `native\target\release\BornCut-cli.exe` **1,672,192 bytes**, SHA-256
  `C05AEAB9B11A83ACFCCB693DA68829E1F604D8C16251043F8C93B9F0CA5405A0` (unchanged hash).
- `test-output\timeline\assemble_dist_timeline.ps1` reassembled **39 files, 212,636,114 bytes
  (202.8 MiB)** in `dist-timeline\` — same relative file set as `dist\`
  (39 files, 211,924,607 bytes). 36 files are byte-identical; 3 differ: `BornCut.exe` (6,150,656
  B, SHA-256 above), `BornCut-cli.exe` (1,672,192 B) and `assets\brand\borncut.ico` (18,427 B).
  `dist-timeline\ffmpeg.exe` is copied from `dist\`; `dist\BornCut.exe` remains SHA-256
  `4B39C6BE3B9047FDBFA447808AE3A2005A607F9707FBAD9D422EF82C20424520` and `dist\BornCut-cli.exe`
  remains SHA-256 `872D585255191B68E2DFAC5AB1D069D89A85D74BF63B7A59263DEB9C0D4C2743`.
- Icon verify **PASS**: `dist-timeline\BornCut.exe` has 9 `RT_ICON` payloads matching
  `assets\brand\borncut.ico` and `RT_GROUP_ICON` with 9 entries (planes normalized 0→1). Release
  smoke: `dist-timeline\BornCut.exe work\scenario3.json` opened in the background and showed
  `3 shots, 3 included, 0:04.80` (`shots-out\release-scenario3.png`); `BornCut-cli --help` exits 0.
- No MSI was built or run for the `timeline` branch. `main`'s `installer\out\BornCut-Setup.msi`
  (70,508,544 bytes, SHA-256
  `22EB4DC063F71078AB69A1A3823D8E430BA618B4B580EA4A158282116D91476F`) is from the main build
  above and was not executed. `installer\assets\hero.bmp` remains placeholder installer art.
- Verification for this build: `cargo test --workspace` **281 passed, 1 ignored, 0 failed**
  (borncut-core unit 222 passed + 1 ignored real-FFmpeg
  `timeline_proxy::tests::real_proxy_smoke`, runner integration 13, borncut-gui unit 46);
  `cargo clippy --workspace --all-targets -- -D warnings` clean; `scripts\test_verify_render_sync.py`
  22 tests. `e13b847` adds GUI test `zoom_lock_freezes_fit_zoom_during_trim_and_refits_after` and
  fixes Fit-mode trim overshoot (dragged edge to 2.0 s previously overshot to 2.2167 s because Fit
  zoom rescaled on every pointer move; now press-time zoom locks during the drag and Fit returns
  on release). Rustfmt is clean on the timeline-changed files, but full-repo
  `cargo fmt --all -- --check` reports one pre-existing unrelated diff in
  `native\crates\gui\examples\playback_probe.rs` — do not claim full-repo fmt clean.
  End-to-end validation (temporary handler-level pointer bridge + UIA buttons; no physical mouse
  drag) is recorded in `test-output\timeline\RESULTS.md`; render/XML/trace evidence and limits
  are in `docs\testing\testing-strategy.md`.

## Release files (`scripts\release.ps1`)

```powershell
.\scripts\release.ps1              # full run
.\scripts\release.ps1 -NoLaunch    # same, without opening the app window
```

The script refuses uncommitted changes
under `native\` (except `playback_probe.rs`), checks the version and the crate list in
`THIRD-PARTY-NOTICES.txt`, runs the tests through `run_isolated.ps1`, builds the two exes from a
neutral folder so no user path is embedded, stages `dist-X.Y.Z\`, and writes `release-X.Y.Z\`:
the MSI, the portable zip and `SHA256SUMS.txt`. It compares the MSI (administrative extraction) and
the zip with the staged folder, and opens the staged app from a folder with spaces and Thai letters
with an empty data folder and no developer tools on `PATH` (`-NoLaunch` skips this). Nothing is
installed or uploaded. It needs the pinned `ffmpeg.exe` in the repository root.

### Giving it to someone (FFmpeg GPLv3)

Sending the MSI or zip distributes `ffmpeg.exe`. The licence, build configuration and source
location travel with it (`installer\licenses\FFmpeg-*`). The sender stays responsible for the
source being available: FFmpeg commit `db69d06eee` and the external libraries at the versions in
`FFmpeg-BUILD-README.txt`.

### Run from source

`native\package.ps1` builds and stages `dist\`; `dist\BornCut-cli.exe help` lists the CLI commands.

## Release checks (`.githooks`, `scripts\check-release.ps1`)

Same mechanism as BornCompress: one script checks the version in a commit or tag against everything
else.

| Place | Must say |
| --- | --- |
| `native/Cargo.toml` | `[workspace.package] version = "X.Y.Z"` (the source) |
| `native/Cargo.lock` | every `borncut-*` package is `X.Y.Z` |
| `AGENTS.md` and `CLAUDE.md` | `\| Version \| X.Y.Z \|` |
| `docs/build/build-and-release.md` | a line `` `X.Y.Z` - ... `` under `## Versioning` |
| `decisions.md` | a heading ending in `(X.Y.Z)` |

Enable the hooks once per clone:

```powershell
git config core.hooksPath .githooks
```

- `pre-commit` runs `pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/check-release.ps1`.
  It fails if any place above disagrees, or if the checkout's version is older than a newer published
  `v*` tag.
- `pre-push` runs the check with `-Tag vX.Y.Z -Commit <sha>` for every `refs/tags/v*` being pushed
  (it requires the tag to match the manifest and to be newer than existing tags). Pushing a tag is
  what would publish a release; Draft 1 has no remote and never pushes.

`scripts\check-release.ps1` reads the origin's tags with `git ls-remote` when an `origin` exists and
falls back to local tags otherwise (with a message). Without a remote only local checks run.

## Versioning

`1.2.0` - Export names, platform quality levels, list multi-selection.

`1.1.0` - Timeline preview with editable downbeats.

`1.0.0` - First release: see `CHANGELOG.md`.

`0.1.0` - Draft 1: first complete slice (Clips/Shots/Export GUI, Apex round-3 detector with POC
`poc-4` rules and raw detection cache, project re-analysis policy, time-based render chain with
60 fps resampling and audio PTS-gap compensation, 12-cut chunked rendering for large montages,
parallel analysis, YouTube music via yt-dlp + QuickJS-NG, FCP7 XML timelines, CLI, MSI built).
Known gaps: Valorant has no detector; real editor import is untested; the MSI is built only.

Still `0.1.0` (2026-12-30 polish round): windowed trim view with Zoom out / Zoom in / Whole source and
edge scrolling during handle drags, handle-arrow shortcut fix, analysis default 2 workers with
below-normal FFmpeg priority, compact shot rows, empty clips groups hidden with plural counts, and the
Song card above Levels showing title and duration only.

Still `0.1.0` (2026-12-30 round 3): full POC round-3 Apex detector (`apex@round3`, `poc-4`
profile), raw detection cache (`RAW_VERSION` `raw1`, rule-only changes re-derived from raw),
older-project re-analysis policy with `Shot.detected_enabled`, renderer audio PTS-gap compensation
(`min_hard_comp=0.015:max_soft_comp=0:first_pts=0`), `-threads 2` per cut input and 12-cut chunked
rendering for montages over 12 cuts, new `scripts/verify_render_sync.py`, regenerated sample
timelines (16/15/1 clips, 1947/1707/240 frames).

Still `0.1.0` (2026-12-30 audio-offset follow-up): PTS-faithful per-cut reference and
chunk-boundary/VFR default cut sampling in `scripts/verify_render_sync.py` with 17 unit tests in
`scripts/test_verify_render_sync.py`, song-mix limiter `alimiter=limit=0.95:level=disabled:latency=1`
(no +239-sample / +4.98 ms delay), new real-FFmpeg test
`render::tests::many_cut_montage_audio_starts_and_lengths_are_exact_single_pass_and_chunked`,
rebuilt `dist\` and MSI (built only, not executed).

Still `0.1.0` (2026-12-30 render/analysis optimization): probe-selected NVDEC decode default
(`-hwaccel cuda -hwaccel_output_format cuda -threads 4`, `hwdownload,format=nv12`) with bounded
software fallback (`BORNCUT_CUDA_DECODE=1|0`, probe = 1-frame libx264 encode + NVDEC decode,
15 s timeout per step, cached per FFmpeg path), per-tuning chunk plan up to 6 cuts (NVENC+CUDA 6/4,
NVENC+software 4/3, x264+CUDA 3/2, x264+software 2/2 H/V; single-pass when cuts <= tuning chunk
size; decode threads 4/8/4/4; x264 output threads `min(12, CPUs)` / `min(8, CPUs)`), vertical
crop-first `exact=1`, below-normal FFmpeg priority for render and verification, hybrid Apex scan
(1 CUDA + up to 2 software workers, CUDA failure retried once in software), verifier default
sampling for all production chunk sizes `(2, 3, 4, 6)` (22 Python tests), `scripts\benchmark_render.py`
and the Resolve 20.3 Free comparison kit (`scripts\benchmark_process.ps1`,
`docs\integrations\resolve-benchmark-kit.md`; Resolve never launched, no Resolve timings),
rebuilt `dist\` and MSI (built only, not executed). Known gaps: the default hardware path exceeds
1 GB private/commit (1926–2189 MB) and reserves ~1.25–1.52 GB GPU delta; software fallback stays
near 1 GB private (1030–1040 MB) and ~0.11 GB GPU but measured 1.84–1.89x under load (2.26x long
idle earlier); Valorant has no detector; real editor import is untested; the MSI is built only.

Still `0.1.0` (2026-12-30 `timeline` branch, code at `e13b847`): mouse-first montage timeline card on
the Shots tab (224 px, fixed 164 px headers, range lane, one playhead, toolbar + context/overflow
menus, trim/reorder/split/duplicate/remove/range/Start here-End here, single-pointer gestures with
Esc cancel), non-destructive core edit model (`timeline_edit.rs`, `profile = None` on edits),
knock ticks (6 px edge inset) and manual song beat markers (guides only), mute flags with
effective levels, song offset in render/proxy/XML/verifier, cached 480x270 60 fps proxy
(`timeline_proxy.rs`), bounded LRU media cache and lazy filmstrips/waveforms
(`timeline_media.rs`, `media_cache.rs`), upright three-tier brand mark correction (`474df29`,
after `d4c1b40` drew it right-facing), Fit-mode trim zoom lock (`e13b847`: press-time zoom is
held during a trim and Fit returns on release, fixing the 1.6 → 2.2167 s edge overshoot), branch
candidate reassembled in `dist-timeline\` (39 files, 212,636,114 bytes; `/dist-timeline/` ignored
by `.gitignore`). Also adds `native\crates\gui\examples\playback_probe.rs` (dev example with
a pre-existing rustfmt diff). Known gaps: branch not merged; no MSI built or run for the branch;
end-to-end scenario results are in `test-output\timeline\RESULTS.md` (handler-level pointer
bridge + UIA buttons; no physical mouse drag in the final run, bridge removed); high-contrast
theme and 125% / 150% DPI scaling are untested; `verify_render_sync.py` models game audio only;
XML export uses stored levels (mute flags are not applied to XML fade math); no automatic beat
detection, beat-synced retiming or effects; real editor import remains untested.

## Not in Draft 1

- No GitHub Actions workflow, no `latest.json`, no auto-update, no code signing / timestamping.
- No Store/MSIX packaging.
- No shell extension.

## Release checklist (when a later version is cut)

1. Update `native/Cargo.toml` version; `cargo check --workspace` to refresh `Cargo.lock`.
2. Update `AGENTS.md` / `CLAUDE.md` (`| Version |`), add the `Versioning` line above, add a
   `decisions.md` heading ending in `(X.Y.Z)`.
3. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test --workspace`.
4. `.\native\package.ps1`, run `dist\BornCut.exe` and `dist\BornCut-cli.exe`.
5. `.\installer\build-msi.ps1`; on a clean test machine install, repair and uninstall the MSI.
6. Commit, tag `vX.Y.Z` (the hook validates it), push with `--follow-tags`.

---

Related: [[docs/testing/testing-strategy]] | [[docs/architecture/structure]] | [[decisions]] | [[docs/third-party]]
