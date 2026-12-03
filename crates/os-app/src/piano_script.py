# Copyright (C) 2026 OpenAI
# SPDX-License-Identifier: GPL-3.0-or-later
# This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

"""Lemon Studio's detached Piano Roll script API."""

import contextlib
import json
import math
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


class Marker:
    __slots__ = ("_slot", "time", "name", "mode", "tsnum", "tsden", "scale_root", "scale_helper", "selected")

    def __init__(self):
        self._slot = None
        self.time = 0
        self.name = ""
        self.mode = 0
        self.tsnum = 4
        self.tsden = 4
        self.scale_root = 0
        self.scale_helper = ""
        self.selected = False

    @classmethod
    def _from_wire(cls, fields):
        marker = cls()
        for key in cls.__slots__:
            setattr(marker, key, fields[key])
        return marker

    def _to_wire(self):
        return {key: getattr(self, key) for key in Marker.__slots__}

    def clone(self):
        marker = Marker._from_wire(self._to_wire())
        marker._slot = None
        return marker


class Score:
    def __init__(self, ppq, tsnum, tsden, score):
        self._ppq = ppq
        self._tsnum = tsnum
        self._tsden = tsden
        self._notes = [Note._from_wire(note) for note in score["notes"]]
        self._markers = [Marker._from_wire(marker) for marker in score["markers"]]

    @property
    def PPQ(self):
        return self._ppq

    @property
    def tsnum(self):
        return self._tsnum

    @property
    def tsden(self):
        return self._tsden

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

    @property
    def markerCount(self):
        return len(self._markers)

    def getMarker(self, index):
        return self._markers[index]

    def addMarker(self, marker):
        if not isinstance(marker, Marker):
            raise TypeError("score.addMarker expects a Marker")
        if len(self._markers) >= 4096:
            raise ValueError("A script may return at most 4096 markers")
        self._markers.append(marker.clone())

    def deleteMarker(self, index):
        del self._markers[index]

    def clearMarkers(self, all=False):
        self._markers = [] if all else [marker for marker in self._markers if not marker.selected]

    def clear(self, all=False):
        self.clearNotes(all)
        self.clearMarkers(all)


class ScriptDialog:
    def __init__(self, Title, Description=""):
        self.title = str(Title)
        self.description = str(Description)
        self._fields = {}

    def _add(self, name, kind, value, **settings):
        if not isinstance(name, str) or not name or name in self._fields:
            raise ValueError("Parameter names must be nonempty and unique")
        if len(self._fields) >= 8:
            raise ValueError("A script dialog supports up to 8 parameters")
        self._fields[name] = dict(name=name, kind=kind, value=value, **settings)

    def AddInputKnob(self, aName, Value, Min, Max):
        value, minimum, maximum = map(float, (Value, Min, Max))
        if not all(math.isfinite(n) and abs(n) <= 1000000000 for n in (value, minimum, maximum)):
            raise ValueError("Parameter bounds must be finite and within ±1,000,000,000")
        if not minimum <= value <= maximum:
            raise ValueError("Default value is outside the parameter's bounds")
        self._add(aName, "scalar", value, minimum=minimum, maximum=maximum, integer=False)

    def AddInputKnobInt(self, aName, Value, Min, Max):
        self.AddInputKnob(aName, int(Value), int(Min), int(Max))
        self._fields[aName]["integer"] = True

    def AddInputCheckbox(self, aName, Value):
        self._add(aName, "check", bool(Value))

    def AddInputCombo(self, aName, ValueList, Value=0):
        choices = list(ValueList)
        if not 1 <= len(choices) <= 64 or not all(isinstance(c, str) for c in choices):
            raise ValueError("Choice parameters need 1 to 64 labels")
        value = choices.index(Value) if isinstance(Value, str) else int(Value)
        if not 0 <= value < len(choices):
            raise ValueError("Default choice is out of range")
        self._add(aName, "choice", value, choices=choices)

    def AddInput(self, aName, Value):
        if isinstance(Value, bool):
            self.AddInputCheckbox(aName, Value)
        elif isinstance(Value, int):
            self.AddInputKnobInt(aName, Value, -1000000, 1000000)
        elif isinstance(Value, float):
            self.AddInputKnob(aName, Value, -1000000, 1000000)
        else:
            raise ValueError("AddInput supports numbers and checkboxes")

    def GetInputValue(self, aName):
        field = self._fields[aName]
        value = field["value"]
        return int(value) if field.get("integer") else value

    def SetText(self, text):
        self.description = str(text)

    def _schema(self):
        return {"title": self.title, "description": self.description, "fields": list(self._fields.values())}

    def _set_values(self, values):
        if set(values) != set(self._fields):
            raise ValueError("The parameter names changed between script runs")
        for name, value in values.items():
            field = self._fields[name]
            kind = field["kind"]
            if kind == "scalar":
                valid = type(value) in (int, float) and field["minimum"] <= value <= field["maximum"]
            elif kind == "choice":
                valid = type(value) is int and 0 <= value < len(field["choices"])
            else:
                valid = type(value) is bool
            if not valid:
                raise ValueError(f"Parameter {name!r} is outside the declared range")
            field["value"] = value

    addInput = AddInput
    addInputKnob = AddInputKnob
    addInputKnobInt = AddInputKnobInt
    addInputCheckbox = AddInputCheckbox
    addInputCombo = AddInputCombo
    getInputValue = GetInputValue
    setText = SetText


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
    api.Marker = Marker
    api.ScriptDialog = ScriptDialog
    api.score = Score(payload["ppq"], payload["tsnum"], payload["tsden"], payload["score"])
    sys.modules[api.__name__] = api
    console = Console()
    try:
        scope = {"__name__": "__main__", "__file__": payload["filename"]}
        with contextlib.redirect_stdout(console), contextlib.redirect_stderr(console):
            exec(compile(payload["source"], payload["filename"], "exec"), scope)
            form = scope["createDialog"]() if "createDialog" in scope else None
            if form is not None and not isinstance(form, ScriptDialog):
                raise TypeError("createDialog must return a ScriptDialog")
            values = payload.get("values")
            if form is not None and values is None:
                return json.dumps({"dialog": form._schema(), "output": console.output()}, allow_nan=False)
            if values is not None:
                if form is None:
                    raise ValueError("The script no longer declares a dialog")
                form._set_values(values)
            if "apply" in scope:
                scope["apply"](form)
        notes = [note._to_wire() for note in api.score._notes]
        markers = [marker._to_wire() for marker in api.score._markers]
        return json.dumps({"score": {"notes": notes, "markers": markers}, "output": console.output()}, allow_nan=False)
    except BaseException:
        return json.dumps({"error": traceback.format_exc(limit=3)[-2048:], "output": console.output()})


sys.stdout.buffer.write(run(json.load(sys.stdin.buffer)).encode("ascii"))
