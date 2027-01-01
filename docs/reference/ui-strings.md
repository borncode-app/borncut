# UI Strings Reference

> Every user-facing string in `BornCut.exe` and `BornCut-cli.exe`. English only. Copy rules are in `DESIGN.md` (no subtitles, no helper paragraphs, no middle-dot punctuation).

---

## Window, toolbar, footer

| Where | String |
| --- | --- |
| Window title / title bar | `BornCut` |
| Navigation | Footer `Back` (not on Clips) and `Next` (bottom-right, Clips to Shots to Export); on Export the bottom-right button is `Export` (automation `Start export`). No header tabs. Next is disabled while a scan or analysis runs and on Clips with no checked clips; on Clips it analyzes checked clips and then opens Shots. | 
| Project name when unsaved | `Untitled project` |
| Toolbar buttons | `New`, `Open`, `Save`, `•••` > `Save a copy` (names `New project`, `Open project`, `Save project`, `More save actions`); the project name opens `Rename project`; Save shows `Saved` |
| Footer | `v0.1.0` (from `CARGO_PKG_VERSION`) |
| Open/Save dialogs | Titles `Open project`, `Save a copy`; filter `BornCut project` (`*.json`) |
| Add files dialog | Title `Add videos`, filter `Videos` |
| Add folder dialog | Title `Add folder` |
| Song file dialog | Title `Choose song`, filter `Audio` (the audio extensions) |

## Clips tab

| Where | String |
| --- | --- |
| Empty state | `Drop videos here` + `Add files` (Accent) + `Add folder` |
| Header count | `{files}, {shots}` with singular/plural (`1 file, 1 shot`, `2 files, 2 shots`) |
| Header buttons | `Add files`, `Add folder`; checkbox `Select all` (name `Select all clips`; mixed state when some clips are checked) |
| Busy panel | `Scanning {i} of {n}: {name} ({percent}%)` or `Analyzing {i} of {n}: {name} ({percent}%)`; buttons `Cancel scan`, `Cancel analysis` |
| Group header (groups with files only) | `Apex Legends`, `Valorant`, `Unknown`; meta `{files}, {shots}[, {missing} missing][ \| No shot detector yet]` with singular/plural (`1 file`, `1 shot`, `1 missing`); group checkbox `Select all` (name `Select all {game} clips`, mixed state when some clips are checked); each clip has an `Include {name}` checkbox at its left edge |
| File row | name (tooltip: full path); meta `{m:ss.cc} \| {size}[ \| Missing]`; game box `Apex Legends` / `Valorant` / `Unknown` (name `Game for {file}`); button `Add shot` (name `Add shot to {file}`); button `Remove` (name `Remove {file}`, text button after `Add shot`, disabled while a scan, analysis or export runs). click selects one row, Ctrl+click toggles, Shift+click selects the run from the anchor, Ctrl+Shift+click adds that run; selected rows have an accent outline and light accent fill; Esc or empty-list click clears, Ctrl+A selects all of the list used last. Checkbox, Remove and game choice apply to all selected when the row is selected, otherwise only to that row. Delete removes the selected clips (not while a text field has focus, never a hidden selection or on Export); Ctrl+Z restores them with their shots, order, trims and selection. Removing a clip never deletes its file on disk. Right-click menu: `Include` / `Exclude`, `Game` (submenu), `Add shot` (single clip only), `Remove`; acts on the selection when the row is selected, otherwise on that row. |

## YouTube link (video clips)

