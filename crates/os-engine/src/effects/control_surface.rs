// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Control Surface publishes project-stored values and leaves the insert's audio untouched.

use super::Effect;

pub const NAME: &str = "Lemon Control Surface";
pub const COUNT: usize = 4;
pub const MAX_NAME_BYTES: usize = 80;
const VERSION: u8 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    pub name: String,
    /// The normalized output, in ten-thousandths.
    pub level: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Surface(pub [Control; COUNT]);

impl Default for Surface {
    fn default() -> Self {
        Self(std::array::from_fn(|index| Control { name: format!("Control {}", index + 1), level: 0 }))
    }
}

impl Surface {
    pub fn from_state(mut state: &[u8]) -> Option<Self> {
        let (&version, rest) = state.split_first()?;
        if version != VERSION {
            return None;
        }
        state = rest;
        let mut surface = Self::default();
        for control in &mut surface.0 {
            let (raw, rest) = state.split_at_checked(2)?;
            let level = u16::from_le_bytes(raw.try_into().ok()?);
            let (&len, rest) = rest.split_first()?;
            let (name, rest) = rest.split_at_checked(usize::from(len))?;
            let name = std::str::from_utf8(name).ok()?;
            if level > 10_000 || !valid_name(name) {
                return None;
            }
            *control = Control { name: name.into(), level };
            state = rest;
        }
        state.is_empty().then_some(surface)
    }

    pub fn state(&self) -> Vec<u8> {
        let mut state = vec![VERSION];
        for control in &self.0 {
            state.extend(control.level.to_le_bytes());
            state.push(control.name.len() as u8);
            state.extend(control.name.as_bytes());
        }
        state
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_NAME_BYTES && !name.chars().any(char::is_control)
}

/// Update one saved level without rebuilding the payload or allocating on the audio feeder.
pub(crate) fn set_state_level(state: &mut [u8], output: usize, level: u16) -> bool {
    let Some((version, mut controls)) = state.split_first_mut() else { return false };
    if *version != VERSION || output >= COUNT || level > 10_000 {
        return false;
    }
    for _ in 0..output {
        let Some(&length) = controls.get(2) else { return false };
        let Some(rest) = controls.get_mut(3 + usize::from(length)..) else { return false };
        controls = rest;
    }
    let Some(bytes) = controls.get_mut(..2) else { return false };
    bytes.copy_from_slice(&level.to_le_bytes());
    true
}

impl Effect for Surface {
    fn process(&mut self, _buf: &mut [f32]) {}

    fn control(&self, output: usize) -> Option<f32> {
        self.0.get(output).map(|control| f32::from(control.level) / 10_000.0)
    }

    fn set_control(&mut self, output: usize, level: u16) {
        if let Some(control) = self.0.get_mut(output) {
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
        surface.0[2] = Control { name: "Résonance".into(), level: 7375 };
        let bytes = surface.state();
        assert_eq!(Surface::from_state(&bytes), Some(surface.clone()));
        assert!(Surface::from_state(&bytes[..bytes.len() - 1]).is_none());
        assert!(Surface::from_state(&[VERSION + 1]).is_none());
        assert_eq!(surface.control(2), Some(0.7375));
        let mut frames = [0.125, -0.31, 0.0, 1.0];
        surface.process(&mut frames);
        assert_eq!(frames, [0.125, -0.31, 0.0, 1.0]);
    }
}
