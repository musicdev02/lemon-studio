# MIDI controller scripts

Open **Options > MIDI settings** and select an enabled input. Select the output that receives your controller's lights or other feedback. Enable MIDI remote control in **Options** for incoming events and MIDI output for feedback. In the **Controller script** section, choose **Load trusted script…** and open a UTF-8 Python file. The selected input keeps playing notes and driving existing MIDI links.

Run only scripts you trust. Python has the permissions of your user account, including access to local files. Lemon Studio looks for `python3` on PATH on Linux and macOS and `python.exe` on Windows. The app runs the interpreter in isolated mode. In **Controller script**, choose **Disable script** to stop the script and discard queued commands. Replacing the project or losing the active input also disables the script. Script registration lasts for the current session and is never reopened from a project or from settings. Python diagnostics appear in **View > Script output**.

A script implements `on_midi(event, daw)`. Lemon Studio calls it for note-on, note-off and control change messages from the selected input. Each event has `kind` (`note_on`, `note_off`, or `cc`), `channel` (1–16), `number` (note or controller number, 0–127) and `value` (velocity or CC value, 0–127). Here is a Play button on channel 1, CC 20, with an LED that responds to the same CC on the selected output.

```python
def on_midi(event, daw):
    if event.kind == "cc" and event.channel == 1 and event.number == 20:
        if event.value > 0:
            daw.play()
        if daw.has_output:
            daw.send_cc(1, 20, event.value)
```

| Call | Result |
| --- | --- |
| `daw.play()` | Play or resume |
| `daw.stop()` | Stop and rewind to the start position |
| `daw.toggle_play()` | Use the transport Play button, which pauses active playback |
| `daw.has_output` | A selected feedback output is listed and MIDI output is enabled |
| `daw.send_cc(channel, number, value)` | Send a MIDI control change |
| `daw.send_note(channel, note, velocity, on=True)` | Send a MIDI note-on, or note-off when `on` is false |

Lemon Studio keeps one active script. It delivers up to 64 queued events per batch and accepts up to 128 commands in response. Each batch runs in a fresh process with a two-second execution limit. Keep any in-memory Python state local to a batch. Invalid commands and Python failures discard the batch and disable its script. This API covers short MIDI messages, transport control and direct feedback. Vendor-specific Python modules, SysEx, automatic script discovery, and persistent controller state are outside this API.
