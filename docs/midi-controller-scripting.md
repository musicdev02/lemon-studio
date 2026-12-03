# MIDI controller scripts

Open **Options > MIDI settings** and select an enabled input. Select the output that receives your controller's lights or other feedback. Enable MIDI remote control in **Options** for incoming events and MIDI output for feedback. In the **Controller script** section, choose **Load trusted script…** and open a UTF-8 Python file. By default, the selected input keeps playing notes and driving existing MIDI links.

Run only scripts you trust. Python has the permissions of your user account, including access to local files. Lemon Studio looks for `python3` on PATH on Linux and macOS and `python.exe` on Windows. The app runs the interpreter in isolated mode. In **Controller script**, choose **Disable script** to stop the script and discard queued commands. Replacing the project or losing the active input also disables the script. Script registration lasts for the current session and is never reopened from a project or from settings. Python diagnostics appear in **View > Script output**.

A script implements `on_midi(event, daw)`. Lemon Studio calls it for channel voice messages from the selected input. Each event has `channel` (1–16) and the following `kind`, `number` and `value` fields.

| Event kind | Number | Value |
| --- | --- | --- |
| `note_on`, `note_off` | Note number | Velocity |
| `cc` | Controller number | Controller value |
| `poly_pressure` | Note number | Pressure |
| `channel_pressure` | 0 | Pressure |
| `program_change` | Program number from 0 to 127 | 0 |
| `pitch_bend` | 0 | 14-bit bend from 0 to 16383, centred at 8192 |

Here is a Play button on channel 1, CC 20, with an LED that responds to the same CC on the selected output.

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
| `daw.send_message(midi_id, channel, data1, data2=0)` | Send a channel voice message using a command byte from 0x80 through 0xE0 in steps of 0x10. Program change and channel pressure send one data byte. |

Lemon Studio keeps one active script. It delivers up to 64 queued events per batch and accepts up to 128 commands in response. Each batch runs in a fresh process with a two-second execution limit. Python globals reset between batches. Use the `daw.state` dictionary to keep a mode or other state across batches. FL-style scripts can use the same dictionary as `device.state`. It accepts JSON values with string keys, up to 4 KiB and 12 nested levels. State lasts until the script is disabled or the project is replaced. Invalid commands and Python failures discard the batch and disable its script. This API covers short MIDI messages, transport control and direct feedback. SysEx, automatic script discovery, and state saved to a project are outside its scope.

For example, a program change can choose what CC 20 does on its next press.

```python
def on_midi(event, daw):
    if event.kind == "program_change":
        daw.state["mode"] = event.number
    elif event.kind == "cc" and event.number == 20 and event.value > 0:
        if daw.state.get("mode", 0) == 42:
            daw.stop()
        else:
            daw.play()
```

## FL-style callbacks

A script can define `OnMidiMsg(event)` in place of `on_midi(event, daw)`. An optional `OnInit()` runs once when the script is enabled. The callback receives the channel voice events listed above. The event exposes `status` (the full MIDI status byte), `midiId` (its command nibble), `midiChan` (0–15), `data1`, `data2`, `note`, `velocity`, `controlNum`, `controlVal`, `progNum` (program change), `pressure` (channel or key pressure), `pitchBend` (0–16383), `port` (the configured input port or −1), `timestamp` (milliseconds since the script was enabled), and `handled` (initially false). Event field assignments apply to the Python object only.

Enable **Consume handled CCs** under **Controller script** to stop CCs marked `event.handled = True` from reaching existing links and instrument controls. This option is off when you load a script. Unhandled CCs follow normal MIDI handling after the callback returns. Notes, hold pedals, channel-mode messages, pitch bend, program change, pressure, and events on other inputs keep their usual immediate behavior. Disabling the script or a callback error releases CCs waiting for the script back to normal handling. Opening another project discards the previous project's callbacks and queued input.

| Public module call | Supported behavior |
| --- | --- |
| `transport.start()`, `transport.stop()` | Start or resume, and stop or rewind |
| `transport.isPlaying()` | Playback state sampled at batch start, updated by transport calls in that batch |
| `device.isAssigned()` | Whether a selected feedback output is listed and MIDI output is enabled |
| `device.getName()` | Selected input device name |
| `device.midiOutMsg(message)` | Send a packed short message where the status occupies bits 0–7 and the two data bytes follow |
| `device.midiOutMsg(midiId, channel, data1, data2)` | Send a short message using a channel from 0 to 15 and data from 0 to 127 |
| `midi.MIDI_NOTEOFF`, `midi.MIDI_NOTEON`, `midi.MIDI_CONTROLCHANGE` | Notes and control change constants |
| `midi.MIDI_KEYAFTERTOUCH`, `midi.MIDI_CHANAFTERTOUCH`, `midi.MIDI_PROGRAMCHANGE`, `midi.MIDI_PITCHBEND` | Key pressure, channel pressure, program change, and pitch bend constants |

