// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_model::target::Target;

use super::{Engine, Fx, MixTrack};
use crate::effects::control_surface;

pub(super) fn is_surface(tracks: &[MixTrack], target: Target) -> bool {
    let Target::SlotParam(track, slot, _) = target else { return false };
    tracks.get(usize::from(track)).is_some_and(|track| track.effects.iter().any(|effect|
        effect.slot == usize::from(slot) && matches!(&effect.fx, Fx::Own(_, saved) if saved.name == control_surface::NAME)
    ))
}

impl Engine {
    pub(super) fn is_surface_target(&self, target: Target) -> bool {
        is_surface(&self.tracks, target)
    }

    /// Apply a playback value to the working controller only. Manual settings in the native slot remain intact.
    pub(super) fn surface_value(&mut self, target: Target, value: f64) {
        let Target::SlotParam(track, slot, output) = target else { return };
        let Some(slot) = self.tracks.get_mut(usize::from(track)).and_then(|track|
            track.effects.iter_mut().find(|effect| effect.slot == usize::from(slot))
        ) else { return };
        if let Fx::Own(effect, saved) = &mut slot.fx
            && saved.name == control_surface::NAME
        {
            let level = (value.clamp(0.0, 1.0) * 10_000.0).round_ties_even() as u16;
            effect.set_control(usize::from(output), level);
        }
    }

    /// Working values and their saved baselines for the one surface the interface is watching.
    pub fn surface_levels(&self, owner: u32, track: u16, index: u8) -> Option<control_surface::Levels> {
        let slot = self.tracks.get(usize::from(track))?.effects.iter().find(|slot| slot.slot == usize::from(index))?;
        if let Fx::Own(effect, saved) = &slot.fx
            && saved.id.0 == owner && saved.name == control_surface::NAME
        {
            return Some(control_surface::Levels::of(&saved.state, |id| effect.control(id)));
        }
        None
    }

    pub(super) fn reset_surface_levels(&mut self) {
        for slot in self.tracks.iter_mut().flat_map(|track| &mut track.effects) {
            if let Fx::Own(effect, saved) = &mut slot.fx
                && saved.name == control_surface::NAME
            {
                control_surface::state_levels(&saved.state, |id, level| effect.set_control(id, level));
            }
        }
    }
}
