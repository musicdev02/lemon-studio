// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The piano roll's draft and numerical fields for editing one note.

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
        match self {
            Self::Position => note.position = value,
            Self::Length => note.length = value,
            Self::Key => note.key = value as u16,
            Self::Color => note.set_colour((value - 1) as u8),
            Self::Level(lane) => lane.set(note, value as u8),
        }
        Ok(())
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
        let on = !self.is_on(note);
        match self {
            Self::Slide => note.set_slide(on),
            Self::Portamento => note.set_porta(on),
            Self::Muted => note.set_muted(on),
        }
    }
}

pub struct Draft {
    pattern: u16,
    index: usize,
    pub original: Note,
    pub note: Note,
}

impl Draft {
    /// Use an explicit hit, the single selected note, the last touched note, or the channel's only note.
    pub fn open(s: &State, index: Option<usize>) -> Option<Self> {
        let ch = piano::channel(s)?;
        let pattern = s.pattern();
        let notes = piano::notes(&s.session);
        let selection = s.piano.selection(pattern, Some(ch));
        let selected = match selection.as_slice() { [i] => Some(*i), _ => None };
        let last = || s.piano.last_controls.and_then(|n| notes.iter().position(|m| m == &n));
        let only = || {
            let mut own = notes.iter().enumerate().filter(|(_, n)| n.channel == ch);
            own.next().and_then(|(i, _)| own.next().is_none().then_some(i))
        };
        let index = index.or(selected).or_else(last).or_else(only)?;
        Self::at(notes, pattern, ch, index)
    }

    fn at(notes: &[Note], pattern: u16, channel: u16, index: usize) -> Option<Self> {
        let note = *notes.get(index)?;
        (note.channel == channel).then_some(Self { pattern, index, original: note, note })
    }

    pub fn apply(self, s: &mut State) -> &'static str {
        if self.pattern != s.pattern() || piano::channel(s) != Some(self.original.channel)
            || piano::notes(&s.session).get(self.index) != Some(&self.original)
        {
            return "The note changed while Note properties was open";
        }
        if self.note == self.original {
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
        piano::pattern_mut(&mut s.session).notes[self.index] = self.note;
        if let Some(before) = before {
            crate::playlist::refit_pattern_clips(&mut s.session, self.pattern, old_length);
            crate::control::record_edit(&mut s.session, step, before);
        }
        s.piano.select(self.pattern, self.note.channel, vec![self.index]);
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
        if let Err(message) = field.set(&mut p.note, text) {
            s.message = Some(message);
        }
    }
}
