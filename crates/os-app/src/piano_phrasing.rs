// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Note gating and seeded phrase generation for the piano roll.

use os_model::Note;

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
