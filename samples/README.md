# Sample timeline exports

Two ready Final Cut Pro 7 XML timelines exported by BornCut from the real-media project
`test-output\final\final.json` (six Apex Legends DVRs + one Valorant DVR, 16 enabled shots,
32.45 s, with the fetched YouTube song mixed at 80 % and a 2 s end fade). The XMLs were produced
from the round-3 re-analysis of that project, stored at `test-output\round3\final\final.json`.

| Folder | App picker used | Montage | Shots | Sequence | Markers |
| --- | --- | --- | --- | --- | --- |
| `mixed_premiere\borncut_timeline.xml` | Premiere Pro | All games in one montage | 16 (15 Apex + 1 Valorant manual) | 1947 frames (32.45 s) | 16 |
| `apex_vegas\apex-legends_timeline.xml` | VEGAS Pro | One game: Apex Legends | 15 | 1707 frames (28.45 s) | 15 |

Both files use the same format (see `docs/integrations/timeline-export.md`); the app name only
selects the import path note shown by the CLI/UI:

- Premiere Pro: `File > Import`
- VEGAS Pro: `File > Import > Final Cut Pro 7 (*.xml)`

The clips are referenced in place at their absolute paths on the machine that produced them
(`test-output\real-clips\...`, hardlinks to the original DVR files) — nothing is copied beside the
XML. Move or rename those source files and the editor will ask for them again.

**Import into the real editors was not tested** (neither Premiere Pro nor VEGAS Pro is installed on
the build machine; none was launched). Structure, frame round-trips, URL encoding,
linked audio, markers and the song fade are verified by `scripts/verify_timeline.py` (max frame
round-trip error 0.00 ms).
