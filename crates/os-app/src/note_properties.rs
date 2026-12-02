// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The piano roll's draft and numerical fields for editing a note or a selected group.

use os_model::Note;

use crate::app::State;
use crate::control::command::{Region, Taken};
use crate::piano::{self, Lane};

const MAX_TICK: u32 = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Position,
    Length,
    Key,
    Color,
    Level(Lane),
}

impl Field {
    pub const ALL: [Self; 11] = [Self::Position, Self::Length, Self::Key, Self::Color,
        Self::Level(Lane::Velocity), Self::Level(Lane::Release), Self::Level(Lane::Pan), Self::Level(Lane::FinePitch),
        Self::Level(Lane::Cutoff), Self::Level(Lane::Resonance), Self::Level(Lane::Repeat)];

    pub fn name(self) -> &'static str {
        match self {
            Self::Position => "Start (ticks)",
            Self::Length => "Length (ticks)",
            Self::Key => "Key number",
            Self::Color => "Color group",
            Self::Level(lane) => lane.name(),
        }
    }

    pub fn value(self, note: &Note) -> u32 {
        match self {
            Self::Position => note.position,
            Self::Length => note.length,
            Self::Key => u32::from(note.key),
            Self::Color => u32::from(note.colour()) + 1,
            Self::Level(lane) => u32::from(lane.get(note)),
        }
    }

    fn limits(self, note: &Note) -> (u32, u32) {
        match self {
            Self::Position => (0, MAX_TICK.saturating_sub(note.length.max(1))),
            Self::Length => (0, MAX_TICK.saturating_sub(note.position)),
            Self::Key => (0, piano::TOP_KEY as u32),
            Self::Color => (1, 16),
            Self::Level(lane) => (0, lane.max() as u32),
        }
    }

    fn set(self, note: &mut Note, text: &str) -> Result<(), String> {
        let (min, max) = self.limits(note);
        let value = text.parse::<u32>().ok().filter(|n| (min..=max).contains(n))
            .ok_or_else(|| format!("Enter a whole number from {min} to {max} for {}", self.name()))?;
        self.assign(note, value);
        Ok(())
    }

    fn assign(self, note: &mut Note, value: u32) {
        match self {
            Self::Position => note.position = value,
            Self::Length => note.length = value,
            Self::Key => note.key = value as u16,
            Self::Color => note.set_colour((value - 1) as u8),
            Self::Level(lane) => lane.set(note, value as u8),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    Slide,
    Portamento,
    Muted,
}

impl Flag {
    pub const ALL: [Self; 3] = [Self::Slide, Self::Portamento, Self::Muted];

    pub fn name(self) -> &'static str {
        match self {
            Self::Slide => "Slide",
            Self::Portamento => "Portamento",
            Self::Muted => "Muted",
        }
    }

    pub fn is_on(self, note: &Note) -> bool {
        match self {
            Self::Slide => note.slide(),
            Self::Portamento => note.porta(),
            Self::Muted => note.muted(),
        }
    }

    pub fn toggle(self, note: &mut Note) {
        self.set(note, !self.is_on(note));
    }

    fn set(self, note: &mut Note, on: bool) {
        match self {
            Self::Slide => note.set_slide(on),
            Self::Portamento => note.set_porta(on),
            Self::Muted => note.set_muted(on),
        }
    }
}

pub struct Draft {
    pattern: u16,
    original: Note,
    pub note: Note,
    targets: Vec<Note>,
    selection: piano::SelectionSnapshot,
    fields: Vec<Field>,
    flags: Vec<Flag>,
}

impl Draft {
    /// When the clicked note is selected, its properties are the starting point for editing the selected notes.
    pub fn open(s: &State, requested: Option<u32>) -> Option<Self> {
        let ch = piano::channel(s)?;
        let pattern = s.pattern();
        let notes = piano::notes(&s.session);
        let mut selection = s.piano.selection_snapshot(pattern, ch);
        selection.notes.retain(|&i| notes.get(i).is_some_and(|n| n.channel == ch));
        let at_id = |id| notes.iter().position(|n| n.id.0 == id && n.channel == ch);
        let last = || s.piano.last_controls.filter(|n| !n.id.is_none()).and_then(|n| at_id(n.id.0));
        let only = || {
            let mut own = notes.iter().enumerate().filter(|(_, n)| n.channel == ch);
            own.next().and_then(|(i, _)| own.next().is_none().then_some(i))
        };
        let index = match requested {
            Some(id) => at_id(id)?,
            None => selection.notes.first().copied().or_else(last).or_else(only)?,
        };
        if !selection.notes.contains(&index) || selection.notes.len() == 1 {
            selection = piano::SelectionSnapshot { notes: vec![index], filtered: false, range: None };
        }
        let original = notes[index];
        let targets = selection.notes.iter().map(|&i| notes[i]).collect();
        Some(Self { pattern, original, note: original, targets, selection, fields: Vec::new(), flags: Vec::new() })
    }

