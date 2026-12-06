# Copyright (C) 2026 OpenAI
# SPDX-License-Identifier: GPL-3.0-or-later
# This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

"""Lemon Studio's controller callbacks for a selected MIDI input."""

import contextlib
import json
import math
import sys
import traceback
from types import ModuleType, SimpleNamespace


class Daw:
    def __init__(self, has_output, playing, state, feedback_only):
        self._commands = []
        self.has_output = has_output
        self._playing = playing
        self._state = state
        self._feedback_only = feedback_only

    @property
    def state(self):
        return self._state

    def _add(self, **command):
        if self._feedback_only and command["action"] != "send_message":
            raise ValueError("OnRefresh supports feedback and script state only")
        if len(self._commands) >= 128:
            raise ValueError("A controller callback batch may return up to 128 commands")
        self._commands.append(command)

    def play(self):
        self._add(action="play")
        self._playing = True

    def stop(self):
        self._add(action="stop")
        self._playing = False

    def toggle_play(self):
        self._add(action="toggle_play")
        self._playing = not self._playing

    def send_message(self, midi_id, channel, data1, data2=0):
        self._add(action="send_message", midi_id=midi_id, channel=channel, data1=data1, data2=data2)

    def send_cc(self, channel, number, value):
        self.send_message(0xB0, channel, number, value)

    def send_note(self, channel, note, velocity, on=True):
        self.send_message(0x90 if on else 0x80, channel, note, velocity)


