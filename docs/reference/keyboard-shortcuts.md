# Keyboard shortcuts

The map follows Adobe Premiere Pro's default Windows shortcuts (Adobe's default keyboard shortcuts page, last updated 2026-01-07) where BornCut has the matching feature. Where BornCut differs, the table says so. The same list is in the app under the ••• menu on the Shots page, as **Keyboard shortcuts**.

Source: `native/crates/gui/src/keys.rs` (`key_outcome`, `SHORTCUT_GROUPS`).

## How keys are read

- Letter keys match the Windows virtual key, so `K` works the same on the US and Thai layouts.
- `=`, `-`, `\`, `'` and `/` also match their physical scan code, because some layouts report other virtual keys for them.
- While a text field has focus, every key goes to the text field: typing, `Ctrl+Z` and the other text editing keys are not intercepted.
- `Space` is always handled, so it never clicks a focused button. It plays or pauses only on the Shots page.
- Only step and zoom keys repeat when held (`Left`, `Right`, `Shift+Left`, `Shift+Right`, `=`, `-`). Every other key acts once per press.
- Keys that belong to one page do nothing on the others. File keys (`Ctrl+N`, `Ctrl+O`, `Ctrl+S`, `Ctrl+Shift+S`, `Ctrl+I`, `Ctrl+M`) are ignored while a scan or analysis runs. Undo and redo always work.

## Mapping

Page: **Shots** unless marked **All**.

| Key | Action | Premiere default | Notes |
| --- | --- | --- | --- |
| `Space` | Play / pause | Space | Shots only |
| `K` | Pause | K (stop) | |
| `L` | Play | L (forward) | |
| `J` | Not bound | J (reverse shuttle) | Reserved; no reverse play in the engine |
| `Left` / `Right` | Previous / next frame | Same | Repeats |
| `Shift+Left` / `Shift+Right` | 5 frames back / forward | Nudge clip (Alt+Shift) | Moves the playhead, not a clip |
| `Up` / `Down` | Previous / next cut | Same | |
| `Home` / `End` | Start / end | Same | |
| `Page Up` / `Page Down` | Previous / next screen | Same | One visible width |
| `Ctrl+K`, `Ctrl+B` | Split at playhead | Ctrl+K | `Ctrl+B` is New Bin in Premiere; BornCut adds it as a second split key |
| `Q` / `W` | Trim clip start / end to playhead | Ripple trim previous / next edit | Targets the clip under the playhead; the clip does not need to be selected |
| `Delete`, `Shift+Delete`, `Backspace`, `Alt+Backspace` | Remove selected clip(s) from the project | Clear / Ripple delete | On the Editor page only. On Clips, removes the selected clips (or the clip at the pointer); on Shots, removes the selected marker first, else the selected shot(s) from the timeline. Never acts on a hidden selection or on the Export page. The file on disk is never touched |
| `Shift+E` | Enable / disable selected clip | Same | |
| `Ctrl+Shift+/` | Duplicate selected clip(s) | Same | Duplicates every selected clip in one undo step |
| `Ctrl+Z` | Undo | Same | All pages |
| `Ctrl+Shift+Z`, `Ctrl+Y` | Redo | Ctrl+Shift+Z | `Ctrl+Y` is an extra key |
| `I` / `O` | Range in / out at playhead | Same | |
| `Ctrl+Shift+X` | Clear range | Same | |
| `'` | Remove range | Extract | Removes the range and closes the gap |
| `M` | Add beat marker at playhead | Same | Needs a song |
| `Shift+M` | Next beat marker | Same | |
| `Ctrl+Shift+M` | Previous beat marker | Same | |
| `=` / `-` | Zoom in / out around playhead | Same | Each press is 1.5× |
| `\` | Fit timeline to window | Zoom to sequence | |
| `S` | Snap on / off | Same (Snap in Timeline) | BornCut's `S` is snap, not split. Split is `Ctrl+K` / `Ctrl+B` |
| `,` / `.` | Move the selected edit point 1 frame | Trim backward / forward one frame | With `Shift`: 5 frames |
| `Shift+Z` | Fit / previous zoom | Zoom to sequence toggle (`\`) | Also `Shift` + wheel: track height; middle-button drag: pan |
| `Esc` | Cancel the current drag; when not dragging, clear the visible list selection | Not in Premiere's list | During a group drag the pre-drag order and selection are restored |
| `Menu` (Apps key), `Shift+F10` | Context menu of the focused row or timeline | Not in Premiere's list | Native Windows menu key; the timeline takes focus in the editor and right-clicking a Clips or Shots row focuses that row |
| `Ctrl+A` | Select all rows of the Clips or Shots list used last | Select All | Lists only; ignored while typing |
| `Ctrl+N` | New project | New Sequence | Premiere's `Ctrl+N` creates a sequence; BornCut has projects, not sequences |
| `Ctrl+O` | Open project | Same | All pages |
| `Ctrl+S` | Save | Same | Saves into BornCut's own library; no file dialog |
| `Ctrl+Shift+S` | Save a copy | `Ctrl+Alt+S` in Premiere | Writes a project file where you choose |
| `Ctrl+I` | Add files | Import | |
| `Ctrl+M` | Export page | Export Media | Opens the Export page |

The ••• menu on the Shots page shows the matching key beside each item it has (for example `Split at playhead    Ctrl+K`). Menu labels are text; the key actions are not tied to the labels.

## Premiere shortcuts not in BornCut

Grouped as in Adobe's list. A shortcut is left out when BornCut has no feature for it, or when its meaning does not fit BornCut's model. No key is assigned to a feature that does not exist.

**File and Edit menus**

- New Project (`Ctrl+Alt+N`), Close and Close Project (`Ctrl+W`, `Ctrl+Shift+W`), Exit (`Ctrl+Q`): BornCut has one project window and closes from its title bar.
- Import from Media Browser (`Ctrl+Alt+I`): no media browser.
- Send to Media Encoder (`Alt+Shift+M`), Get Media File Properties (`Ctrl+Shift+H`), Edit Original (`Ctrl+E`), Find (`Ctrl+F`): no such feature.
- Cut, Copy, Paste, Paste Attributes (`Ctrl+X`, `Ctrl+C`, `Ctrl+V`, `Ctrl+Alt+V`): clips are not copied as objects; use Duplicate.
- Deselect All (`Ctrl+Shift+A`): BornCut clears the list selection with `Esc` or a click on empty list space. `Ctrl+A` selects all rows of the list used last.
- Keyboard Shortcuts editor (`Ctrl+Alt+K`): BornCut has no remapping. The list is the ••• menu item.

**Clip and Sequence menus**

- Make Subclip (`Ctrl+U`), Speed/Duration (`Ctrl+R`), Audio Channels, Audio Gain (`G`), Link (`Ctrl+L`), Group (`Ctrl+G`), Ungroup: no subclips, speed, linking, grouping or per-clip audio gain. Music and game audio levels are set on their own track controls.
- Insert, Overwrite, Match Frame (`F`), Reverse Match Frame (`Shift+R`), Trim Edit (`Shift+T`), Extend Selected Edit to Playhead (`E`), Render Effects In to Out (`Enter`), Next/Previous in Sequence: no source monitor, trim dialog, effects or multiple sequences.
- Add Edit to All Tracks (`Ctrl+Shift+K`): BornCut has one video track. `Ctrl+K` already cuts it.
- Lift (`;`): included clips are packed back to back, so a lift would leave no gap to keep. `'` removes the range and closes the gap, like Extract.
- Apply Video / Audio Transition (`Ctrl+D`, `Ctrl+Shift+D`), Apply Default Transitions (`Shift+D`): no transitions.
- Captions (`Ctrl+Alt+A`, `Ctrl+Alt+C`, `Ctrl+Alt+Up` / `Down`): no caption tracks.
- Make Subsequence (`Shift+U`): no nested sequences.

