# YouTube video clips

`Add media > YouTube link` saves a finished video or stream, or a time range of it, as an ordinary clip. Code: `native/crates/core/src/stream.rs`, `native/crates/gui/src/stream_add.rs`. Tools (yt-dlp, QuickJS) are found and downloaded as for songs ([[docs/integrations/youtube-music]]).

## Links and times

`https` links on `youtube.com`, `www.`, `m.`, `music.` and `youtu.be`: `watch?v=`, `/live/`, `/shorts/`, `youtu.be/<id>`. Only the validated video id reaches a command line (`https://www.youtube.com/watch?v=<id>`, after `--`). Times are `1:20:00`, `80:00` or seconds; `t=` fills Start. Live, upcoming, private, members-only and age-restricted videos are refused. A sign-in / not-a-bot challenge is retried automatically (below) before it is refused. No cookies, no account.

## Download

1. `yt-dlp --dump-single-json` with `--extractor-args youtube:player_skip=js` (about 4 s; without it about 25 s, used only when the quick answer has no playlist).
2. Format: 60 fps first, then H.264, then height up to 1080p; original-language audio.
3. With HLS playlists: only the parts covering the range are fetched over HTTPS from `googlevideo.com` and its subdomains, including `manifest.googlevideo.com`. Redirects are limited to five hops and each destination must pass the same check before it is contacted. Parts are fetched 8 at a time, appended in order, and joined by FFmpeg with stream copy. The audio offset comes from the packed-audio timestamp tag.
4. Without HLS: yt-dlp downloads the chosen formats. A range under 20% of the video uses `--download-sections` (reads at about playback speed); a larger one downloads the whole video and cuts it.

The clip starts at the start of the HLS part holding Start (up to about 6 s early; parts begin with a keyframe, so nothing is re-encoded) and ends at End.

## Sign-in / not-a-bot retries

Lookup and the yt-dlp download path share the retry helper in `crates/core/src/ytdlp.rs` with songs. Only when the classified failure is YouTube's sign-in / not-a-bot challenge, the action retries automatically: at most 4 more times (5 attempts total), pausing 3, 6, 10 and 15 s, with `--sleep-requests 1` added on retries only. The first attempt, all other options and the default client stay the same; no cookies, proxies, tokens or plugins. The YouTube link dialog shows `Trying again (2 of 5)` while the lookup is retried, and the Clips panel download card shows it while the download is retried. `Cancel` acts at once, including during a pause, and leaves no process or temp files. Other failures (private, age, members-only, unavailable, live, too long, offline, extractor) are never retried. After the fifth refused attempt the message is "YouTube is blocking downloads on this network. Try another network or add a file."; Retry runs the download again without updating the tools. One sequential loop runs per user action, never in parallel, with nothing left in the background after a failure.

## Files

`<output folder>\YouTube\<title> [<id> h.mm.ss-h.mm.ss].mp4`, with milliseconds appended to fractional times. The same video and range is reused; two windows cannot write the same partial download. Removing a clip or project never deletes the video. A network error keeps incomplete data for Retry; cancelling or closing an active download removes it. The disk-space check includes the full download when yt-dlp must download the whole video before cutting a range. The project stores the link and range in `links` (older projects load without it).

## Measure

`cargo run --release -p borncut-core --example stream_fetch -- <tools folder> <link> <out folder> [start] [end]`

## Measured (2027-01-01, home connection, RTX NVENC machine)

The YouTube clip author measured these results on a finished stream. The 20-minute sample retained all 16 reference knocks; cancellation and closing also passed.

| Item | Result |
| --- | --- |
| Lookup | 3 to 4 s |
| 3 min range: parts / `--download-sections` | 2.5 s / 131 s |
| 60 min range (2.18 GB) | 131 s including 12 s joining; 3600.0 s, no audio drift |
| Analysis, 20 / 60 min | 98 s / 241 s; app and FFmpeg working set 188 / 198 MB |
| Export of the found shots, 20 / 60 min | 20 s / 48 s; working set 584 / 632 MB |
| App while scrubbing, 20 / 60 min | peak working set 383 / 448 MB |
