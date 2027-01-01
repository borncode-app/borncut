# UI Language Rules (Stable)

1. **All user-facing strings are English** - window titles, button labels, error messages, dialog
   titles, and file dialog titles. Use the wording in `docs/reference/ui-strings.md`.

2. **No botsplaining** - do not explain what is already obvious, do not narrate controls
   ("Click the button below..."), do not add helper subtitles under headings, and do not explain
   backend behavior (detectors, bitrates, copy vs re-encode) unless the user asks.

3. **Minimal, action-oriented copy** - labels name the action or the data; result states replace
   success dialogs; error copy gives the cause and one next step; raw technical output belongs in
   `Details`.

4. **Honest states** - a game without a detector says so; missing files are flagged; never show
   sample or fake detections as results.

5. **Console output is English** - warnings use the `[Warning]` prefix and errors use `ERR:`.
   Keep `OK:` for successful CLI runs.

6. **When adding a new UI string** - add it to `docs/reference/ui-strings.md` with its source
   location and context.

7. **No middle-dot punctuation** in UI copy. Separate data with commas.

The app UI is English-only. Do not add Thai or other localized UI strings.