**Markers**

- Mark Clip (`X`), Mark Selection (`/`): BornCut's range is `I` / `O`; the clip's own range is set by trims.
- Go to In / Out (`Shift+I`, `Shift+O`), Clear In / Clear Out (`Ctrl+Shift+I`, `Ctrl+Shift+O`), Clear Selected Marker (`Ctrl+Alt+M`), Clear All Markers (`Ctrl+Alt+Shift+M`): not implemented. Range edges are visible on the ruler; `Ctrl+Shift+X` clears both.

**Tools and timeline**

- Tool keys `V`, `A`, `B`, `N`, `R`, `C`, `Y`, `U`, `P`, `H`, `Z`, `T`: BornCut has one pointer mode. Trims, moves and range edits are drag or key actions, so there is no tool to pick.
- Nudge Clip Selection (`Alt` + arrows), Slide and Slip Clip Selection (`Alt` + `,` / `.`, `Ctrl+Alt` + arrows): these move clips inside a sequence. BornCut's arrows move the playhead, and clip order is changed by drag or the Move up / Move down buttons.
- Increase / Decrease Track Height (`Ctrl+=`, `Ctrl+-`, `Alt+=`, `Alt+-`): track heights are fixed.
- Clear Selection (`Backspace` / `Delete` in the timeline): the same keys remove the selected clip here, which is the Premiere Project-panel meaning.
- Set Work Area In / Out (`Alt+[`, `Alt+]`): no work area; the range replaces it.
- Show Next / Previous Screen: mapped (`Page Down` / `Page Up`).

**Panels, windows and monitors**

- Workspaces (`Alt+Shift+0` to `9`), Maximize Frame (`` ` ``), Panel focus (`Shift+1` to `9`), Show/Hide Tracks, Loop, Meter Input(s), Show Rulers, Show Guides, Snap in Program Monitor, Nudge Selected Object (`Ctrl+Arrows`), Lock Guides: no panels, monitor or graphic layers.
- Project panel keys (`Ctrl+B` New Bin, `Ctrl+Page Up/Down`, `Shift+H`, `Shift+[`, `Shift+]`, `Shift+\`, `Ctrl+Delete`, Move Selection): no bins, list or icon view, hover scrub, or project-panel selection.
- History panel and Effects Controls keys: no history panel; no effects.

## Checks still to do by hand

- Real key input under the Thai layout. The automated checks sent virtual-key and scan-code chords through whatever layout was active; they did not switch between US and Thai. Letter, `=`, `-`, `\`, `'` and `/` on Thai keys are covered by the unit tests only.
- `Space` on a focused button (Tab to a button, then Space).
- `Enter` and `Tab` for focus movement between controls.
- `Ctrl+N`, `Ctrl+O`, `Ctrl+I` and `Ctrl+Shift+S` open the expected native pickers. Only `Ctrl+M` and `Ctrl+S` were exercised.