def install_public_modules(daw, input_name, transport_snapshot):
    transport = ModuleType("transport")
    transport.start = daw.play
    transport.stop = daw.stop
    transport.isPlaying = lambda: daw._playing

    song = transport_snapshot["song"]
    recording = transport_snapshot["recording"]
    metronome = transport_snapshot["metronome"]
    timelines = (transport_snapshot["pattern"], transport_snapshot["arrangement"])

    def toggle_mode():
        nonlocal song
        song = not song
        daw._add(action="transport_mode", song=song)

    def toggle_record():
        nonlocal recording
        recording = not recording
        daw._add(action="transport_record")

    def toggle_metronome():
        nonlocal metronome
        metronome = not metronome
        daw._add(action="transport_metronome")

    def song_length(mode):
        if mode != 2:
            raise ValueError("getSongLength supports absolute ticks (mode 2)")
        return timelines[song]["length"]

    def song_pos(mode=-1):
        timeline = timelines[song]
        if mode == 2:
            return timeline["position"]
        if mode != -1:
            raise ValueError("getSongPos supports normalized position (-1) or absolute ticks (2)")
        return min(1.0, timeline["position"] / timeline["length"]) if timeline["length"] else 0.0

    def seek(position, mode=-1):
        timeline = timelines[song]
        length = timeline["length"]
        if not length:
            raise ValueError("The current playback timeline is empty")
        if mode not in (-1, 2):
            raise ValueError("setSongPos supports normalized position (-1) or absolute ticks (2)")
        limit = 1 if mode == -1 else length
        if type(position) not in (int, float) or not 0 <= position <= limit or not math.isfinite(position):
            raise ValueError(f"Playback position must be finite and between 0 and {limit}")
        ticks = math.floor((position * length if mode == -1 else position) + 0.5)
        ticks = min(ticks, length - 1)
        daw._add(action="transport_position", song=song, ticks=ticks)
        timeline["position"] = ticks

    def global_transport(command, value, pme_flags=0, flags=0):
        if value == 0:
            return 0
        if command == 10:  # FPT_Play
            daw.toggle_play()
        elif command == 11:  # FPT_Stop
            daw.stop()
        elif command == 12:  # FPT_Record
            toggle_record()
        elif command == 15:  # FPT_Loop
            toggle_mode()
        elif command == 20:  # FPT_Undo
            daw._add(action="general_undo")
        elif command == 21:  # FPT_UndoUp
            daw._add(action="general_redo")
        elif command == 22:  # FPT_UndoJog
            daw._add(action="general_redo" if value > 0 else "general_undo")
        elif command == 110:  # FPT_Metronome
            toggle_metronome()
        elif command == 111:  # FPT_WaitForInput
            daw._add(action="transport_wait_for_input")
        elif command == 112:  # FPT_Overdub
            daw._add(action="transport_overdub")
        elif command == 113:  # FPT_LoopRecord
            daw._add(action="transport_loop_record")
        elif command == 114:  # FPT_StepEdit
            daw._add(action="transport_step_edit")
        elif command == 115:  # FPT_CountDown
            daw._add(action="transport_count_down")
        else:
            raise ValueError(f"globalTransport command {command!r} is not supported")
        return 1

    transport.isRecording = lambda: recording
    transport.record = toggle_record
    transport.getLoopMode = lambda: int(song)
    transport.setLoopMode = toggle_mode
    transport.getSongPos = song_pos
    transport.setSongPos = seek
    transport.getSongLength = song_length
    transport.globalTransport = global_transport

    def midi_out_msg(*values):
        if len(values) == 1:
            packed, = values
            if type(packed) is not int or not 0 <= packed <= 0xFFFFFF:
                raise ValueError("midiOutMsg requires a packed 24-bit integer")
            status, number, value = packed & 255, (packed >> 8) & 255, packed >> 16
            kind, channel = status & 0xF0, status & 15
        elif len(values) == 4:
            kind, channel, number, value = values
        else:
            raise TypeError("midiOutMsg expects one or four arguments")
        if any(type(v) is not int for v in (kind, channel, number, value)):
            raise TypeError("midiOutMsg expects integers")
        if not (0 <= channel <= 15 and 0 <= number <= 127 and 0 <= value <= 127):
            raise ValueError("midiOutMsg requires a channel from 0 to 15 and data from 0 to 127")
        daw.send_message(kind, channel + 1, number, value)

    device = ModuleType("device")
    device.isAssigned = lambda: daw.has_output
    device.getName = lambda: input_name
    device.midiOutMsg = midi_out_msg
    device.state = daw.state

    midi = ModuleType("midi")
    midi.MIDI_NOTEOFF = 0x80
    midi.MIDI_NOTEON = 0x90
    midi.MIDI_KEYAFTERTOUCH = 0xA0
    midi.MIDI_CONTROLCHANGE = 0xB0
    midi.MIDI_PROGRAMCHANGE = 0xC0
    midi.MIDI_CHANAFTERTOUCH = 0xD0
    midi.MIDI_PITCHBEND = 0xE0
    midi.PIM_None = 0
    midi.SONGLENGTH_ABSTICKS = 2
    # Refresh dirty flags
    midi.HW_Dirty_Mixer_Sel = 1
    midi.HW_Dirty_Mixer_Display = 2
    midi.HW_Dirty_Mixer_Controls = 4
    midi.HW_Dirty_RemoteLinks = 16
    midi.HW_Dirty_FocusedWindow = 16
    midi.HW_Dirty_Performance = 32
    midi.HW_Dirty_LEDs = 256
    midi.HW_Dirty_RemoteLinkValues = 512
    midi.HW_Dirty_ChannelRackGroup = 1024
    midi.HW_Dirty_Patterns = 2048
    midi.HW_Dirty_ChannelRack = 4096
    # Window IDs
    midi.widMixer = 0
    midi.widChannelRack = 1
    midi.widPlaylist = 2
    midi.widPianoRoll = 3
    midi.widBrowser = 4
    # globalTransport FPT constants
    midi.FPT_Play = 10
    midi.FPT_Stop = 11
    midi.FPT_Record = 12
    midi.FPT_Loop = 15
    midi.FPT_Undo = 20
    midi.FPT_UndoUp = 21
    midi.FPT_UndoJog = 22
    midi.FPT_Metronome = 110
    midi.FPT_WaitForInput = 111
    midi.FPT_Overdub = 112
    midi.FPT_LoopRecord = 113
    midi.FPT_StepEdit = 114
    midi.FPT_CountDown = 115
    # Mixer peak modes
    midi.PEAK_L = 0
    midi.PEAK_R = 1
    midi.PEAK_LR = 2
    midi.PEAK_LR_INV = 3
    sys.modules.update(transport=transport, device=device, midi=midi)


