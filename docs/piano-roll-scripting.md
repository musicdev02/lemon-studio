# Piano Roll scripts

Open the Piano Roll, choose **Tools > Run Python script…**, and select a UTF-8 `.py` or `.pyscript` file. Run scripts you trust. The script runs with your user account's permissions and can access your files.

Install Python 3 separately. Lemon Studio looks for `python3` on Linux and macOS or `python.exe` on Windows on the app's `PATH`. Release packages include the Piano Roll API adapter. The interpreter comes from your system.

The script receives a copy of the active channel's notes and the active pattern's markers. Successful changes apply together in one Undo step. Editing the notes or markers, changing the pattern or channel, or changing the timebase while the script runs discards its result. Script output and errors appear in Lemon Studio. The script file can be up to 1 MiB. The interpreter has five seconds, and the returned score can contain up to 32,768 notes and 4,096 markers.

The adapter provides a subset of the `flpianoroll` API. A script may edit the score at the top level or define `apply(form)`. The app passes `None` when the script has no parameters. The API operates on one pattern. Arrangement markers and project-wide operations are outside its scope. The interpreter uses isolated mode and the standard library.

| API | Meaning |
| --- | --- |
| `score.PPQ`, `score.noteCount` | Ticks per quarter and number of notes |
| `score.getNote(i)`, `score.deleteNote(i)` | Read or remove a note at a zero-based index |
| `score.addNote(note)` | Add a copy with a new identity |
| `score.clearNotes(all=False)` | Remove selected notes by default, or all notes on this channel with `True` |
| `Note()`, `note.clone()` | Create a note or an independent copy |
| `note.time`, `note.length`, `note.number` | Nonnegative ticks and a pitch from 0 to 131. Fractional ticks round to whole ticks. Length 0 is a sequencer step. |
| `note.velocity`, `note.release`, `note.pan`, `note.fcut`, `note.fres` | Values from 0 to 1. Pan centers at 0.5. |
| `note.pitchofs`, `note.color`, `note.group`, `note.repeats` | Pitch offset from −120 to 120, color 0–15, selection group 0–65,535, and repeat index 0–14 |
| `note.selected`, `note.muted`, `note.slide`, `note.porta` | Boolean properties |

`score.tsnum` and `score.tsden` expose the read-only project time signature. Read pattern markers through `score.markerCount` and `score.getMarker(index)`. Use `addMarker(marker)`, `deleteMarker(index)`, `clearMarkers(all=False)`, or `clear(all=False)` to edit the snapshot. `clear` acts on notes and markers together. Clearing with the default argument uses the script's selection. Pattern markers begin unselected.

`Marker()` creates a plain marker. Set `time` in ticks and `name` in text. Set `mode = 8` for a time signature, then set `tsnum` from 1 to 16 and `tsden` to 2, 4, 8, or 16. For existing marker kinds such as key guides, scripts may read their scale properties and edit their time or name. The adapter supports creating plain and time-signature markers. If a meter change adjusts the pattern's natural length, whole clips using that length follow it, while trimmed clips retain their ranges.

To prompt for parameters, define `createDialog()` and return a `ScriptDialog(title, description)`. The dialog supports eight parameters and recognizes both initial uppercase and lowercase method names. **Preview** auditions note changes for the current values. Marker changes appear on **Apply**. Changing a value or closing the dialog restores the original notes. **Apply** commits the result, and **Cancel** closes the dialog.

| ScriptDialog method | Control |
| --- | --- |
| `AddInputKnob(name, value, min, max)` | Decimal number |
| `AddInputKnobInt(name, value, min, max)` | Whole number |
| `AddInputCheckbox(name, value)` | On or off |
| `AddInputCombo(name, choices, value=0)` | Choice. Set the default by label or index. The script reads a zero-based index. |
| `AddInput(name, value)` | Scalar or checkbox selected from the value's type |
| `GetInputValue(name)` | Read the current value |
| `SetText(text)` | Change the description |

This example moves selected notes later and lets the user set the timing.

```python
from flpianoroll import ScriptDialog, score

def createDialog():
    form = ScriptDialog("Delay selected notes", "Set the delay in ticks")
    form.addInputKnobInt("Delay", score.PPQ // 2, 0, score.PPQ)
    return form

def apply(form):
    for i in range(score.noteCount):
        note = score.getNote(i)
        if note.selected:
            note.time += form.getInputValue("Delay")
    print("Shifted selected notes")
```
