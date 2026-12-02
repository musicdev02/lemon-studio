# Copyright (C) 2026 OpenAI
# SPDX-License-Identifier: GPL-3.0-or-later
# This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

"""Lemon Studio's detached Piano Roll script API."""

import contextlib
import json
import sys
import traceback
import types


class Note:
    __slots__ = (
        "_id", "time", "length", "number", "velocity", "release", "pan",
        "pitchofs", "color", "fcut", "fres", "slide", "muted", "porta",
        "group", "repeats", "selected",
    )

    def __init__(self):
        self._id = None
        self.time = 0
        self.length = 0
        self.number = 60
        self.velocity = 100 / 128
        self.release = 0.5
        self.pan = 0.5
        self.pitchofs = 0
        self.color = 0
        self.fcut = 128 / 255
        self.fres = 128 / 255
        self.slide = False
        self.muted = False
        self.porta = False
        self.group = 0
        self.repeats = 0
        self.selected = False

    @classmethod
    def _from_wire(cls, fields):
        note = cls()
        for key in cls.__slots__:
            setattr(note, key, fields[key])
        return note

    def _to_wire(self):
        return {key: getattr(self, key) for key in Note.__slots__}

    def clone(self):
        note = Note._from_wire(self._to_wire())
        note._id = None
        return note


class Score:
    def __init__(self, ppq, notes):
        self._ppq = ppq
        self._notes = [Note._from_wire(note) for note in notes]

    @property
    def PPQ(self):
        return self._ppq

    @property
    def noteCount(self):
        return len(self._notes)

    def getNote(self, index):
        return self._notes[index]

    def addNote(self, note):
        if not isinstance(note, Note):
            raise TypeError("score.addNote expects a Note")
        if len(self._notes) >= 32768:
            raise ValueError("A script may return at most 32768 notes")
        self._notes.append(note.clone())

    def deleteNote(self, index):
        del self._notes[index]

    def clearNotes(self, all=False):
        self._notes = [] if all else [note for note in self._notes if not note.selected]


class Console:
    def __init__(self):
        self.text = ""
        self.truncated = False

    def write(self, text):
        available = 2048 - len(self.text)
        self.text += text[:available]
        self.truncated |= len(text) > available
        return len(text)

    def flush(self):
        pass

    def output(self):
        return self.text + ("\n[Output truncated]" if self.truncated else "")


def run(payload):
    api = types.ModuleType("flpianoroll")
    api.Note = Note
    api.score = Score(payload["ppq"], payload["notes"])
    sys.modules[api.__name__] = api
    console = Console()
    try:
        scope = {"__name__": "__main__", "__file__": payload["filename"]}
        with contextlib.redirect_stdout(console), contextlib.redirect_stderr(console):
            exec(compile(payload["source"], payload["filename"], "exec"), scope)
            if "createDialog" in scope:
                raise ValueError("This script requests a dialog. Piano Roll script dialogs are unavailable.")
            if "apply" in scope:
                scope["apply"](None)
        notes = [note._to_wire() for note in api.score._notes]
        return json.dumps({"notes": notes, "output": console.output()}, allow_nan=False)
    except BaseException:
        return json.dumps({"error": traceback.format_exc(limit=3)[-2048:], "output": console.output()})


sys.stdout.buffer.write(run(json.load(sys.stdin.buffer)).encode("ascii"))
