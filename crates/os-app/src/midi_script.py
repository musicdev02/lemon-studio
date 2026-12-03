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
    def __init__(self, has_output, playing):
        self._commands = []
        self.has_output = has_output
        self._playing = playing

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

    def send_cc(self, channel, number, value):
        self._add(action="send_cc", channel=channel, number=number, value=value)

    def send_note(self, channel, note, velocity, on=True):
        self._add(action="send_note", channel=channel, note=note, velocity=velocity, on=on)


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
        if kind == 0xB0:
            daw.send_cc(channel + 1, number, value)
        elif kind in (0x80, 0x90):
            daw.send_note(channel + 1, number, value, kind == 0x90)
        else:
            raise ValueError("midiOutMsg supports note-on, note-off and control change")

    device = ModuleType("device")
    device.isAssigned = lambda: daw.has_output
    device.getName = lambda: input_name
    device.midiOutMsg = midi_out_msg

    midi = ModuleType("midi")
    midi.MIDI_NOTEOFF = 0x80
    midi.MIDI_NOTEON = 0x90
    midi.MIDI_CONTROLCHANGE = 0xB0
    sys.modules.update(transport=transport, device=device, midi=midi)


def make_event(fields):
    event = SimpleNamespace(**fields)
    event.handled = False
    event.midiId = {"note_off": 0x80, "note_on": 0x90, "cc": 0xB0}[event.kind]
    event.midiChan = event.channel - 1
    event.status = event.midiId | event.midiChan
    event.data1 = event.number
    event.data2 = event.value
    event.note = event.number
    event.velocity = event.value
    event.controlNum = event.number
    event.controlVal = event.value
    return event


def run(payload):
    console = Console()
    try:
        scope = {"__name__": "__main__", "__file__": payload["filename"]}
        daw = Daw(payload["has_output"], payload["playing"])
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
        return json.dumps({"commands": daw._commands, "handled": handled, "output": console.output()}, allow_nan=False)
    except BaseException:
        return json.dumps({"error": traceback.format_exc(limit=3)[-2048:], "output": console.output()})


sys.stdout.buffer.write(run(json.load(sys.stdin.buffer)).encode("ascii"))
