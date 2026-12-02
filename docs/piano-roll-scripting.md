# Piano Roll scripts

Open the Piano Roll, choose **Tools > Run Python script…**, and select a UTF-8 `.py` or `.pyscript` file. Run scripts you trust. The script runs with your user account's permissions and can access your files.

Install Python 3 separately. Lemon Studio looks for `python3` on Linux and macOS or `python.exe` on Windows on the app's `PATH`. Release packages include the Piano Roll API adapter. The interpreter comes from your system.

The script receives a copy of the active pattern and channel's notes. Successful note changes apply in one Undo step. Editing the notes, changing the pattern or channel, or changing the timebase while the script runs discards its result. Script output and errors appear in Lemon Studio. The script file can be up to 1 MiB. The interpreter has five seconds, and the returned score can contain up to 32,768 notes.

The adapter provides a subset of the `flpianoroll` API. A script may edit the score at the top level or define `apply(form)`, called with `None`. Script dialogs, markers, and project-wide operations are outside this API. The interpreter uses isolated mode and the standard library.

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

This example moves selected notes one eighth note later and softens their attack.

```python
from flpianoroll import score

def apply(form):
    for i in range(score.noteCount):
        note = score.getNote(i)
        if note.selected:
            note.time += score.PPQ / 2
            note.velocity *= 0.85
    print("Shifted selected notes by an eighth note")
```