def install_mixer(daw, snapshot):
    mixer = ModuleType("mixer")
    tracks = snapshot["tracks"]
    selected = snapshot["selected"]

    def track(index):
        if type(index) is not int or str(index) not in tracks:
            raise ValueError(f"Mixer track {index!r} is outside the script snapshot")
        return tracks[str(index)]

    def select(index, flags=-1):
        nonlocal selected
        track(index)
        if flags not in (-1, 0, 1):
            raise ValueError("Mixer selection supports flags -1, 0 and 1")
        daw._add(action="mixer_select", track=index, scroll=flags != 0)
        selected = index

    def name(index, maxLen=-1):
        if type(maxLen) is not int or maxLen < -1:
            raise ValueError("Mixer name length must be -1 or a nonnegative integer")
        value = track(index)["name"]
        return value if maxLen == -1 else value[:maxLen]

    def volume(index, mode=0):
        if mode != 0:
            raise ValueError("Mixer volume supports normalized mode 0")
        return track(index)["volume"]

    def level(index, value, key, minimum, pickup):
        if pickup != 0:
            raise ValueError("Mixer script controls support pickup mode 0")
        if type(value) not in (int, float) or not minimum <= value <= 1 or not math.isfinite(value):
            raise ValueError(f"Mixer {key} must be finite and between {minimum} and 1")
        entry = track(index)
        daw._add(action="mixer_set", track=index, **{key: value})
        entry[key] = value

    def mute(index, value=-1):
        if value not in (-1, 0, 1):
            raise ValueError("Mixer mute supports -1 (toggle), 0 and 1")
        entry = track(index)
        muted = not entry["muted"] if value == -1 else bool(value)
        daw._add(action="mixer_set", track=index, muted=muted)
        entry["muted"] = muted

    def solo(index, value=-1, mode=0):
        if value not in (-1, 0, 1):
            raise ValueError("Mixer solo supports -1 (toggle), 0 and 1")
        entry = track(index)
        if value == -1 or bool(value) != entry["solo"]:
            daw._add(action="mixer_solo", track=index)
            entry["solo"] = not entry["solo"]

    def arm(index, value=-1):
        if value not in (-1, 0, 1):
            raise ValueError("Mixer arm supports -1 (toggle), 0 and 1")
        entry = track(index)
        armed = not entry["armed"] if value == -1 else bool(value)
        daw._add(action="mixer_arm", track=index, armed=armed)
        entry["armed"] = armed

    def peaks(index, mode):
        entry = track(index)
        if mode == 0:
            return entry["peak_l"]
        if mode == 1:
            return entry["peak_r"]
        if mode in (2, 3):
            return max(entry["peak_l"], entry["peak_r"])
        raise ValueError("getTrackPeaks supports modes 0 (L), 1 (R), 2 (LR), 3 (LR_INV)")

    mixer.trackCount = mixer.getTrackCount = lambda: len(tracks)
    mixer.trackNumber = lambda: selected
    mixer.setTrackNumber = select
    mixer.getTrackName = name
    mixer.getTrackVolume = volume
    mixer.setTrackVolume = lambda index, volume, pickupMode=0: level(index, volume, "volume", 0, pickupMode)
    mixer.getTrackPan = lambda index: track(index)["pan"]
    mixer.setTrackPan = lambda index, pan, pickupMode=0: level(index, pan, "pan", -1, pickupMode)
    mixer.isTrackMuted = lambda index: track(index)["muted"]
    mixer.muteTrack = mute
    mixer.isTrackSolo = lambda index: track(index)["solo"]
    mixer.soloTrack = solo
    mixer.isTrackArmed = lambda index: track(index)["armed"]
    mixer.armTrack = arm
    mixer.getTrackPeaks = peaks
    sys.modules["mixer"] = mixer


