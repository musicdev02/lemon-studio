// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Sends configured MIDI Out controller values without allocating on the rendering thread.

use os_model::midi_out::{self, Controllers, KNOB_COUNT, Knob, Message};
use serde::{Deserialize, Serialize};

use super::{Out, Output, Settings};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControllerKind {
    Cc,
    Rpn,
    Nrpn,
    ChannelPressure,
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControllerIn {
    pub kind: ControllerKind,
    pub number: u16,
    pub velocity: u8,
    pub channel: Option<u8>,
    pub low: u16,
    pub high: u16,
    pub position: u16,
    pub enabled: bool,
    pub label: String,
    pub name: String,
}

impl From<&Knob> for ControllerIn {
    fn from(knob: &Knob) -> Self {
        let (kind, number, velocity) = match knob.message {
            Message::Cc(n) => (ControllerKind::Cc, u16::from(n), 100),
            Message::Rpn(n) => (ControllerKind::Rpn, n, 100),
            Message::Nrpn(n) => (ControllerKind::Nrpn, n, 100),
            Message::ChannelPressure => (ControllerKind::ChannelPressure, 0, 100),
            Message::Note { velocity } => (ControllerKind::Note, 0, velocity),
        };
        Self {
            kind, number, velocity, channel: knob.channel, low: knob.low, high: knob.high,
            position: knob.position, enabled: knob.enabled, label: knob.label.clone(), name: knob.name.clone(),
        }
    }
}

impl ControllerIn {
    fn knob(self) -> Option<Knob> {
        let message = match self.kind {
            ControllerKind::Cc => Message::Cc(u8::try_from(self.number).ok()?),
            ControllerKind::Rpn => Message::Rpn(self.number),
            ControllerKind::Nrpn => Message::Nrpn(self.number),
            ControllerKind::ChannelPressure => Message::ChannelPressure,
            ControllerKind::Note => Message::Note { velocity: self.velocity },
        };
        let knob = Knob {
            message, channel: self.channel, low: self.low, high: self.high, position: self.position,
            enabled: self.enabled, label: self.label, name: self.name,
        };
        knob.valid().then_some(knob)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControllerEdit {
    PageName { page: u8, name: String },
    Assignment { slot: u8, control: ControllerIn },
    Clear { slot: u8 },
    Enabled { slot: u8, enabled: bool },
    Position { slot: u8, position: u16 },
}

impl ControllerEdit {
    pub(crate) fn apply(self, pages: &mut Controllers) -> Result<(), String> {
        let slot = match self {
            Self::PageName { page, name } => {
                let page = pages.page_names.get_mut(usize::from(page)).ok_or("No such controller page")?;
                if name.len() > 255 {
                    return Err("A controller page name can contain up to 255 UTF-8 bytes".into());
                }
                *page = name;
                return Ok(());
            }
            Self::Assignment { slot, .. } | Self::Clear { slot } | Self::Enabled { slot, .. }
            | Self::Position { slot, .. } => slot,
        };
        if usize::from(slot) >= KNOB_COUNT {
            return Err("No such controller slot".into());
        }
        match self {
            Self::Assignment { control, .. } => {
                let knob = control.knob().ok_or("The controller number, range, channel or name is invalid")?;
                pages.knobs.insert(slot, knob);
            }
            Self::Clear { .. } => {
                pages.knobs.remove(&slot);
            }
            Self::Enabled { enabled, .. } => {
                pages.knobs.get_mut(&slot).ok_or("Choose a controller type first")?.enabled = enabled;
            }
            Self::Position { position, .. } => {
                if position > midi_out::MAX_POSITION {
                    return Err("The controller position is 0–16383".into());
                }
                pages.knobs.get_mut(&slot).ok_or("Choose a controller type first")?.position = position;
            }
            Self::PageName { .. } => unreachable!(),
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Assignment {
    port: u8,
    channel: u8,
    message: Message,
    low: u16,
    high: u16,
}

impl Assignment {
    fn send(self, output: &mut Output, offset: u32, status: u8, a: u8, b: u8, len: u8) {
        output.send(offset, Out { port: self.port, bytes: [status | self.channel, a, b], len });
    }

    fn cc(self, output: &mut Output, offset: u32, number: u8, value: u8) {
        self.send(output, offset, 0xb0, number, value, 3);
    }
}

#[derive(Clone, Copy)]
struct Slot {
    assignment: Assignment,
    stored: u16,
    position: u16,
    last: Option<u16>,
    note: Option<u8>,
}

impl Slot {
    fn new(assignment: Assignment, position: u16) -> Self {
        Self { assignment, stored: position, position, last: None, note: None }
    }

    fn release(&mut self, output: &mut Output, offset: u32) {
        if let Some(key) = self.note.take() {
            self.assignment.send(output, offset, 0x80, key, 64, 3);
        }
    }

    fn set(&mut self, output: &mut Output, offset: u32, position: u16, resend: bool) {
        if !output.sending() {
            return;
        }
        let a = self.assignment;
        self.position = position;
        let value = midi_out::value_at(a.low, a.high, position);
        if let Message::Note { velocity } = a.message {
            let next = (position != 0).then_some(value as u8);
            if self.note != next {
                self.release(output, offset);
                if let Some(key) = next {
                    a.send(output, offset, 0x90, key, velocity, 3);
                    self.note = next;
                }
            }
            return;
        }
        if !resend && self.last == Some(value) {
            return;
        }
        self.last = Some(value);
        match a.message {
            Message::Cc(number) => a.cc(output, offset, number, value as u8),
            Message::ChannelPressure => a.send(output, offset, 0xd0, value as u8, 0, 2),
            Message::Rpn(number) | Message::Nrpn(number) => {
                let (msb, lsb) = if matches!(a.message, Message::Rpn(_)) { (101, 100) } else { (99, 98) };
                for (cc, data) in [
                    (msb, (number >> 7) as u8), (lsb, (number & 127) as u8),
                    (6, (value >> 7) as u8), (38, (value & 127) as u8),
                    (msb, 127), (lsb, 127),
                ] {
                    a.cc(output, offset, cc, data);
                }
            }
            Message::Note { .. } => unreachable!(),
        }
    }
}

pub(super) struct Bank {
    slots: [Option<Slot>; KNOB_COUNT],
}

impl Default for Bank {
    fn default() -> Self {
        Self { slots: [None; KNOB_COUNT] }
    }
}

impl Bank {
    pub(super) fn sync(&mut self, output: &mut Output, settings: Settings, pages: &Controllers, send_changes: bool) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let next = pages.knobs.get(&(index as u8)).filter(|knob| knob.enabled && knob.valid())
                .map(|knob| Slot::new(
                    Assignment {
                        port: settings.port, channel: knob.channel.unwrap_or_else(|| settings.note_channel(None)),
                        message: knob.message, low: knob.low, high: knob.high,
                    }, knob.position,
                ));
            if let Some((old, target)) = slot.as_mut().zip(next).filter(|(old, target)| old.assignment == target.assignment) {
                if old.stored != target.stored {
                    old.stored = target.stored;
                    if send_changes {
                        old.set(output, 0, target.stored, false);
                    }
                }
                continue;
            }
            if let Some(old) = slot {
                old.release(output, 0);
            }
            *slot = next;
            if send_changes && let Some(slot) = slot {
                slot.set(output, 0, slot.stored, true);
            }
        }
    }

    pub(super) fn automate(&mut self, output: &mut Output, offset: u32, index: u32, position: u16) {
        if let Some(Some(slot)) = self.slots.get_mut(index as usize) {
            slot.set(output, offset, position, false);
        }
    }

    pub(super) fn cut(&mut self, output: &mut Output) {
        for slot in self.slots.iter_mut().flatten() {
            slot.release(output, 0);
        }
    }

    pub(super) fn resend(&mut self, output: &mut Output) {
        for slot in self.slots.iter_mut().flatten() {
            slot.set(output, 0, slot.position, true);
        }
    }
}
