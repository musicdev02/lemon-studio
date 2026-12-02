// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Note gating and seeded phrase generation for the piano roll.

use os_model::Note;

use crate::app::State;
use crate::{chords, piano};

#[derive(Clone, Copy)]
pub struct Articulation {
    pub gate: u8,
    pub to_onset: bool,
}

impl Default for Articulation {
    fn default() -> Self {
        Self { gate: 75, to_onset: false }
    }
}

impl Articulation {
    /// Change lengths while leaving onsets, pitch and performance controls intact. A chord shares one next onset.
    pub fn apply(self, notes: Vec<Note>, onsets: &[u32], step: u32) -> Vec<Note> {
        notes.into_iter().map(|mut note| {
            let mut basis = if note.length == 0 { step } else { note.length };
            if self.to_onset {
                let after = onsets.partition_point(|&tick| tick <= note.position);
                if let Some(&tick) = onsets.get(after) {
                    basis = tick - note.position;
                }
            }
            let duration = (u64::from(basis) * u64::from(self.gate) + 50) / 100;
            note.length = duration.max(1).min(u64::from(u32::MAX - note.position)) as u32;
            note
        }).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Melody,
    Arpeggio,
    Bass,
}

impl Style {
    pub const ALL: [Self; 3] = [Self::Melody, Self::Arpeggio, Self::Bass];

    pub fn title(self) -> &'static str {
        match self {
            Self::Melody => "Syncopated melody",
            Self::Arpeggio => "Arpeggio",
            Self::Bass => "Bass pulse",
        }
    }

    /// An onset in sixteenths of the bar and a scale degree, relative to the chord's root.
    fn motif(self) -> &'static [(u32, usize)] {
        match self {
            Self::Melody => &[(0, 0), (3, 2), (5, 3), (8, 1), (11, 4), (14, 2)],
            Self::Arpeggio => &[(0, 0), (2, 2), (4, 4), (6, 2), (8, 0), (10, 2), (12, 5), (14, 4)],
            Self::Bass => &[(0, 0), (3, 0), (6, 4), (8, 0), (12, 1)],
        }
    }
}

#[derive(Clone, Copy)]
pub struct Riff {
    pub root: u8,
    pub scale: usize,
    pub bars: u8,
    pub octave: u8,
    pub style: Style,
    pub seed: u32,
}

impl Default for Riff {
    fn default() -> Self {
        Self { root: 0, scale: chords::FIRST_SCALE, bars: 2, octave: 5, style: Style::Melody, seed: 1 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiffChange {
    Bars(u8),
    Octave(u8),
    Style(Style),
}

impl Riff {
    pub fn change(&mut self, change: RiffChange) {
        match change {
            RiffChange::Bars(n) => self.bars = n.clamp(1, 8),
            RiffChange::Octave(n) => self.octave = n.min(9),
            RiffChange::Style(s) => self.style = s,
        }
    }
}

#[derive(Clone, Copy)]
pub struct RiffPlace {
    pub pattern: u16,
    pub channel: u16,
    start: u32,
    cap: u32,
}

impl RiffPlace {
    pub fn of(s: &State) -> Option<Self> {
        let channel = piano::channel(s)?;
        let pattern = s.pattern();
        let (start, cap) = if let Some((start, end)) = s.piano.range {
            (start, end)
        } else {
            let notes = piano::notes(&s.session);
            let first = s.piano.selection(pattern, Some(channel)).iter().filter_map(|&i| notes.get(i)).map(|n| n.position).min();
            (first.unwrap_or(s.session.pat_pos), u32::MAX)
        };
        Some(Self { pattern, channel, start, cap })
    }

    pub fn notes(self, project: &os_model::Project, set: Riff, colour: u8) -> Vec<Note> {
        let key = i32::from(set.root % 12);
        let classes = chords::classes(set.scale, set.root);
        let pitches: Vec<i32> = (0..12).filter(|&offset| classes[((key + offset) % 12) as usize]).collect();
        let motif = set.style.motif();
        let mut rng = (u64::from(set.seed) << 32) | 1;
        let regs = project.pattern_bars(self.pattern);
        let mut start = self.start;
        let mut notes = Vec::new();
        for bar in 0..set.bars {
            if start >= self.cap {
                break;
            }
            let reg = regs.partition_point(|r| r.0 <= start).saturating_sub(1);
            let size = regs[reg].1.min(regs.get(reg + 1).map_or(u32::MAX, |r| r.0 - start));
            let chord = [0, 3, 4, 0][usize::from(bar % 4)];
            let at = |slot: u32| start.saturating_add((u64::from(slot) * u64::from(size) / 16) as u32);
            let end = at(16).min(self.cap);
            for (i, &(slot, degree)) in motif.iter().enumerate() {
                let tick = at(slot);
                if tick >= end {
                    break;
                }
                let variation = crate::piano_tools::next(&mut rng);
                let degree = degree + chord + usize::from(slot != 0 && variation % 5 == 0);
                let raw_key = i32::from(set.octave) * 12 + key + pitches[degree % pitches.len()] + (degree / pitches.len()) as i32 * 12;
                let extra_octaves = ((raw_key - piano::TOP_KEY).max(0) + 11) / 12;
                let pitch = raw_key - 12 * extra_octaves;
                let next = at(motif.get(i + 1).map_or(16, |m| m.0)).min(end);
                let length = ((next.saturating_sub(tick) * 3 / 4).max(1)).min(end - tick);
                let velocity = if slot % 4 == 0 { 104 } else { 87 } + (variation % 12) as u8;
                let mut note = Note { length, key: pitch as u16, velocity, ..Note::step(self.channel, tick) };
                note.set_colour(colour);
                if !notes.last().is_some_and(|previous: &Note| previous.position == tick) {
                    notes.push(note);
                }
            }
            start = at(16);
        }
        notes
    }
}