def install_channels(daw, snapshot):
    channels = ModuleType("channels")
    rows = snapshot["channels"]
    selected = snapshot["selected"]

    def row(index):
        if type(index) is not int or not 0 <= index < len(rows):
            raise ValueError(f"Channel {index!r} is outside the script snapshot")
        return rows[index]

    def selected_channel(canBeNone=False, offset=0, indexGlobal=False):
        if not rows:
            return -1 if canBeNone else 0
        return selected

    def select_one(index):
        nonlocal selected
        row(index)
        daw._add(action="channel_select", row=index, value=2)
        for i, entry in enumerate(rows):
            entry["selected"] = i == index
        selected = index

    def select_channel(index, value=-1):
        nonlocal selected
        if value not in (-1, 0, 1):
            raise ValueError("selectChannel supports -1 (toggle), 0 and 1")
        entry = row(index)
        daw._add(action="channel_select", row=index, value=value)
        entry["selected"] = not entry["selected"] if value == -1 else bool(value)
        if entry["selected"]:
            selected = index

    def set_name(index, name):
        if type(name) is not str:
            raise TypeError("Channel name must be a string")
        entry = row(index)
        daw._add(action="channel_set", row=index, name=name)
        entry["name"] = name

    def set_level(index, value, key, minimum, pickup):
        if pickup != 0:
            raise ValueError("Channel script controls support pickup mode 0")
        if type(value) not in (int, float) or not minimum <= value <= 1 or not math.isfinite(value):
            raise ValueError(f"Channel {key} must be finite and between {minimum} and 1")
        entry = row(index)
        daw._add(action="channel_set", row=index, **{key: value})
        entry[key] = value

    def mute(index, value=-1):
        if value not in (-1, 0, 1):
            raise ValueError("muteChannel supports -1 (toggle), 0 and 1")
        entry = row(index)
        muted = not entry["muted"] if value == -1 else bool(value)
        daw._add(action="channel_set", row=index, muted=muted)
        entry["muted"] = muted

    def solo(index, value=-1):
        if value not in (-1, 0, 1):
            raise ValueError("soloChannel supports -1 (toggle), 0 and 1")
        entry = row(index)
        if value == -1 or bool(value) != entry["solo"]:
            daw._add(action="channel_solo", row=index)
            entry["solo"] = not entry["solo"]

    def set_target_track(index, track_index):
        if type(track_index) is not int or track_index < 0:
            raise ValueError("Target mixer track must be a non-negative integer")
        entry = row(index)
        daw._add(action="channel_set", row=index, target_track=track_index)
        entry["target_track"] = track_index

    def get_grid_bit(index, position):
        entry = row(index)
        if type(position) is not int or not 0 <= position < len(entry["steps"]):
            raise ValueError(f"Step position {position!r} is outside 0..{len(entry['steps'])}")
        return int(entry["steps"][position])

    def set_grid_bit(index, position, value):
        entry = row(index)
        if type(position) is not int or not 0 <= position < len(entry["steps"]):
            raise ValueError(f"Step position {position!r} is outside 0..{len(entry['steps'])}")
        on = bool(value)
        daw._add(action="channel_grid_bit", row=index, step=position, on=on)
        entry["steps"][position] = on

    channels.channelCount = lambda globalCount=False: len(rows)
    channels.selectedChannel = selected_channel
    channels.selectOneChannel = select_one
    channels.selectChannel = select_channel
    channels.isChannelSelected = lambda index: row(index)["selected"]
    channels.getChannelName = lambda index: row(index)["name"]
    channels.setChannelName = set_name
    channels.getChannelColor = lambda index: row(index)["color"]
    channels.isChannelMuted = lambda index: row(index)["muted"]
    channels.muteChannel = mute
    channels.isChannelSolo = lambda index: row(index)["solo"]
    channels.soloChannel = solo
    channels.getChannelVolume = lambda index, mode=0: row(index)["volume"]
    channels.setChannelVolume = lambda index, volume, pickupMode=0: set_level(index, volume, "volume", 0, pickupMode)
    channels.getChannelPan = lambda index: row(index)["pan"]
    channels.setChannelPan = lambda index, pan, pickupMode=0: set_level(index, pan, "pan", -1, pickupMode)
    channels.getTargetFxTrack = lambda index: row(index)["target_track"]
    channels.setTargetFxTrack = set_target_track
    channels.getGridBit = get_grid_bit
    channels.setGridBit = set_grid_bit
    sys.modules["channels"] = channels


