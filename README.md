# BornCut 1.2.0

BornCut finds the highlight shots in your game recordings and exports them as a montage. Apex Legends and Valorant shots are found automatically.

## Requirements

Windows 10 (1809 or later) or Windows 11, 64-bit. Windows "N" editions also need the Media Feature Pack. FFmpeg is included.

## Install

Downloads are not published yet. Until then, build it from source as described in [Build and release](docs/build/build-and-release.md).

Use one of the two:

- **Installer:** run `BornCut-1.2.0-Setup.msi`. It installs for your user only, without administrator rights.
- **Portable:** right-click the zip > Properties > tick **Unblock** if shown, then extract it and run `BornCut.exe`.

BornCut is not signed. If Windows shows **Windows protected your PC**, click **More info**, then **Run anyway**. Do this only for files you got from someone you trust. `SHA256SUMS.txt` lists the expected checksums; compare with `Get-FileHash <file>` in PowerShell.

Uninstalling keeps your projects in `%LOCALAPPDATA%\BornCut`.

## First montage

1. **Create project**, then **Add media** > **Add files** and pick your recordings. Apex Legends and Valorant clips are analyzed automatically.
2. In **Shots**, untick what you do not want. For other games use **Add shot** on the clip. **Pick best** fits shots to the song or a target length and asks before applying.
3. To add a song, choose **Add media** > **YouTube song**, paste a link, and choose **Add** or **Get yt-dlp and add**. For a local audio file, use **Add media** > **Add files**.
4. Press **Sync to beat** to put the cuts on strong beats, then check the result with `Space`. The wheel scrolls the timeline; hold `Ctrl` or `Shift` to zoom at the pointer.
5. Press **Export**, choose the outputs, then **Export** again (bottom right).

Shortcuts are under the **⋯** menu > **Keyboard shortcuts**.

Choose **Add media** > **YouTube link** to add a finished stream or video. Set **Start** and **End** for a range, or leave the defaults for the whole video. Downloads stay in the output folder's `YouTube` subfolder after you remove a clip or project. Live, private, and members-only videos are unsupported.

The timeline has **Game**, **Game sound**, and **Song** rows. Drag the level line on **Game sound** to adjust a shot's volume.

After **Sync to beat**, drag a downbeat or choose **Set as downbeat** to correct the cuts without moving the song.

## Exports

YouTube (1920x1080, 60 fps), TikTok, Instagram and Facebook (1080x1920, 60 fps) each with Standard, High or Highest quality, Discord (kept under a size you set), and timelines for Premiere Pro, VEGAS Pro or DaVinci Resolve. Name the export yourself, and existing files are never overwritten.

## Privacy

Your videos stay on your PC. BornCut has no account or telemetry of its own. It uses the network only when you get something from YouTube: it then downloads yt-dlp and QuickJS from GitHub if they are missing, and the song from YouTube. Use only music you have the right to use. Project files and exported timelines contain the full paths of your clips.
Adding a clip from a YouTube link downloads that video, or the time range you chose; use only videos you have the right to use.

## Known limits

- Apex detection was tested only on 1080p60 recordings.
- Valorant detection is less tested than Apex; colour-blind enemy colours and screens other than 16:9 are untested.
- Importing the timelines into Premiere Pro and VEGAS Pro is untested.
- AV1 recordings decode slowly with the included FFmpeg.

## Licences

The `.txt` files beside `BornCut.exe` cover the third-party parts. FFmpeg (`ffmpeg.exe`) is GPLv3: see `FFmpeg-NOTICE.txt` for its version and source.

BornCut's own code is [MIT](LICENSE).

BornCut is not affiliated with or endorsed by Electronic Arts, Respawn, Riot Games, Google, TikTok, Meta or Discord.