| Where | Strings |
|-------|---------|
| Add media menu | `Add files`, `Add folder`, `YouTube link` (video), `YouTube song` |
| Dialog | title `YouTube link`; box `YouTube link`; while looking up a retry line `Trying again ({n} of 5)`; title and length of the video; boxes `Start`, `End`; size (`350 MB`, `1.2 GB`); buttons `Add` (`Get yt-dlp` or `Update yt-dlp` when needed), `Cancel` |
| Dialog errors | `Invalid link`, `Invalid time`, `End must be after Start`, `Past the end of the video`, `Not enough disk space`, `A download is running` |
| Video errors | `This stream is still live.`, `This stream hasn't started.`, `YouTube is still processing this stream.`, `This video is private.`, `This video is for members only.`, `This video needs a sign-in.`, `Age-restricted videos aren't supported.`, `This video is not available.`, `This video has no length.`, `YouTube is blocking downloads on this network. Try another network or add a file.` |
| Clips panel | `Downloading {n}%`, `Joining`, `Trying again ({n} of 5)`, `Downloading yt-dlp {n}%` with `Cancel`; on failure `Network error.`, `Update yt-dlp and try again.`, `YouTube is blocking downloads on this network. Try another network or add a file.`, `Couldn't download the video.`, `Couldn't save the video.` with `Retry`, `Dismiss` |

## Shots tab

| Where | String |
| --- | --- |
| List header summary | `{shots} shots, {included} included, {m:ss.cc}` |
| List header | checkbox `Select all` (name `Select all visible shots`, applies to visible rows only); combo boxes `All clips` / clip names (name `Source clip`) and `All events` / `Knock` / `Elimination` / `Assist` / `Fight` / `Manual` (name `Event type`) |
| Empty list | `No shots yet` |
| List accessible name | `Shots` |
| Row | 96x54 thumbnail; title (shot name, or kind label when the reason is empty); include checkbox `Include {title}` (min width 0); facts: game name (only when the project has several games), `{m:ss.cc}` duration (never trimmed), `Missing` (red) when the source is missing, and source label `\| {source}` (small, dim, ellipsized; tooltip: full file name). ShadowPlay names shorten to `MM.DD HH:MM` (e.g. `12.22 01:19`), other names show the file stem. Selected rows have an accent outline and light accent fill; click/Ctrl/Shift/Shift+Ctrl select, Ctrl+A selects all of the list used last, Esc or empty-list click clears; checkbox, Star and Delete apply to the selection in one Undo step. Right-click menu: `Include` / `Exclude`, `Star` / `Unstar`, `Remove from timeline`, `Move up` / `Move down` (single shot only); acts on the selection when the row is selected, otherwise on that row |
| Kind labels | `Knocked down`, `Fight`, `Assist`, `Eliminated`, `Manual` (`Test` also exists in the model for the test profile) |
| Shot names (Apex) | `Knocked down`, `Fight (2 knocks)`, `Fight (3 knocks) + elimination`, `Assist`, `Eliminated`, `Eliminated (unsupported)`; manual shots `Manual shot` |
| No selection | `Select a shot` |
| Editor header | shot title; `{game} \| {source file}`; buttons `Move up` (name `Move shot up`), `Move down` (name `Move shot down`) |

## Preview and transport

| Where | String |
| --- | --- |
| Preview surface | accessible name `Preview`; click toggles play/pause |
| Transport buttons | `Play` / `Pause` (names `Play montage` / `Pause montage`); `Previous cut`, `Previous frame` (`−1`), `Next frame` (`+1`), `Next cut` (names and tooltips equal to the labels) |
| Time readout | `{playhead} / {total}` (`m:ss.cc`) |
| While preparing the timeline preview | Overlay `Preparing preview…` with a progress ring |

## Timeline card

