# YouTube music (yt-dlp + QuickJS-NG)

Select the project song in the Clips tab. Choose a local audio file (MP3, M4A, AAC, WAV, FLAC, OGG, OPUS, WMA, M4B, AIFF), or enter an authorized YouTube link and press `Fetch`. Opening a project or pasting a link does not start a request. Export summarizes the same song and links back to Clips. Fetch uses `yt-dlp.exe` and QuickJS-NG `qjs.exe`; neither binary is bundled.

## Tool discovery

- `yt-dlp.exe`: folder of `BornCut.exe` → `%LOCALAPPDATA%\BornCut\` → `PATH`.
- `qjs.exe`: folder of the found `yt-dlp.exe` → folder of `BornCut.exe` → `%LOCALAPPDATA%\BornCut\` → `PATH`.

When either is missing the song fetch shows "yt-dlp is missing" ("Download yt-dlp and QuickJS to fetch songs from YouTube.") with a "Get yt-dlp" action. Fetch failures whose output points at an outdated extractor show "Update yt-dlp" (same download action). The download card shows the stage and percent (`Downloading yt-dlp 42%`, `Downloading QuickJS 80%`, `Finishing`) and a success notice `yt-dlp ready` / `yt-dlp <version>, QuickJS <version>. Fetch the song again.`

## "Get yt-dlp" download

`borncut_core::tools::install_tools` (shared by the GUI action and `BornCut-cli get-yt-dlp`):

1. Reads the latest GitHub release of `yt-dlp/yt-dlp` and `quickjs-ng/quickjs` (drafts and prereleases are rejected).
2. Picks the asset `yt-dlp.exe` and `qjs-windows-x86_64.exe`. Each asset must have a `sha256:<64 hex>` digest published in the release asset metadata; a missing digest fails the download (it never skips verification).
3. QuickJS-NG must be at least 0.12.0 (parsed from the release tag, e.g. `v0.19.0`).
4. Downloads to `.part` files with progress, checks the byte length and SHA-256 of each, and only after both pass renames them to `yt-dlp.exe` and `qjs.exe` in `%LOCALAPPDATA%\BornCut\`.
5. Cancel, network failure or checksum mismatch removes the `.part` files and leaves any previous working copies untouched.

Real measurement (2026-12-30, this machine, home connection):

| Item | Result |
| --- | --- |
| `BornCut-cli get-yt-dlp` wall time | **1.6 s** |
| yt-dlp | `2026.12.12`, 23,676,803 bytes, `sha256:4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6` |
| QuickJS-NG | `v0.19.0`, 1,979,896 bytes, `sha256:b1315b129faab4fd7fa466946289f33446917476e86cbb5ad523124318e6628c` |
| Added disk | 25,656,699 bytes (25.7 MB / 24.5 MiB) |
| Version check | `yt-dlp.exe --version` → `2026.12.12`; `qjs.exe --version` → `0.19.0` |

## Link rules

`validate_youtube_url` accepts only `https://` links on `youtube.com`, `www.youtube.com`, `m.youtube.com`, `music.youtube.com` and `youtu.be`, with a single video id (`watch?v=`, `youtu.be/<id>`, `/shorts/<id>`). Playlists, `/live/` links, user info, ports, non-https, whitespace and control characters are rejected with a message under the link field. `--no-playlist` is always passed, so a link that carries a list parameter fetches one video.

Additional guards while yt-dlp runs:

- `--match-filter "!is_live & duration > 0 & duration <= 1200"` rejects live streams, unknown-length items and anything longer than 20 minutes.
- `--max-filesize 300M` caps the download at 300 MiB.
- No cookies, no browser login, no account, no config file.

## yt-dlp invocation

```
yt-dlp.exe --ignore-config --no-playlist --newline --progress
  --no-js-runtimes --js-runtimes "quickjs:<full path to qjs.exe>"
  --ffmpeg-location <folder containing ffmpeg.exe>
  --match-filter "!is_live & duration > 0 & duration <= 1200" --max-filesize 300M --no-simulate
  --print "before_dl:__BORNCUT_META__%(id)s<TAB>%(title)s<TAB>%(duration)s"
  --progress-template "download:__BORNCUT_PROG__%(progress._percent_str)s"
  --extract-audio --audio-format mp3 --audio-quality 0
  --paths <temp folder> --output "%(id)s.%(ext)s" -- <url>
```

