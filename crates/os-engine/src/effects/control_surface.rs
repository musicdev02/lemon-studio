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
const TWO_AXIS: u8 = 4;
// The high bit of the controller link's output word identifies the link.
const OUTPUT_LIMIT: u16 = os_model::ControllerLink::FLAG;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ControlKind {
    Fader = 0,
    Knob = 1,
    Switch = 2,
    Momentary = 3,
    Xy = 4,
}

impl ControlKind {
    pub const ALL: [Self; 5] = [Self::Fader, Self::Knob, Self::Switch, Self::Momentary, Self::Xy];

    pub fn key(self) -> &'static str {
        match self {
            Self::Fader => "fader",
            Self::Knob => "knob",
            Self::Switch => "switch",
            Self::Momentary => "momentary",
            Self::Xy => "xy",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fader => "Fader",
            Self::Knob => "Knob",
            Self::Switch => "Latching switch",
            Self::Momentary => "Momentary switch",
            Self::Xy => "X/Y pad",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }

    pub fn adjust_level(self, level: u16) -> u16 {
        match self {
            Self::Switch => if level >= 5000 { 10_000 } else { 0 },
            Self::Fader | Self::Knob | Self::Xy => level.min(10_000),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Axis {
    pub id: u16,
    pub level: u16,
}

/// A bounded snapshot of one surface. A UI edit uses its saved value immediately until the audio catches up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Levels {
    values: [(u16, u16, u16); MAX_CONTROLS * 2],
    len: usize,
}

impl Levels {
    pub(crate) fn of(state: &[u8], value: impl Fn(usize) -> Option<f32>) -> Self {
        let mut levels = Self { values: [(0, 0, 0); MAX_CONTROLS * 2], len: 0 };
        state_levels(state, |id, saved| {
            if let Some(v) = value(id) {
                let current = (v * 10_000.0).round() as u16;
                levels.values[levels.len] = (id as u16, saved, current);
                levels.len += 1;
            }
        });
        levels
    }

    pub fn shown(&self, axis: Axis) -> u16 {
        self.values[..self.len].iter().find(|&&(id, saved, _)| id == axis.id && saved == axis.level)
            .map_or(axis.level, |&(_, _, current)| current)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    pub id: u16,
    pub name: String,
    pub kind: ControlKind,
    /// The normalized output, in ten-thousandths.
    pub level: u16,
    pub y: Option<Axis>,
}

impl Control {
    fn new(id: u16) -> Self {
        Self { id, name: format!("Control {}", id + 1), kind: ControlKind::Fader, level: 0, y: None }
    }

    pub fn outputs(&self) -> impl Iterator<Item = Axis> {
        std::iter::once(Axis { id: self.id, level: self.level }).chain(self.y)
    }

    pub fn set_position(&mut self, [x, y]: [u16; 2]) -> Result<(), &'static str> {
        let axis = self.y.as_mut().ok_or("This control has one axis")?;
        self.level = x.min(10_000);
        axis.level = y.min(10_000);
        Ok(())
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
            let record = record(bytes, version, row)?;
            let level = read_u16(bytes, record.x_at)?;
            let name = std::str::from_utf8(&bytes[record.x_at + 3..bytes.len() - record.rest.len()]).ok()?;
            let y = match record.y {
                Some(axis) => Some(Axis { id: axis.id, level: read_u16(bytes, axis.at)? }),
                None => None,
            };
            let used = |id| id >= next || controls.iter().flat_map(Control::outputs).any(|axis| axis.id == id);
            if used(record.id) || level != record.kind.adjust_level(level) || !valid_name(name)
                || y.is_some_and(|axis| used(axis.id) || axis.id == record.id || axis.level > 10_000)
            {
                return None;
            }
            controls.push(Control { id: record.id, name: name.into(), kind: record.kind, level, y });
            bytes = record.rest;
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
            if self.version >= TYPED {
                state.push(control.kind as u8);
                if let Some(y) = control.y {
                    state.extend(y.id.to_le_bytes());
                    state.extend(y.level.to_le_bytes());
                }
            }
            state.extend(control.level.to_le_bytes());
            state.push(control.name.len() as u8);
            state.extend(control.name.as_bytes());
        }
        state
    }

    pub(crate) fn same_layout(&self, other: &Self) -> bool {
        self.version == other.version && self.next == other.next && self.controls.len() == other.controls.len()
            && self.controls.iter().zip(&other.controls).all(|(a, b)| a.id == b.id && a.name == b.name && a.kind == b.kind && a.y.map(|y| y.id) == b.y.map(|y| y.id))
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

    /// Editable input for a stable output ID. Momentary controls are driven by press/release only.
    pub fn input(&self, id: usize) -> Option<(&Control, Axis)> {
        self.controls.iter().filter(|control| control.kind != ControlKind::Momentary)
            .find_map(|control| control.outputs().find(|axis| usize::from(axis.id) == id).map(|axis| (control, axis)))
    }

    pub fn set_kind(&mut self, id: usize, kind: ControlKind) -> Result<(), &'static str> {
        let control = self.get_mut(id).ok_or("no such surface control")?;
        if control.kind != kind {
            if control.kind == ControlKind::Xy || kind == ControlKind::Xy {
                return Err("Use Add X/Y pad to create a two-axis control");
            }
            control.kind = kind;
            control.level = kind.adjust_level(control.level);
            self.version = self.version.max(TYPED);
        }
        Ok(())
    }

    /// A preset's IDs belong to its source surface. Keep each unambiguously matching local output.
    pub fn apply_preset(&mut self, preset: &Self) -> Result<Vec<u16>, &'static str> {
        if self.controls.len() == preset.controls.len() && self.controls.iter().zip(&preset.controls)
            .all(|(local, incoming)| local.name == incoming.name && local.kind == incoming.kind && local.level == incoming.level
                && local.y.map(|y| y.level) == incoming.y.map(|y| y.level))
        {
            return Ok(Vec::new());
        }
        let mut next = self.next;
        let mut controls = Vec::with_capacity(preset.controls.len());
        for control in &preset.controls {
            let matches = |other: &&Control| other.name == control.name && other.kind == control.kind;
            let mut local = self.controls.iter().filter(matches);
            let same = local.next().filter(|_| local.next().is_none() && preset.controls.iter().filter(matches).count() == 1);
            let mut copy = control.clone();
            if let Some(local) = same {
                copy.id = local.id;
                if let (Some(y), Some(previous)) = (&mut copy.y, local.y) {
                    y.id = previous.id;
                }
            } else {
                copy.id = allocate(&mut next)?;
                if let Some(y) = &mut copy.y {
                    y.id = allocate(&mut next)?;
                }
            }
            controls.push(copy);
        }
        let retired = self.controls.iter().flat_map(Control::outputs).filter(|old|
            !controls.iter().flat_map(Control::outputs).any(|axis| axis.id == old.id)
        ).map(|axis| axis.id).collect();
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

    pub fn can_insert_xy(&self) -> bool {
        self.can_insert() && self.next < OUTPUT_LIMIT - 1
    }

    pub fn insert(&mut self, after: Option<u16>) -> Result<u16, &'static str> {
        self.insert_control(after, false)
    }