```python
import device
import midi
import transport

def OnMidiMsg(event):
    if event.midiId == midi.MIDI_CONTROLCHANGE and event.data1 == 20:
        event.handled = True
        if event.data2:
            transport.start()
        if device.isAssigned():
            device.midiOutMsg(midi.MIDI_CONTROLCHANGE, event.midiChan, 20, event.data2)
```

### Refreshing controller lights

Define `OnRefresh(flags)` to update hardware after a change in Lemon Studio. A script can use this callback alone or alongside its MIDI input callback. Lemon Studio sends all supported flags on activation and when the selected feedback output becomes available. Changes are combined for 50 milliseconds, and each refresh reads the latest mixer and transport snapshot available when its worker starts. A refresh waits for any active MIDI callback batch.

| Flag | Change |
| --- | --- |
| `midi.HW_Dirty_Mixer_Sel` (1) | Selected mixer track |
| `midi.HW_Dirty_Mixer_Controls` (4) | Visible mixer tracks or their fader, pan, or mute |
| `midi.HW_Dirty_LEDs` (256) | PAT/SONG mode or the transport playing, paused, or stopped |

```python
import device
import midi
import mixer

def OnRefresh(flags):
    if device.isAssigned() and flags & midi.HW_Dirty_Mixer_Controls:
        device.midiOutMsg(midi.MIDI_CONTROLCHANGE, 0, 41, 127 if mixer.isTrackMuted(2) else 0)
```

Refresh callbacks can read state, send feedback, print diagnostics, and update script-local JSON. Keep mixer and transport edits in the MIDI input callback. Those scripted edits do not schedule another refresh. Regular app and MIDI-link changes still do. The moving playhead and audio meters do not schedule refreshes.

### Transport navigation

The transport module also reads and moves the song-position slider. Its range ends at the current pattern's end in PAT mode or at the last clip's end in SONG mode.

| Call | Supported behavior |
| --- | --- |
| `transport.getLoopMode()`, `transport.setLoopMode()` | Read or toggle PAT (0) and SONG (1), as the toolbar switch does |
| `transport.getSongPos(mode=-1)` | Read position within the current mode. Use default mode `-1` for 0–1, or `midi.SONGLENGTH_ABSTICKS` (2) for project ticks. |
| `transport.setSongPos(position, mode=-1)` | Move to a finite normalized position or project tick. The end maps to the final playable tick. |
| `transport.getSongLength(midi.SONGLENGTH_ABSTICKS)` | Read the full slider length in project ticks. An empty arrangement has length 0. |

The read snapshot uses the playback cursor when the current mode is playing, and the stored position otherwise. Reads in a batch see earlier script seeks and mode switches. The app applies seeks and mode changes through its regular transport controls, including song-jump quantization when enabled. An empty timeline cannot seek. A mode, timebase, target timeline, range, or stored position that changed while a requested seek was queued causes the batch to be rejected. The supported time units are normalized position and absolute ticks.

### Mixer controls

Import `mixer` to read or change the visible mixer tracks. Track 0 is Master, and the hidden Current utility track is outside this snapshot.

| Call | Supported behavior |
| --- | --- |
| `mixer.trackNumber()` | Read the selected track |
| `mixer.setTrackNumber(index, flags=-1)` | Select one track. Flags `-1` and `1` reveal the track when the mixer is visible. Use `0` to keep the current scroll position. |
| `mixer.trackCount()`, `mixer.getTrackCount()` | Count the visible tracks, including Master |
| `mixer.getTrackName(index, maxLen=-1)` | Read the mixer label, limited to 256 characters in the snapshot. Pass a nonnegative length to shorten it further. |
| `mixer.getTrackVolume(index, mode=0)`, `mixer.setTrackVolume(index, volume, pickupMode=0)` | Read or set a normalized fader from 0 to 1. Mode 0 and pickup mode 0 are supported. |
| `mixer.getTrackPan(index)`, `mixer.setTrackPan(index, pan, pickupMode=0)` | Read or set pan from −1 to 1 with pickup mode 0 |
| `mixer.isTrackMuted(index)`, `mixer.muteTrack(index, value=-1)` | Read mute, toggle mute with `-1`, set mute with `1`, or unmute with `0` |

The script reads the mixer at the start of each callback batch and sees its own edits in subsequent reads within that batch. Lemon Studio applies valid level and mute edits through the mixer as one Undo step. A newer change to a control the script writes, or a moved or missing target, rejects the batch. Mixer selection uses the regular selection control. Saved projects retain the resulting mix, with script activation and state kept in the current session.

The compatibility subset uses the same batch process as the Lemon callback. Globals reset between batches, and extra FL modules, callbacks and messages remain unsupported. [FL Studio MIDI scripting reference](https://www.image-line.com/fl-studio-learning/fl-studio-online-manual/html/midi_scripting.htm)