- The URL is always a separate argument after `--`; no shell is involved (`CREATE_NO_WINDOW`, job object, killed on cancel/close).
- On retries after a sign-in challenge, `--sleep-requests 1` is added before the other options; the first attempt does not have it.
- The official `yt-dlp.exe` already contains yt-dlp-ejs, so no separate script bundle is needed. The JavaScript runtime is passed explicitly by full path with `--no-js-runtimes --js-runtimes quickjs:<path>`; `--remote-components` is never enabled, so yt-dlp cannot fetch extra components at runtime.
- stdout lines are parsed for the metadata record and download percent; stderr is drained on its own thread and kept (tail) for the Details expander.
- After download, the MP3 is moved into `%LOCALAPPDATA%\BornCut\music\` under a safe name: `<title> [<video id>].mp3`, where the title has reserved characters, control characters and whitespace runs replaced, trailing dots/spaces removed, is capped at 80 characters, and gets a leading `_` when it is a reserved Windows device name (`CON`, `PRN`, `AUX`, `NUL`, `COM1`... `LPT9`). The app never overwrites: an existing file for the same video is reused before going to the network.
- The temp folder (`.part` files, the raw `.m4a`/`.webm`) is removed on success, cancel, failure and window close.
- Failure classification is shared with video clips (`crates/core/src/ytdlp.rs`): invalid URL → "Check the link"; missing tools → "yt-dlp is missing" + Get yt-dlp; outdated extractor / failed JS challenge → "Update yt-dlp"; live/too long → limit message; sign-in / not-a-bot → automatic retry (below); everything else → "Couldn't fetch the song" with raw output under Details.
- Sign-in / not-a-bot retries: when the classified failure is YouTube's sign-in challenge, the fetch retries automatically, at most 4 more times (5 attempts total), pausing 3, 6, 10 and 15 s and adding `--sleep-requests 1` to the retries only. The first attempt is unchanged; all other options and the default client stay the same, with no cookies, proxies, tokens or plugins. The song panel (and the Song row on the timeline) shows `Trying again (2 of 5)` while retrying (2 to 5). `Cancel` stops at once, including during a pause, and removes the process and temp folder. Other failures (private, age, members-only, unavailable, too long, offline, extractor) are never retried. If all five attempts are refused, the message is "YouTube is blocking downloads on this network. Try another network or add a file." and Retry starts again without updating the tools. The shared retry loop is sequential and leaves nothing running after a failure.

The project stores the audio file path, title, duration and the source URL. The Song card shows only the title and duration (`10:34.7`; no path or path tooltip); if the MP3 is later deleted, the card shows `Missing | {duration}` in red (or `Missing` when the duration is 0) and offers "Fetch again".

During export the song is mixed under the game audio with its level, trimmed at the montage end with a 2 s fade (never looped) and limited (`alimiter`). Single-pass renders are montages with at most the tuning's chunk size (max `RENDER_CHUNK_CUTS = 6`; 2–6 cuts depending on encoder, decode mode and orientation, see `docs/integrations/ffmpeg.md`), where this happens in the same FFmpeg call as the cuts; for chunked renders above that size the per-cut chunks carry only game audio and the song is applied in the final concat mux.

## Real check

Fetched in the GUI on 2026-12-30 with the tools above: `https://www.youtube.com/watch?v=aqz-KE-bpKQ` (Big Buck Bunny, Blender Foundation, CC BY 3.0).

- InfoBar: "Song ready — Big Buck Bunny 60fps 4K - Official Blender Foundation Short Film (10:34.7)".
- Saved: `%LOCALAPPDATA%\BornCut\music\Big Buck Bunny 60fps 4K - Official Blender Foundation Short Film [aqz-KE-bpKQ].mp3`.
- `ffprobe`: MP3, 48 kHz stereo, 634.656 s, 19,228,943 bytes, 242 kbps average (yt-dlp `--audio-quality 0` VBR); full decode with `-xerror` exit 0.
- The result was mixed into the round-2 sample montage (YT, Vertical, Discord and the premiere timeline) and is still the song on the round-3 sample timelines regenerated from `test-output\round3\final\final.json` (see `samples\README.md` and `docs/features/export.md`).
- Approximate UI timing from polling: progress appeared within 2.5 s, "Converting to MP3" at 12.5 s, ready before 20.5 s. The exact end time was not captured to the millisecond.

Tests use a fake `yt-dlp.exe` (`crates/core/tests/bin/fake_ytdlp.rs`) that records its arguments and drives every failure mode, including sign-in sequences with injected short pauses; no test touches the network.

## Licences

- yt-dlp: Unlicense (public domain dedication). Downloaded as an unmodified official release asset.
- QuickJS-NG: MIT. Downloaded as an unmodified official release asset (`qjs-windows-x86_64.exe`).
- Neither is part of this repository or of `dist\`.