def install_patterns(daw, snapshot):
    patterns = ModuleType("patterns")
    current = snapshot["current"]
    default_steps = snapshot["default_steps"]
    pats = snapshot["patterns"]

    def jump(index):
        nonlocal current
        if type(index) is not int or not 1 <= index <= 999:
            raise ValueError("Pattern number must be an integer between 1 and 999")
        daw._add(action="pattern_jump", pattern=index)
        current = index

    def get_name(index):
        if type(index) is not int or not 1 <= index <= 999:
            raise ValueError("Pattern number must be an integer between 1 and 999")
        entry = pats.get(str(index))
        return entry["name"] if entry else f"Pattern {index}"

    def set_name(index, name):
        if type(index) is not int or str(index) not in pats:
            raise ValueError(f"Pattern {index!r} does not exist in the current project")
        if type(name) is not str:
            raise TypeError("Pattern name must be a string")
        daw._add(action="pattern_rename", pattern=index, name=name)
        pats[str(index)]["name"] = name

    def get_length(index):
        if type(index) is not int or not 1 <= index <= 999:
            raise ValueError("Pattern number must be an integer between 1 and 999")
        entry = pats.get(str(index))
        return entry["length"] if entry else default_steps

    def find_empty(flags=0):
        daw._add(action="pattern_find_empty", first=bool(flags == 0))

    patterns.patternNumber = lambda: current
    patterns.patternCount = lambda: len(pats)
    patterns.jumpToPattern = jump
    patterns.selectPattern = lambda index, value=-1: jump(index)
    patterns.getPatternName = get_name
    patterns.setPatternName = set_name
    patterns.getPatternLength = get_length
    patterns.findFirstNextEmptyPat = find_empty
    sys.modules["patterns"] = patterns


def install_ui_and_general(daw, snapshot):
    ui = ModuleType("ui")
    focused = snapshot["focused"]
    visible = list(snapshot["visible"])

    def check_wid(wid):
        if type(wid) is not int or not 0 <= wid <= 4:
            raise ValueError(f"Window ID {wid!r} is outside supported windows 0..4")

    def show_window(wid):
        nonlocal focused
        check_wid(wid)
        daw._add(action="ui_show", window=wid)
        visible[wid] = True
        focused = wid

    def hide_window(wid):
        check_wid(wid)
        daw._add(action="ui_hide", window=wid)
        visible[wid] = False

    def set_focused(wid):
        nonlocal focused
        check_wid(wid)
        daw._add(action="ui_focus", window=wid)
        visible[wid] = True
        focused = wid

    def get_focused(wid):
        check_wid(wid)
        return focused == wid

    def get_visible(wid):
        check_wid(wid)
        return visible[wid]

    def step(delta):
        if type(delta) is not int:
            raise TypeError("Navigation delta must be an integer")
        daw._add(action="ui_step", delta=delta)

    def set_hint(msg):
        if type(msg) is not str:
            raise TypeError("Hint message must be a string")
        daw._add(action="ui_hint", message=msg)

    ui.getFocused = get_focused
    ui.getVisible = get_visible
    ui.showWindow = show_window
    ui.hideWindow = hide_window
    ui.setFocused = set_focused
    ui.next = lambda: step(1)
    ui.previous = lambda: step(-1)
    ui.jog = step
    ui.moveJog = step
    ui.escape = lambda: daw._add(action="ui_escape")
    ui.setHintMsg = set_hint

    general = ModuleType("general")
    general.undo = lambda: daw._add(action="general_undo")
    general.undoUp = lambda: daw._add(action="general_undo")
    general.undoDown = lambda: daw._add(action="general_redo")
    sys.modules.update(ui=ui, general=general)


