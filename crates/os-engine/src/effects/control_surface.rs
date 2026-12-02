// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Control Surface publishes project-stored values and leaves the insert's audio untouched.

use std::sync::{atomic::{AtomicU64, Ordering}, Arc};

use super::Effect;

pub const NAME: &str = "Lemon Control Surface";
pub const DEFAULT_COUNT: usize = 4;
pub const MAX_CONTROLS: usize = 32;
pub const MAX_NAME_BYTES: usize = 80;
const LEGACY: u8 = 1;
const ORDERED: u8 = 2;
const TYPED: u8 = 3;
// The high bit of the controller link's output word identifies the link.
const OUTPUT_LIMIT: u16 = os_model::ControllerLink::FLAG;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ControlKind {
    Fader = 0,
    Knob = 1,
    Switch = 2,
    Momentary = 3,
}

impl ControlKind {
    pub const ALL: [Self; 4] = [Self::Fader, Self::Knob, Self::Switch, Self::Momentary];

    pub fn key(self) -> &'static str {
        match self {
            Self::Fader => "fader",
            Self::Knob => "knob",
            Self::Switch => "switch",
            Self::Momentary => "momentary",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fader => "Fader",
            Self::Knob => "Knob",
            Self::Switch => "Latching switch",
            Self::Momentary => "Momentary switch",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }

    pub fn adjust_level(self, level: u16) -> u16 {
        match self {
            Self::Switch => if level >= 5000 { 10_000 } else { 0 },
            Self::Fader | Self::Knob => level.min(10_000),
            Self::Momentary => 0,
        }
    }
}

/// The pointer's single held momentary output. Active playback engines share it across rebuilds.
#[derive(Clone, Default)]
pub struct SurfacePress(Arc<AtomicU64>);

impl SurfacePress {
    pub fn press(&self, owner: u32, output: u16) {
        self.0.store((u64::from(owner) << 16) | u64::from(output), Ordering::Relaxed);
    }

    pub fn current(&self) -> Option<(u32, u16)> {
        let key = self.0.load(Ordering::Relaxed);
        (key != 0).then_some(((key >> 16) as u32, key as u16))
    }

    pub fn release(&self) -> bool {
        self.0.swap(0, Ordering::Relaxed) != 0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    pub id: u16,
    pub name: String,
    pub kind: ControlKind,
    /// The normalized output, in ten-thousandths.
    pub level: u16,
}

impl Control {
    fn new(id: u16) -> Self {
        Self { id, name: format!("Control {}", id + 1), kind: ControlKind::Fader, level: 0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Surface {
    /// Display order. The ID stays with the control when it moves.
    controls: Vec<Control>,
    next: u16,
    version: u8,
}

impl Default for Surface {
    fn default() -> Self {
        let next = DEFAULT_COUNT as u16;
        Self { controls: (0..next).map(Control::new).collect(), next, version: LEGACY }
    }
}

impl Surface {
    pub fn from_state(state: &[u8]) -> Option<Self> {
        let (version, next, count, mut bytes) = header(state)?;
        let mut controls = Vec::<Control>::with_capacity(count);
        for row in 0..count {
            let (id, kind, level_at, rest) = record(bytes, version, row)?;
            let level = u16::from_le_bytes(bytes[level_at..level_at + 2].try_into().ok()?);
            let name = std::str::from_utf8(&bytes[level_at + 3..bytes.len() - rest.len()]).ok()?;
            if id >= next || controls.iter().any(|c| c.id == id) || level != kind.adjust_level(level) || !valid_name(name) {
                return None;
            }
            controls.push(Control { id, name: name.into(), kind, level });
            bytes = rest;
        }
        bytes.is_empty().then_some(Self { controls, next, version })
    }

    pub fn state(&self) -> Vec<u8> {
        let mut state = vec![self.version];
        if self.version >= ORDERED {
            state.extend(self.next.to_le_bytes());
            state.push(self.controls.len() as u8);
        }
        for control in &self.controls {
            if self.version >= ORDERED {
                state.extend(control.id.to_le_bytes());
            }
            if self.version == TYPED {
                state.push(control.kind as u8);
            }
            state.extend(control.level.to_le_bytes());
            state.push(control.name.len() as u8);
            state.extend(control.name.as_bytes());
        }
        state
    }

    pub(crate) fn same_layout(&self, other: &Self) -> bool {
        self.version == other.version && self.next == other.next && self.controls.len() == other.controls.len()
            && self.controls.iter().zip(&other.controls).all(|(a, b)| a.id == b.id && a.name == b.name && a.kind == b.kind)
    }

    pub fn controls(&self) -> &[Control] {
        &self.controls
    }

    pub fn row(&self, id: usize) -> Option<usize> {
        self.controls.iter().position(|c| usize::from(c.id) == id)
    }

    pub fn get(&self, id: usize) -> Option<&Control> {
        self.row(id).map(|row| &self.controls[row])
    }

    pub fn get_mut(&mut self, id: usize) -> Option<&mut Control> {
        let row = self.row(id)?;
        self.controls.get_mut(row)
    }

    pub fn set_kind(&mut self, id: usize, kind: ControlKind) -> Result<(), &'static str> {
        let control = self.get_mut(id).ok_or("no such surface control")?;
        if control.kind != kind {
            control.kind = kind;
            control.level = kind.adjust_level(control.level);
            self.version = TYPED;
        }
        Ok(())
    }

    /// A preset's IDs belong to its source surface. Keep each unambiguously matching local output.
    pub fn apply_preset(&mut self, preset: &Self) -> Result<Vec<u16>, &'static str> {
        if self.controls.len() == preset.controls.len() && self.controls.iter().zip(&preset.controls)
            .all(|(local, incoming)| local.name == incoming.name && local.kind == incoming.kind && local.level == incoming.level)
        {
            return Ok(Vec::new());
        }
        let mut next = self.next;
        let mut controls = Vec::with_capacity(preset.controls.len());
        for control in &preset.controls {
            let matches = |other: &&Control| other.name == control.name && other.kind == control.kind;
            let mut local = self.controls.iter().filter(matches);
            let same = local.next().filter(|_| local.next().is_none() && preset.controls.iter().filter(matches).count() == 1);
            let id = match same {
                Some(local) => local.id,
                None if next < OUTPUT_LIMIT => {
                    let id = next;
                    next += 1;
                    id
                }
                None => return Err("This surface has no unused output IDs for the layout"),
            };
            controls.push(Control { id, ..control.clone() });
        }
        let retired = self.controls.iter().filter(|old| !controls.iter().any(|c| c.id == old.id)).map(|c| c.id).collect();
        if controls != self.controls {
            self.controls = controls;
            self.next = next;
            self.version = self.version.max(preset.version).max(ORDERED);
        }
        Ok(retired)
    }

    pub fn can_insert(&self) -> bool {
        self.controls.len() < MAX_CONTROLS && self.next < OUTPUT_LIMIT
    }

    pub fn insert(&mut self, after: Option<u16>) -> Result<u16, &'static str> {
        if !self.can_insert() {
            return Err("This surface cannot add another control");
        }
        let row = match after {
            Some(id) => self.row(usize::from(id)).ok_or("no such surface control")? + 1,
            None => self.controls.len(),
        };
        let id = self.next;
        self.next += 1;
        self.controls.insert(row, Control::new(id));
        self.version = self.version.max(ORDERED);
        Ok(id)
    }