| Where | String |
| --- | --- |
| Toolbar buttons | `Split` (name `Split clip at playhead`), `Remove` (name `Remove clip from timeline`), `Undo` (name `Undo`), `Redo` (name `Redo`), `Remove range` (name `Remove selected range`) |
| Toolbar time | `{playhead} / {total}` |
| Snap toggle | `Snap` (name/tooltip `Snap to playhead and cuts`) |
| Zoom / fit / more | Icon buttons with names/tooltips `Zoom out timeline`, `Zoom in timeline`, `Fit timeline to window`; overflow button name/tooltip `More timeline actions` |
| Overview strip | accessible name `Timeline overview` |
| Canvas | accessible name `Montage timeline`; empty timeline text `No shots` |
| Track headers | labels `Video`, `Song`; mute toggle names `Mute game audio`, `Mute music`; slider names/tooltips `Game audio level`, `Music level` (0-100, step 1); value text `{level}%` |
| Empty song track | button `Add song` (name `Add song`, tooltip `Choose a local audio file`) |
| Song chip | `{file stem} · {offset}` (`m:ss.cc`, stem ellipsized) |
| Canvas right-click / More menu | `Duplicate clip`, `Star` / `Unstar`, `Start here`, `End here`, `Reset to detected range`, `Split at playhead`, `Remove from timeline`, `Add beat marker` (context) / `Add beat marker at playhead` (overflow), `Remove beat marker` (context) / `Remove selected beat marker` (overflow), `Clear range`; with several clips selected `Start here`, `End here`, `Reset to detected range` and `Split at playhead` are disabled, and `Duplicate clip`, `Star` / `Unstar` and `Remove from timeline` act on all selected. Game sound row adds `Mute` / `Unmute` and `Reset volume`, acting on all selected |
| Clip selection | selected clips have an accent outline in the video row; click/Ctrl/Shift/Shift+Ctrl select, a click on a clip keeps a group until release, dragging a selected clip moves all selected clips as one block, and dragging a selected level line changes every selected shot by the same amount; double-click resets all selected levels to 100% |

## Export tab

Left column order: **Name**, **Outputs**, **Song**, **Levels**, **Output folder**. The Export Song card shows the title and duration (or `No song`) and a `Change song` link. The song selection controls below live on Clips, above its scrolling file list. With a song selected, `Choose file` is labeled `Change file`.

| Where | String |
| --- | --- |
| Name card | `Name`; text box (name `Export name`) with the project name as placeholder when empty; saved in the project as `export.export_name`; one Undo step per visit to the field |
| Outputs card | `Outputs`; rows with checkbox + quality combo (name `{Platform} quality`): `YouTube 1920x1080` (items `Standard, 12 Mbps`, `High, 24 Mbps`, `Highest, 50 Mbps`), `TikTok 1080x1920`, `Instagram 1080x1920`, `Facebook 1080x1920` (items `Standard, 12 Mbps`, `High, 18 Mbps`, `Highest, 25 Mbps`); `Discord` + `Discord target size in MB` + `MB` (default 19); `Editor timeline` + `Timeline app` (`Premiere Pro`, `VEGAS Pro`) + `Copy media beside XML` + `Copy size: {size}` or `Copy size: {size} \| {free} free` |
| Song card, no song | `Song`; `No song`; buttons `Choose file` (name `Choose song file`), `YouTube link` box (name `YouTube link`), `Fetch` (name `Fetch song`) |
| Song card, fetching | `Starting`, `Downloading {n}%`, `Trying again ({n} of 5)`, `Converting to MP3`; progress bar; `Cancel` / `Cancelling…` (name `Cancel song fetch`) |
| Song card, with song | title (falls back to `Song` when the title is empty); `{m:ss.c}` duration only (no path, no path tooltip); when missing `Missing \| {m:ss.c}` in red or `Missing` when duration is 0; `Remove` (name `Remove song`); when missing notice action `Fetch again` (name `Fetch song again`) |
| Song fetch error titles | `Check the link`, `yt-dlp is missing` (`Download yt-dlp and QuickJS to fetch songs from YouTube.` + `Get yt-dlp`), `Update yt-dlp`, `Couldn't fetch the song`, `YouTube is blocking downloads on this network. Try another network or add a file.` |
| Tool download | stage + percent line `Checking releases {n}%`, `Downloading yt-dlp {n}%`, `Downloading QuickJS {n}%`, `Finishing {n}%`, `Ready 100%`; `Cancel` (name `Cancel yt-dlp download`); success notice `yt-dlp ready` / `yt-dlp {version}, QuickJS {version}. Fetch the song again.`; error `Couldn't download yt-dlp` |
| Local song error | `Couldn't read this song` / `Choose an MP3, M4A, WAV or other audio file.`, Details `FFmpeg could not read {path}` |
| Levels card | `Levels`; `Game audio` slider (name `Game audio level`, step 5, `{value}%`) + `Mute` checkbox (name `Mute game audio`); `Music` slider (name `Music level`, step 5, `{value}%`) + `Mute` checkbox (name `Mute music`) |
| Output folder card | `Output folder`; folder path; `Change` (name `Change output folder`) |
| Summary card (right, 300 px) | `Summary`; one line per montage `{title}: {n} shots, {m:ss.cc}` (or `No shots to export`); `Audio: ...`; `Outputs: {Platform} {mbps} Mbps ({Level})`, `Discord {mb} MB`, `{App} timeline`; `Estimated size: {size}`; `{n} shots have missing sources` (red, when any); `{n} tasks` (renders after identical vertical outputs are merged into one render + copies, plus timelines) |
| Export button | `Export` (name `Start export`) |

