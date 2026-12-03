# Copyright (C) 2026 OpenAI
# SPDX-License-Identifier: GPL-3.0-or-later
# This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

"""Lemon Studio's controller callbacks for a selected MIDI input."""

import contextlib
import json
import sys
import traceback
from types import ModuleType, SimpleNamespace


class Daw:
    def __init__(self, has_output, playing, state):
        self._commands = []
        self.has_output = has_output
        self._playing = playing
        self._state = state

    @property
    def state(self):
        return self._state

    def _add(self, **command):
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


def install_public_modules(daw, input_name):
    transport = ModuleType("transport")
    transport.start = daw.play
    transport.stop = daw.stop
    transport.isPlaying = lambda: daw._playing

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
    sys.modules.update(transport=transport, device=device, midi=midi)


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
        daw = Daw(payload["has_output"], payload["playing"], payload["state"])
        install_public_modules(daw, payload["input_name"])
        handled = []
        with contextlib.redirect_stdout(console), contextlib.redirect_stderr(console):
            exec(compile(payload["source"], payload["filename"], "exec"), scope)
            handler = scope.get("on_midi")
            public_handler = scope.get("OnMidiMsg")
            if not callable(handler) and not callable(public_handler):
                raise TypeError("Define on_midi(event, daw) or OnMidiMsg(event)")
            if payload["initial"] and "OnInit" in scope:
                scope["OnInit"]()
            for fields in payload["events"]:
                event = make_event(fields)
                if callable(handler):
                    handler(event, daw)
                else:
                    public_handler(event)
                handled.append(bool(event.handled))
        check_state(daw.state)
        state_json = json.dumps(daw.state, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
        if len(state_json.encode("utf-8")) > 4096:
            raise ValueError("Controller state must be at most 4096 bytes")
        return json.dumps({
            "commands": daw._commands, "handled": handled, "state": daw.state, "output": console.output(),
        }, allow_nan=False)
    except BaseException:
        return json.dumps({"error": traceback.format_exc(limit=3)[-2048:], "output": console.output()})


sys.stdout.buffer.write(run(json.load(sys.stdin.buffer)).encode("ascii"))