    pub fn insert_xy(&mut self, after: Option<u16>) -> Result<u16, &'static str> {
        self.insert_control(after, true)
    }

    fn insert_control(&mut self, after: Option<u16>, xy: bool) -> Result<u16, &'static str> {
        if !self.can_insert() || (xy && !self.can_insert_xy()) {
            return Err("This surface cannot add another control");
        }
        let row = match after {
            Some(id) => self.row(usize::from(id)).ok_or("no such surface control")? + 1,
            None => self.controls.len(),
        };
        let id = allocate(&mut self.next)?;
        let mut control = Control::new(id);
        if xy {
            control.kind = ControlKind::Xy;
            control.level = 5000;
            control.y = Some(Axis { id: allocate(&mut self.next)?, level: 5000 });
            self.version = TWO_AXIS;
        }
        self.controls.insert(row, control);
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

fn allocate(next: &mut u16) -> Result<u16, &'static str> {
    if *next >= OUTPUT_LIMIT {
        return Err("This surface has no unused output IDs");
    }
    let id = *next;
    *next += 1;
    Ok(id)
}

pub fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_NAME_BYTES && !name.chars().any(char::is_control)
}

/// Dynamic layout data can be preserved by older readers but needs a newer engine to play.
pub fn has_dynamic_layout(state: &[u8]) -> bool {
    matches!(state.first().copied(), Some(ORDERED | TYPED | TWO_AXIS))
}

pub fn has_typed_controls(state: &[u8]) -> bool {
    matches!(state.first().copied(), Some(TYPED | TWO_AXIS))
}

pub fn has_xy_layout(state: &[u8]) -> bool {
    state.first() == Some(&TWO_AXIS)
}

/// Earlier editors can only decode layouts with up to eight controls.
pub fn has_expanded_layout(state: &[u8]) -> bool {
    header(state).is_some_and(|(_, _, count, _)| count > 8)
}

fn header(state: &[u8]) -> Option<(u8, u16, usize, &[u8])> {
    let version = *state.first()?;
    match version {
        LEGACY => Some((LEGACY, DEFAULT_COUNT as u16, DEFAULT_COUNT, &state[1..])),
        ORDERED | TYPED | TWO_AXIS => {
            let next = u16::from_le_bytes(state.get(1..3)?.try_into().ok()?);
            let count = usize::from(*state.get(3)?);
            (count <= MAX_CONTROLS && next <= OUTPUT_LIMIT).then_some((version, next, count, &state[4..]))
        }
        _ => None,
    }
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

struct StoredAxis {
    id: u16,
    at: usize,
}

struct Record<'a> {
    id: u16,
    kind: ControlKind,
    x_at: usize,
    y: Option<StoredAxis>,
    rest: &'a [u8],
}