## Export status line

| Where | Text |
| --- | --- |
| Running | `Exporting {name}`, `{percent}%`, time left `45 s left` / `2 min 15 s left` / `1 h 5 min left` (or `Finishing`; absent until known, cleared on cancel/failure/done), `Cancel` |
| Done | `Exported {name}` (plus `. Not 60 fps: {files}`), `Open folder`, dismiss |
| Failed | `{name}: {message}`, `Retry`, `Open folder` when something was made, dismiss |
| Close while running | `Stop the export and close?`, `Stop and close`, `Keep exporting` |
| Close with unsaved changes | `Save changes to "{name}"?`, `Save and close`, `Don't Save`, `Keep exporting` |

## Notices and errors

| Trigger | Title / message |
| --- | --- |
| Scan complete | `Scan complete` / `Scanned {n} files, added {k} videos.`; skipped parts `Skipped {n} non-video files.`, `{n} could not be read.` |
| Scan stopped | `Scan stopped` / partial message |
| Analyze complete | `Analysis complete` / `Analyzed {n} files and added {k} shots.[ {c} files from cache.][ No shot detector yet for {games}.]` |
| Analyze nothing new | `Nothing analyzed` with the applicable parts |
| Analyze errors | `Analysis finished with errors` / message or `Some files could not be analyzed.` + `Details` |
| Analyze cancelled | notice ends `Stopped early.` |
| No clips | `No videos yet` / `Add videos first.` |
| Open/Save failure | `Couldn't open the project` / `Check that the file is a BornCut project.`; `Couldn't save the project`; `Couldn't open the picker` / `Try again.` |
| Local song unreadable | `Couldn't read this song` / `Choose an MP3, M4A, WAV or other audio file.` + Details `FFmpeg could not read {path}` |
| Timeline preview failed | `Couldn't prepare preview` / `Timeline preview couldn't start.` + Details (`FFmpeg is missing.`, `The preview player couldn't open the proxy.`, or the core error) |
| Timeline clip cannot be decoded | `Can't preview a clip` / `{file}: The {codec} codec is not installed.` or `{file}: {Windows error}`; the other clips keep playing |
| Draft open or taken over elsewhere | `This project is open in another window` / `Close it there first.` or `Changes here are no longer saved.` |
| Audio notice (Shots, beside the playback time) | `No audio output` when no output device opens (playback runs on the system clock); `Song audio unavailable` when neither Media Foundation nor the bundled FFmpeg can read the song. Shown while playing; cleared when the engine reports no problem. |
| FFmpeg missing | `FFmpeg is missing` / `Place ffmpeg.exe next to BornCut.exe or on PATH.` |
| Export prerequisites | `No outputs selected` / `Choose at least one output.`; `Nothing to export` / `Enable shots and choose at least one output.`; `Song file is missing` / `Fetch the song again or remove it.` or `Choose the song file again or remove it.`; `A source file is missing` / `Restore the file or disable its shots.`; `Timeline failed` / `Source file not found: {path}` |
| Export failure | InfoBar title = task label; message from core; `Details` = FFmpeg stderr tail |
| Detail expander | `Details` |
| A missing file | `Missing` appended to meta lines; group meta `, {n} missing` |