    pub fn move_control(&mut self, id: u16, earlier: bool) -> Result<(), &'static str> {
        let row = self.row(usize::from(id)).ok_or("no such surface control")?;
        let to = if earlier { row.checked_sub(1) } else { Some(row + 1).filter(|&i| i < self.controls.len()) };
        let to = to.ok_or("the control is already at the edge of the surface")?;
        self.controls.swap(row, to);
        self.version = self.version.max(ORDERED);
        Ok(())
    }

    pub fn remove(&mut self, id: u16) -> Result<(), &'static str> {
        let row = self.row(usize::from(id)).ok_or("no such surface control")?;
        self.controls.remove(row);
        self.version = self.version.max(ORDERED);
        Ok(())
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_NAME_BYTES && !name.chars().any(char::is_control)
}

/// Dynamic layout data can be preserved by older readers but needs a newer engine to play.
pub fn has_dynamic_layout(state: &[u8]) -> bool {
    matches!(state.first().copied(), Some(ORDERED | TYPED))
}

pub fn has_typed_controls(state: &[u8]) -> bool {
    state.first() == Some(&TYPED)
}

/// Earlier editors can only decode layouts with up to eight controls.
pub fn has_expanded_layout(state: &[u8]) -> bool {
    header(state).is_some_and(|(_, _, count, _)| count > 8)
}

fn header(state: &[u8]) -> Option<(u8, u16, usize, &[u8])> {
    let version = *state.first()?;
    match version {
        LEGACY => Some((LEGACY, DEFAULT_COUNT as u16, DEFAULT_COUNT, &state[1..])),
        ORDERED | TYPED => {
            let next = u16::from_le_bytes(state.get(1..3)?.try_into().ok()?);
            let count = usize::from(*state.get(3)?);
            (count <= MAX_CONTROLS && next <= OUTPUT_LIMIT).then_some((version, next, count, &state[4..]))
        }
        _ => None,
    }
}

/// Gives the output ID, kind, level offset, and remaining records.
fn record(bytes: &[u8], version: u8, row: usize) -> Option<(u16, ControlKind, usize, &[u8])> {
    let id = if version == LEGACY { row as u16 } else { u16::from_le_bytes(bytes.get(..2)?.try_into().ok()?) };
    let (kind, level_at) = match version {
        LEGACY => (ControlKind::Fader, 0),
        ORDERED => (ControlKind::Fader, 2),
        TYPED => (*ControlKind::ALL.get(usize::from(*bytes.get(2)?))?, 3),
        _ => return None,
    };
    let name_len = usize::from(*bytes.get(level_at + 2)?);
    Some((id, kind, level_at, bytes.get(level_at + 3 + name_len..)?))
}

