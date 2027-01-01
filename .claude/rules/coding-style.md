# Coding Style Rules (Stable)

1. **Rust workspace layout** - `native/crates/core` holds all rules (media probe, classification,
   game profiles, analysis, project files, render commands, timeline export, music fetch, yt-dlp
   tool download). `crates/gui` is the WinUI 3 app (`BornCut.exe`), `crates/cli` is the console
   binary (`BornCut-cli.exe`). Do not move product logic into the GUI or CLI.

2. **English UI strings** - all user-facing text is in English. When adding or modifying UI strings,
   check `docs/reference/ui-strings.md` for existing wording.

3. **No botsplaining** - no helper paragraphs, no subtitle repeating a label, no `Status:` prefix,
   no success dialogs, no explanation of how detection, bitrates or syncing work. Errors state
   cause + next step; raw output stays under `Details`.

4. **UTF-8 encoding** - source files are UTF-8; identifiers, comments, and docs are English.

5. **FFmpeg only at runtime** - never hardcode an FFmpeg path and do not depend on `ffprobe`.
   Use `borncut_core::find_ffmpeg()` and handle `None` (GUI InfoBar, CLI message + exit 1).
   yt-dlp and QuickJS-NG are optional user-downloaded tools for YouTube songs only.

6. **Windows target** - child processes use `CREATE_NO_WINDOW`; paths are `PathBuf`/`OsString`
   passed directly to `Command` (no lossy conversions for real arguments). URLs for yt-dlp are
   passed after `--` as a separate argument, never through a shell.

7. **Threading** - worker threads never touch UI objects. They send `Message` values through
   `ComponentCompletion`. UI updates happen in `update`/`view`. Closing the window cancels and
   joins running workers, stops FFmpeg/yt-dlp and removes partial outputs.

8. **windows-reactor is pinned preview** - keep `=0.101.0` unless deliberately upgrading.

9. **Originals are read-only** - clips and songs are never modified or overwritten. Exports get
   fresh numbered names; writes go to temp files and are moved into place only on success.

10. **Only network on user action** - nothing contacts the network until the user clicks
    Get yt-dlp, Update, or Fetch for a YouTube song.

11. **No speculative features** - no configuration systems for single-use code, no abstractions
    for one-off operations.