fn record(bytes: &[u8], version: u8, row: usize) -> Option<Record<'_>> {
    let id = if version == LEGACY { row as u16 } else { read_u16(bytes, 0)? };
    let (kind, offset) = match version {
        LEGACY => (ControlKind::Fader, 0),
        ORDERED => (ControlKind::Fader, 2),
        TYPED | TWO_AXIS => (*ControlKind::ALL.get(usize::from(*bytes.get(2)?))?, 3),
        _ => return None,
    };
    let y = if kind == ControlKind::Xy {
        if version != TWO_AXIS {
            return None;
        }
        Some(StoredAxis { id: read_u16(bytes, offset)?, at: offset + 2 })
    } else {
        None
    };
    let x_at = offset + if y.is_some() { 4 } else { 0 };
    let name_len = usize::from(*bytes.get(x_at + 2)?);
    Some(Record { id, kind, x_at, y, rest: bytes.get(x_at + 3 + name_len..)? })
}

/// Visit persisted positions without building a layout on the audio thread.
pub(crate) fn state_levels(state: &[u8], mut visit: impl FnMut(usize, u16)) {
    let Some((version, _, count, mut bytes)) = header(state) else { return };
    for row in 0..count {
        let Some(record) = record(bytes, version, row) else { return };
        if let Some(level) = read_u16(bytes, record.x_at) {
            visit(usize::from(record.id), level);
        }
        if let Some(y) = record.y
            && let Some(level) = read_u16(bytes, y.at)
        {
            visit(usize::from(y.id), level);
        }
        bytes = record.rest;
    }
}

/// Update one saved level without rebuilding the payload or allocating on the audio feeder.
pub(crate) fn set_state_level(state: &mut [u8], output: usize, level: u16) -> bool {
    if level > 10_000 {
        return false;
    }
    let offset = (|| {
        let (version, _, count, mut bytes) = header(state)?;
        for row in 0..count {
            let record = record(bytes, version, row)?;
            let start = state.len() - bytes.len();
            if usize::from(record.id) == output {
                return (record.kind.adjust_level(level) == level).then_some(start + record.x_at);
            }
            if let Some(y) = record.y.filter(|axis| usize::from(axis.id) == output) {
                return Some(start + y.at);
            }
            bytes = record.rest;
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
        self.controls.iter().flat_map(Control::outputs).find(|axis| usize::from(axis.id) == output)
            .map(|axis| f32::from(axis.level) / 10_000.0)
    }

    fn set_control(&mut self, output: usize, level: u16) {
        for control in &mut self.controls {
            if usize::from(control.id) == output {
                control.level = control.kind.adjust_level(level);
                return;
            }
            if let Some(y) = control.y.as_mut().filter(|axis| usize::from(axis.id) == output) {
                y.level = level.min(10_000);
                return;
            }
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
        assert!(Surface::from_state(&[TWO_AXIS + 1]).is_none());
        assert_eq!(surface.control(2), Some(0.7375));
        let mut frames = [0.125, -0.31, 0.0, 1.0];
        surface.process(&mut frames);
        assert_eq!(frames, [0.125, -0.31, 0.0, 1.0]);
    }

    #[test]
    fn xy_layout_round_trips_and_updates_axes_independently() {
        let mut surface = Surface::default();
        let x = surface.insert_xy(Some(0)).unwrap();
        let pad = surface.get_mut(usize::from(x)).unwrap();
        let y = pad.y.unwrap().id;
        assert_ne!(x, y);
        pad.set_position([2500, 7500]).unwrap();
        surface.move_control(x, true).unwrap();
        surface.set_kind(0, ControlKind::Knob).unwrap();
        let mut bytes = surface.state();
        assert!(has_xy_layout(&bytes), "editing another type never downgrades the layout");
        assert_eq!(Surface::from_state(&bytes), Some(surface));
        assert!(set_state_level(&mut bytes, usize::from(y), 1250));
        let changed = Surface::from_state(&bytes).unwrap();
        assert_eq!(changed.control(usize::from(x)), Some(0.25));
        assert_eq!(changed.control(usize::from(y)), Some(0.125));
        bytes[7..9].copy_from_slice(&x.to_le_bytes());
        assert!(Surface::from_state(&bytes).is_none(), "an axis cannot alias the other output");
    }

    #[test]
    fn applying_an_xy_preset_keeps_the_receiving_pads_output_ids() {
        let mut local = Surface::default();
        let x = local.insert_xy(None).unwrap();
        let y = local.get(usize::from(x)).unwrap().y.unwrap().id;
        local.get_mut(usize::from(x)).unwrap().name = "Motion".into();

        let mut preset = Surface::default();
        preset.insert(None).unwrap();
        let incoming_x = preset.insert_xy(None).unwrap();
        let incoming = preset.get_mut(usize::from(incoming_x)).unwrap();
        incoming.name = "Motion".into();
        incoming.set_position([2350, 8300]).unwrap();

        assert_ne!(incoming_x, x);
        assert!(local.apply_preset(&preset).unwrap().is_empty());
        let pad = local.get(usize::from(x)).unwrap();
        assert_eq!(pad.outputs().collect::<Vec<_>>(), [Axis { id: x, level: 2350 }, Axis { id: y, level: 8300 }]);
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