    pub fn count(&self) -> usize {
        self.targets.len()
    }

    pub fn allows(&self, field: Field) -> bool {
        self.count() == 1 || matches!(field, Field::Color | Field::Level(_))
    }

    pub fn mixed(&self, field: Field) -> bool {
        !self.fields.contains(&field) && self.targets.iter().any(|n| field.value(n) != field.value(&self.note))
    }

    pub fn mixed_flag(&self, flag: Flag) -> bool {
        !self.flags.contains(&flag) && self.targets.iter().any(|n| flag.is_on(n) != flag.is_on(&self.note))
    }

    pub fn toggle_flag(&mut self, flag: Flag) {
        let on = self.mixed_flag(flag) || !flag.is_on(&self.note);
        flag.set(&mut self.note, on);
        if !self.flags.contains(&flag) {
            self.flags.push(flag);
        }
    }

    pub fn reset(&mut self) {
        self.note = self.original;
        self.fields.clear();
        self.flags.clear();
    }

    fn edit(&mut self, field: Field, text: &str) -> Result<(), String> {
        if !self.allows(field) {
            return Err("Edit one note to change its time or pitch".into());
        }
        field.set(&mut self.note, text)?;
        if !self.fields.contains(&field) {
            self.fields.push(field);
        }
        Ok(())
    }

    pub fn apply(mut self, s: &mut State) -> &'static str {
        const STALE: &str = "A target note changed while Note properties was open";
        if self.pattern != s.pattern() || piano::channel(s) != Some(self.original.channel) {
            return STALE;
        }
        let by_id: std::collections::HashMap<_, _> = piano::notes(&s.session).iter().enumerate().map(|(i, n)| (n.id.0, (i, n))).collect();
        let mut edits = Vec::new();
        self.selection.notes.clear();
        for original in &self.targets {
            let Some(&(index, current)) = by_id.get(&original.id.0).filter(|(_, n)| *n == original) else { return STALE };
            let mut note = *current;
            for &field in &self.fields {
                field.assign(&mut note, field.value(&self.note));
            }
            for &flag in &self.flags {
                flag.set(&mut note, flag.is_on(&self.note));
            }
            if note != *current {
                edits.push((index, note));
            }
            self.selection.notes.push(index);
        }
        if edits.is_empty() {
            return "Note properties unchanged";
        }
        let step = "Piano roll note properties";
        let old_length = piano::pattern_length(&s.session, self.pattern);
        let timing_changed = self.note.position != self.original.position || self.note.length != self.original.length;
        let refit = timing_changed && s.session.project.arrangements.iter().flat_map(|a| a.clips.iter()).any(|clip| {
            clip.source == os_model::ClipSource::Pattern(self.pattern) && clip.window.is_none() && clip.length == old_length
        });
        let before = refit.then(|| Taken::of(&s.session, Region::Project)).flatten();
        if before.is_none() {
            piano::snapshot_as(&mut s.session, step);
        }
        let p = piano::pattern_mut(&mut s.session);
        for (index, note) in edits {
            p.notes[index] = note;
        }
        if let Some(before) = before {
            crate::playlist::refit_pattern_clips(&mut s.session, self.pattern, old_length);
            crate::control::record_edit(&mut s.session, step, before);
        }
        s.piano.restore_selection(self.pattern, self.note.channel, self.selection);
        s.piano.last_controls = Some(self.note);
        piano::finish_edit(s);
        s.session.dirty = true;
        "Updated note properties"
    }
}

pub fn field_text(s: &State, field: Field) -> String {
    s.piano_dlg.properties.as_ref().map(|p| field.value(&p.note).to_string()).unwrap_or_default()
}

pub fn field_edit(s: &mut State, field: Field, text: &str) {
    if let Some(p) = &mut s.piano_dlg.properties {
        if let Err(message) = p.edit(field, text) {
            s.message = Some(message);
        }
    }
}
