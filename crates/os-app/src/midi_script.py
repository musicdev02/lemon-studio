# Copyright (C) 2026 OpenAI
# SPDX-License-Identifier: GPL-3.0-or-later
# This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

"""Lemon Studio's controller callbacks for a selected MIDI input."""

import contextlib
import json
import sys
import traceback
from types import SimpleNamespace


class Daw:
    def __init__(self, has_output):
        self._commands = []
        self.has_output = has_output

    def _add(self, **command):
        if len(self._commands) >= 128:
            raise ValueError("A controller callback batch may return up to 128 commands")
        self._commands.append(command)

    def play(self):
        self._add(action="play")

    def stop(self):
        self._add(action="stop")

    def toggle_play(self):
        self._add(action="toggle_play")

    def send_cc(self, channel, number, value):
        self._add(action="send_cc", channel=channel, number=number, value=value)

    def send_note(self, channel, note, velocity, on=True):
        self._add(action="send_note", channel=channel, note=note, velocity=velocity, on=on)


def run(payload):
    console = Console()
    try:
        scope = {"__name__": "__main__", "__file__": payload["filename"]}
        daw = Daw(payload["has_output"])
        with contextlib.redirect_stdout(console), contextlib.redirect_stderr(console):
            exec(compile(payload["source"], payload["filename"], "exec"), scope)
            handler = scope.get("on_midi")
            if not callable(handler):
                raise TypeError("Define on_midi(event, daw)")
            for event in payload["events"]:
                handler(SimpleNamespace(**event), daw)
        return json.dumps({"commands": daw._commands, "output": console.output()}, allow_nan=False)
    except BaseException:
        return json.dumps({"error": traceback.format_exc(limit=3)[-2048:], "output": console.output()})


sys.stdout.buffer.write(run(json.load(sys.stdin.buffer)).encode("ascii"))