def make_event(fields):
    event = SimpleNamespace(**fields)
    event.handled = False
    event.midiId = event.midi_id
    event.midiChan = event.channel - 1
    event.status = event.midiId | event.midiChan
    event.number = event.data1
    event.value = event.data2
    event.note = event.number
    event.velocity = event.value
    event.controlNum = event.number
    event.controlVal = event.value
    event.progNum = event.data1 if event.kind == "program_change" else 0
    event.pressure = 0
    event.pitchBend = 0
    if event.kind == "channel_pressure":
        event.pressure = event.data1
        event.number, event.value = 0, event.pressure
    elif event.kind == "poly_pressure":
        event.pressure = event.data2
    elif event.kind == "pitch_bend":
        event.pitchBend = (event.data2 << 7) | event.data1
        event.number, event.value = 0, event.pitchBend
    return event


def check_state(value, depth=0):
    if depth > 12:
        raise ValueError("Controller state may contain up to 12 nested levels")
    if type(value) is list:
        for member in value:
            check_state(member, depth + 1)
    elif type(value) is dict:
        for key, member in value.items():
            if type(key) is not str:
                raise TypeError("Controller state requires string keys")
            check_state(member, depth + 1)
    elif type(value) not in (str, int, float, bool, type(None)):
        raise TypeError("Controller state values must be JSON values")


def run(payload):
    console = Console()
    try:
        scope = {"__name__": "__main__", "__file__": payload["filename"]}
        flags = payload["refresh"]
        daw = Daw(payload["has_output"], payload["playing"], payload["state"], bool(flags))
        install_public_modules(daw, payload["input_name"], payload["transport"])
        install_mixer(daw, payload["mixer"])
        install_channels(daw, payload["channels"])
        install_patterns(daw, payload["patterns"])
        install_ui_and_general(daw, payload["ui"])
        handled = []
        with contextlib.redirect_stdout(console), contextlib.redirect_stderr(console):
            exec(compile(payload["source"], payload["filename"], "exec"), scope)
            handler = scope.get("on_midi")
            public_handler = scope.get("OnMidiMsg")
            refresh = scope.get("OnRefresh")
            callbacks = {"midi": callable(handler) or callable(public_handler), "refresh": callable(refresh)}
            if not any(callbacks.values()):
                raise TypeError("Define on_midi(event, daw), OnMidiMsg(event) or OnRefresh(flags)")
            if payload["initial"] and "OnInit" in scope:
                scope["OnInit"]()
            if flags and callable(refresh):
                refresh(flags)
            for fields in payload["events"]:
                event = make_event(fields)
                if callable(handler):
                    handler(event, daw)
                elif callable(public_handler):
                    public_handler(event)
                handled.append(bool(event.handled))
        check_state(daw.state)
        state_json = json.dumps(daw.state, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
        if len(state_json.encode("utf-8")) > 4096:
            raise ValueError("Controller state must be at most 4096 bytes")
        return json.dumps({
            "commands": daw._commands, "handled": handled, "state": daw.state, "output": console.output(),
            "callbacks": callbacks,
        }, allow_nan=False)
    except BaseException:
        return json.dumps({"error": traceback.format_exc(limit=3)[-2048:], "output": console.output()})


sys.stdout.buffer.write(run(json.load(sys.stdin.buffer)).encode("ascii"))
