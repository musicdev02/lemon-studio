// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use os_engine::Engine;
use os_engine::effects::control_surface::Levels;

use super::QUEUE_TICKS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceFrame {
    pub generation: u64,
    pub owner: u32,
    pub levels: Levels,
}

struct Queued {
    stream: u64,
    frame: u64,
    value: SurfaceFrame,
}

/// Only the open editor asks for readback. The feeder and UI share the history; the device callback never accesses it.
#[derive(Default)]
pub(super) struct Readback {
    place: AtomicU64,
    pending: Mutex<VecDeque<Queued>>,
}

impl Readback {
    pub(super) fn watch(&self, surface: Option<(u32, u16, u8)>) {
        let place = surface.map_or(0, |(owner, track, slot)| (u64::from(owner) << 32) | (u64::from(track) << 8) | u64::from(slot));
        if self.place.load(Ordering::Relaxed) != place && let Ok(mut pending) = self.pending.lock() {
            pending.clear();
            self.place.store(place, Ordering::Relaxed);
        }
    }

    pub(super) fn capture(&self, engine: &Engine, generation: u64, stream: u64, frame: u64) {
        let place = self.place.load(Ordering::Relaxed);
        if place == 0 {
            return;
        }
        let Ok(mut pending) = self.pending.try_lock() else { return };
        if self.place.load(Ordering::Relaxed) != place {
            return;
        }
        let owner = (place >> 32) as u32;
        let Some(levels) = engine.surface_levels(owner, (place >> 8) as u16, place as u8) else { return };
        let value = SurfaceFrame { generation, owner, levels };
        if pending.back().is_some_and(|last| last.stream == stream && last.value == value) {
            return;
        }
        if pending.len() == QUEUE_TICKS {
            pending.pop_front();
        }
        pending.push_back(Queued { stream, frame, value });
    }

    pub(super) fn heard(&self, owner: u32, generation: u64, stream: u64, frame: u64) -> Option<SurfaceFrame> {
        let Ok(mut pending) = self.pending.lock() else { return None };
        let index = pending.iter().rposition(|p|
            p.value.owner == owner && p.value.generation == generation && p.stream == stream && p.frame <= frame
        )?;
        pending.drain(..index);
        pending.front().map(|p| p.value)
    }
}
