// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Original pitch sequences for the rack arpeggiator. IDs are stable in native projects.

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    RetriggerHeld = 1,
    RootPulse = 2,
    FifthsArc = 3,
    MinorTurn = 4,
    LowHigh = 5,
}

impl Template {
    pub const ALL: [Self; 5] = [Self::RetriggerHeld, Self::RootPulse, Self::FifthsArc, Self::MinorTurn, Self::LowHigh];

    pub fn from_id(id: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|&template| template as u8 == id)
    }

    /// Misc-tab selectors continue after the legacy chord and scale entries.
    pub const fn choice(self) -> i32 {
        crate::chords::ENTRIES.len() as i32 + self as i32
    }

    pub fn from_choice(choice: i32) -> Option<Self> {
        Self::ALL.into_iter().find(|template| template.choice() == choice)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::RetriggerHeld => "Held notes (retrigger)",
            Self::RootPulse => "Root Pulse",
            Self::FifthsArc => "Fifths Arc",
            Self::MinorTurn => "Minor Turn",
            Self::LowHigh => "Low and High",
        }
    }

    /// Semitone offsets from the source note, in play order. The held mode gets its pitches from the input chord.
    pub const fn offsets(self) -> Option<&'static [i8]> {
        match self {
            Self::RetriggerHeld => None,
            Self::RootPulse => Some(&[0, 12, 0, 7]),
            Self::FifthsArc => Some(&[0, 7, 14, 7]),
            Self::MinorTurn => Some(&[0, 7, 3, 10, 7, 3]),
            Self::LowHigh => Some(&[0, -12, 7, 12, 7, -5]),
        }
    }
}
