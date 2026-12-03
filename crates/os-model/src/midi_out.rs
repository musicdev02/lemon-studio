// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Configured controller pages for a native MIDI Out channel.

use std::collections::BTreeMap;

use crate::{Channel, ChannelKind};

pub const FILE_NAME: &str = "MIDI out";
pub const PAGE_COUNT: usize = 8;
pub const KNOBS_PER_PAGE: usize = 9;
pub const KNOB_COUNT: usize = PAGE_COUNT * KNOBS_PER_PAGE;
pub const MAX_POSITION: u16 = 0x3fff;

pub const PAGE_NAMES: [&str; PAGE_COUNT] = [
    "Basic controllers", "Boolean controllers", "Page 3", "Page 4",
    "Page 5", "Page 6", "Page 7", "Page 8",
];

/// Slot, controller number, full name and short name for the two standard pages.
pub const STANDARD_CC: [(u8, u8, &str, &str); 12] = [
    (0, 1, "Modulation wheel", "Mod"),
    (1, 2, "Breath control", "Breath"),
    (2, 4, "Foot controller", "Foot"),
    (3, 5, "Portamento time", "Port. Time"),
    (4, 91, "Reverb send level", "Reverb"),
    (5, 93, "Chorus send level", "Chorus"),
    (9, 64, "Damper pedal", "Damper"),
    (10, 65, "Portamento", "Porta."),
    (11, 66, "Sustenuto", "Sustenuto"),
    (12, 67, "Soft pedal", "Soft pedal"),
    (13, 68, "Legato Footswitch", "Legato"),
    (14, 69, "Hold 2", "Hold 2"),
];

pub fn is_midi_out(channel: &Channel) -> bool {
    channel.kind == ChannelKind::Plugin
        && channel.plugin.as_deref().is_some_and(|name| name.eq_ignore_ascii_case(FILE_NAME))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    Cc(u8),
    Rpn(u16),
    Nrpn(u16),
    ChannelPressure,
    Note { velocity: u8 },
}

impl Message {
    pub fn max_value(self) -> u16 {
        match self {
            Self::Rpn(_) | Self::Nrpn(_) => MAX_POSITION,
            _ => 127,
        }
    }

    fn valid(self) -> bool {
        match self {
            Self::Cc(number) => number <= 127,
            Self::Rpn(number) | Self::Nrpn(number) => number <= MAX_POSITION,
            Self::ChannelPressure => true,
            Self::Note { velocity } => (1..=127).contains(&velocity),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Knob {
    pub message: Message,
    /// Inherit the MIDI Out channel when no separate MIDI channel was selected.
    pub channel: Option<u8>,
    pub low: u16,
    pub high: u16,
    pub position: u16,
    pub enabled: bool,
    pub label: String,
    pub name: String,
}

impl Knob {
    pub fn new(message: Message) -> Self {
        Self {
            message, channel: None, low: 0, high: message.max_value(), position: 0, enabled: false,
            label: String::new(), name: String::new(),
        }
    }

    pub fn valid(&self) -> bool {
        let limit = self.message.max_value();
        self.message.valid() && self.channel.is_none_or(|channel| channel < 16)
            && self.low <= limit && self.high <= limit && self.position <= MAX_POSITION
            && self.label.len() <= 255 && self.name.len() <= 255
    }

    /// The selected controller's value at a knob position, including descending ranges.
    pub fn value_at(&self, position: u16) -> u16 {
        value_at(self.low, self.high, position)
    }
}

pub fn value_at(low: u16, high: u16, position: u16) -> u16 {
    let span = f64::from(high) - f64::from(low);
    (f64::from(low) + span * f64::from(position.min(MAX_POSITION)) / f64::from(MAX_POSITION)).round() as u16
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controllers {
    pub page_names: [String; PAGE_COUNT],
    pub knobs: BTreeMap<u8, Knob>,
}

impl Default for Controllers {
    fn default() -> Self {
        let knobs = STANDARD_CC.into_iter().map(|(slot, number, name, label)| {
            let mut knob = Knob::new(Message::Cc(number));
            knob.name = name.to_owned();
            knob.label = label.to_owned();
            (slot, knob)
        }).collect();
        Self { page_names: PAGE_NAMES.map(str::to_owned), knobs }
    }
}

impl Controllers {
    pub fn valid(&self) -> bool {
        self.page_names.iter().all(|name| name.len() <= 255)
            && self.knobs.iter().all(|(&slot, knob)| usize::from(slot) < KNOB_COUNT && knob.valid())
    }
}