/// Update one saved level without rebuilding the payload or allocating on the audio feeder.
pub(crate) fn set_state_level(state: &mut [u8], output: usize, level: u16) -> bool {
    if level > 10_000 {
        return false;
    }
    let offset = (|| {
        let (version, _, count, mut bytes) = header(state)?;
        for row in 0..count {
            let (id, kind, level_at, rest) = record(bytes, version, row)?;
            if usize::from(id) == output {
                return (kind.adjust_level(level) == level).then_some(state.len() - bytes.len() + level_at);
            }
            bytes = rest;
        }
        None
    })();
    let Some(offset) = offset else { return false };
    state[offset..offset + 2].copy_from_slice(&level.to_le_bytes());
    true
}

impl Effect for Surface {
    fn process(&mut self, _buf: &mut [f32]) {}

    fn control(&self, output: usize) -> Option<f32> {
        self.get(output).map(|control| f32::from(control.level) / 10_000.0)
    }

    fn set_control(&mut self, output: usize, level: u16) {
        if let Some(control) = self.get_mut(output) {
            control.level = control.kind.adjust_level(level);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_outputs_round_trip_and_leave_the_signal_alone() {
        let mut surface = Surface::default();
        let resonance = surface.get_mut(2).unwrap();
        resonance.name = "Résonance".into();
        resonance.level = 7375;
        let bytes = surface.state();
        assert_eq!(Surface::from_state(&bytes), Some(surface.clone()));
        assert!(Surface::from_state(&bytes[..bytes.len() - 1]).is_none());
        assert!(Surface::from_state(&[TYPED + 1]).is_none());
        assert_eq!(surface.control(2), Some(0.7375));
        let mut frames = [0.125, -0.31, 0.0, 1.0];
        surface.process(&mut frames);
        assert_eq!(frames, [0.125, -0.31, 0.0, 1.0]);
    }

    #[test]
    fn typed_controls_keep_ordered_and_legacy_bytes_until_edited() {
        let mut surface = Surface::default();
        assert_eq!(Surface::from_state(&surface.state()), Some(surface.clone()));
        let output = surface.insert(Some(0)).unwrap();
        surface.get_mut(usize::from(output)).unwrap().level = 6000;
        let ordered = surface.state();
        assert_eq!(Surface::from_state(&ordered).unwrap().state(), ordered);
        assert!(!has_typed_controls(&ordered));

        surface.set_kind(usize::from(output), ControlKind::Switch).unwrap();
        surface.set_kind(2, ControlKind::Knob).unwrap();
        surface.move_control(output, true).unwrap();
        assert_eq!(surface.insert(None), Ok(5));
        assert_eq!(surface.controls()[0].id, output);
        assert_eq!(surface.control(usize::from(output)), Some(1.0));
        let mut typed = surface.state();
        assert!(has_typed_controls(&typed));
        assert_eq!(Surface::from_state(&typed), Some(surface));

        let before = typed.clone();
        assert!(!set_state_level(&mut typed, usize::from(output), 4999));
        assert_eq!(typed, before);
        assert!(set_state_level(&mut typed, usize::from(output), 0));
        assert!(set_state_level(&mut typed, 2, 7500));
        let edited = Surface::from_state(&typed).unwrap();
        assert_eq!(edited.control(usize::from(output)), Some(0.0));
        assert_eq!(edited.control(2), Some(0.75));
        typed[6] = u8::MAX;
        assert!(Surface::from_state(&typed).is_none());
    }

    #[test]
    fn dynamic_layout_preserves_routes_by_output_id_and_validates_raw_state() {
        let mut surface = Surface::default();
        let old = surface.state();
        assert!(!has_dynamic_layout(&old));
        assert_eq!(Surface::from_state(&old).unwrap().state(), old);

        let inserted = surface.insert(Some(0)).unwrap();
        assert_eq!(inserted, 4);
        surface.move_control(2, true).unwrap();
        surface.remove(0).unwrap();
        assert_eq!(surface.insert(None), Ok(5));
        let mut bytes = surface.state();
        assert!(has_dynamic_layout(&bytes));
        assert_eq!(Surface::from_state(&bytes), Some(surface.clone()));
        assert!(set_state_level(&mut bytes, 2, 1250));
        assert!(!set_state_level(&mut bytes, 0, 1250));
        let edited = Surface::from_state(&bytes).unwrap();
        assert_eq!(edited.control(2), Some(0.125));
        assert_eq!(edited.control(4), Some(0.0));
        let first_len = usize::from(bytes[8]);
        let second = 9 + first_len;
        let first_id: [u8; 2] = bytes[4..6].try_into().unwrap();
        bytes[second..second + 2].copy_from_slice(&first_id);
        assert!(Surface::from_state(&bytes).is_none(), "duplicate IDs would alias saved links");
    }
}
