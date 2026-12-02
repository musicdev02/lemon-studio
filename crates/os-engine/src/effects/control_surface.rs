// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Control Surface publishes project-stored values and leaves the insert's audio untouched.

use super::Effect;

pub const NAME: &str = "Lemon Control Surface";
pub const DEFAULT_COUNT: usize = 4;
pub const MAX_CONTROLS: usize = 8;
pub const MAX_NAME_BYTES: usize = 80;
const LEGACY: u8 = 1;
const VERSION: u8 = 2;
// The high bit of the controller link's output word identifies the link.
const OUTPUT_LIMIT: u16 = os_model::ControllerLink::FLAG;

#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    pub id: u16,
    pub name: String,
    /// The normalized output, in ten-thousandths.
    pub level: u16,
}

impl Control {
    fn new(id: u16) -> Self {
        Self { id, name: format!("Control {}", id + 1), level: 0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Surface {
    /// Display order. The ID stays with the control when it moves.
    controls: Vec<Control>,
    next: u16,
    legacy: bool,
}

impl Default for Surface {
    fn default() -> Self {
        let next = DEFAULT_COUNT as u16;
        Self { controls: (0..next).map(Control::new).collect(), next, legacy: true }
    }
}

impl Surface {
    pub fn from_state(state: &[u8]) -> Option<Self> {
        let (legacy, next, count, mut bytes) = header(state)?;
        let mut controls = Vec::<Control>::with_capacity(count);
        for row in 0..count {
            let (id, level_at, rest) = record(bytes, legacy, row)?;
            let level = u16::from_le_bytes(bytes[level_at..level_at + 2].try_into().ok()?);
            let name = std::str::from_utf8(&bytes[level_at + 3..bytes.len() - rest.len()]).ok()?;
            if id >= next || controls.iter().any(|c| c.id == id) || level > 10_000 || !valid_name(name) {
                return None;
            }
            controls.push(Control { id, name: name.into(), level });
            bytes = rest;
        }
        bytes.is_empty().then_some(Self { controls, next, legacy })
    }

    pub fn state(&self) -> Vec<u8> {
        let mut state = vec![if self.legacy { LEGACY } else { VERSION }];
        if !self.legacy {
            state.extend(self.next.to_le_bytes());
            state.push(self.controls.len() as u8);
        }
        for control in &self.controls {
            if !self.legacy {
                state.extend(control.id.to_le_bytes());
            }
            state.extend(control.level.to_le_bytes());
            state.push(control.name.len() as u8);
            state.extend(control.name.as_bytes());
        }
        state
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
        self.legacy = false;
        Ok(id)
    }

    pub fn move_control(&mut self, id: u16, earlier: bool) -> Result<(), &'static str> {
        let row = self.row(usize::from(id)).ok_or("no such surface control")?;
        let to = if earlier { row.checked_sub(1) } else { Some(row + 1).filter(|&i| i < self.controls.len()) };
        let to = to.ok_or("the control is already at the edge of the surface")?;
        self.controls.swap(row, to);
        self.legacy = false;
        Ok(())
    }

    pub fn remove(&mut self, id: u16) -> Result<(), &'static str> {
        let row = self.row(usize::from(id)).ok_or("no such surface control")?;
        self.controls.remove(row);
        self.legacy = false;
        Ok(())
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_NAME_BYTES && !name.chars().any(char::is_control)
}

/// Dynamic layout data can be preserved by older readers but needs a newer engine to play.
pub fn has_dynamic_layout(state: &[u8]) -> bool {
    state.first() == Some(&VERSION)
}

fn header(state: &[u8]) -> Option<(bool, u16, usize, &[u8])> {
    match *state.first()? {
        LEGACY => Some((true, DEFAULT_COUNT as u16, DEFAULT_COUNT, &state[1..])),
        VERSION => {
            let next = u16::from_le_bytes(state.get(1..3)?.try_into().ok()?);
            let count = usize::from(*state.get(3)?);
            (count <= MAX_CONTROLS && next <= OUTPUT_LIMIT).then_some((false, next, count, &state[4..]))
        }
        _ => None,
    }
}

/// Gives the output ID, its level offset within this record, and the remaining records.
fn record(bytes: &[u8], legacy: bool, row: usize) -> Option<(u16, usize, &[u8])> {
    let (id, level_at) = if legacy { (row as u16, 0) } else { (u16::from_le_bytes(bytes.get(..2)?.try_into().ok()?), 2) };
    let name_len = usize::from(*bytes.get(level_at + 2)?);
    Some((id, level_at, bytes.get(level_at + 3 + name_len..)?))
}

/// Update one saved level without rebuilding the payload or allocating on the audio feeder.
pub(crate) fn set_state_level(state: &mut [u8], output: usize, level: u16) -> bool {
    if level > 10_000 {
        return false;
    }
    let offset = (|| {
        let (legacy, _, count, mut bytes) = header(state)?;
        for row in 0..count {
            let (id, level_at, rest) = record(bytes, legacy, row)?;
            if usize::from(id) == output {
                return Some(state.len() - bytes.len() + level_at);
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
            control.level = level;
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
        assert!(Surface::from_state(&[VERSION + 1]).is_none());
        assert_eq!(surface.control(2), Some(0.7375));
        let mut frames = [0.125, -0.31, 0.0, 1.0];
        surface.process(&mut frames);
        assert_eq!(frames, [0.125, -0.31, 0.0, 1.0]);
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