## CLI (`BornCut-cli.exe`)

| Command | Output shape (stdout unless noted) |
| --- | --- |
| `scan` | stderr `Scanning {i}/{n}: {name}`; stdout `Added {a} files ({b} already in the project).`, `Skipped {k} non-video files.`, `Failed: {name}: {message}`, three group lines `{Game}: {files} files, {shots} shots, {missing} missing[ [off]]`, `Project: {path}` |
| `analyze` | stderr `{name} {i}/{n}: {percent}`; stdout `{Game}: analyzed {n}, added {k} shots and {m} events[, {a} already analyzed][, {c} from cache]`; `No shot detector for {Game} yet. No shots were changed.`; `Test profile (not real detection): analyzed …, added … shots and … events[ (N from cache)]`; `Failed: …`; group lines |
| `render` | options `--name <text>`, `--youtube --tiktok --instagram --facebook --vertical` (`--vertical` = TikTok), `--quality standard\|high\|highest`, `--bitrate <Mbps>` (5-50, overrides quality, Instagram caps at 25); `Encoder: {encoder} \| Output folder: {dir}`; when `--music` is a YouTube link, song fetch stderr progress lines `Finding song`, `Downloading {n}%`, `Trying again ({n} of 5)`, `Converting to MP3`, `Saving`; per task stderr `Rendering {file}`, progress `  {percent}%` plus `  {time left}` once known, `Done: {path} ({size}) with {encoder} in {n} attempt(s)` and `  Copied: {path}` for each identical vertical platform copied from that render; `Failed: {name}: {message}` / `Cancelled: {name}`; `Timeline: {path} ({n} shots)`, `  Copied media: {dir} ({size})`, `  Note: {clip} is not 60 fps; cuts may need checking in the editor.`; `Timeline failed: …` |
| `export-timeline` | options include `--name <text>`; `Timeline: {path} ({n} shots)`, the app note from `timeline::app_note` (`Premiere Pro: File > Import`, `VEGAS Pro: File > Import > Final Cut Pro 7 (*.xml)`), optional `Copied media` and VFR `Note:` lines |
| `get-yt-dlp` | progress lines (`Checking releases.`, `Downloading yt-dlp …%`, …), then `yt-dlp {version} -> {path}` and `QuickJS {version} -> {path}` |
| Errors | plain sentence on stderr; exit 2 for usage errors, 1 for failed work (or one or more failed items); `help` / `--help`, `--version` |

The CLI prints the full help text (`BornCut-cli help`); the usage block at the top of
`native/crates/cli/src/main.rs` is the source. `analyze` help line: `--jobs <n>  Files analyzed in parallel (default 2)`; without `--jobs`, analysis uses 2 workers on machines with at least 3 logical CPUs, otherwise 1.

---

Related: [[DESIGN]] | [[docs/features/review-and-trim]] | [[docs/features/timeline-workflows]] | [[docs/features/export]]
## Timeline 1.1 additions

- Track headers: `Game`, `Game sound`, `Song`.
- Song beat context menu: `Set as downbeat`.
- Game sound context menu: `Mute`, `Unmute`, `Reset volume`.
- Right-click menus: Clips row (`Include` / `Exclude`, `Game`, `Add shot`, `Remove`), Shots row (`Include` / `Exclude`, `Star` / `Unstar`, `Remove from timeline`, `Move up`, `Move down`), timeline (`Star` / `Unstar` and batch actions for the selection).
