// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::time::{Duration, Instant};

use crate::{app::State, transport::State as TransportState};

const MIXER_SELECTION: u16 = 1;
const MIXER_CONTROLS: u16 = 4;
const TRANSPORT_LEDS: u16 = 256;
const ALL: u16 = MIXER_SELECTION | MIXER_CONTROLS | TRANSPORT_LEDS;
const COALESCE: Duration = Duration::from_millis(50);

#[derive(PartialEq)]
struct Mixer {
    selected: u16,
    // Use bitwise levels so an unchanged malformed imported float never triggers repeated refreshes.
    controls: Vec<(u16, u32, u64, u64, bool)>,
}

impl Mixer {
    fn read(s: &State) -> Self {
        let visible = crate::mixer::inserts(&s.session);
        let controls = s.session.project.mixer.iter().filter(|t| t.index <= visible).map(|t| {
            (t.index, t.id.0, t.volume.unwrap_or(0.8).to_bits(), t.pan.unwrap_or_default().to_bits(), t.enabled)
        }).collect();
        Self { selected: s.selected_mixer, controls }
    }

    fn changes(&self, before: &Self) -> u16 {
        let mut flags = 0;
        if self.selected != before.selected { flags |= MIXER_SELECTION; }
        if self.controls != before.controls { flags |= MIXER_CONTROLS; }
        flags
    }
}

#[derive(PartialEq)]
struct Transport {
    song: bool,
    playback: TransportState,
}

impl Transport {
    fn read(s: &State) -> Self {
        Self { song: s.song_mode(), playback: s.session.transport.state() }
    }
}

/// Keeps only merged flags and the last observed state. The normal script worker owns delivery.
pub(super) struct Watch {
    mixer: Mixer,
    transport: Transport,
    has_output: bool,
    pending: u16,
    due: Option<Instant>,
}

impl Watch {
    pub(super) fn start(s: &State, has_output: bool, now: Instant) -> Self {
        Self { mixer: Mixer::read(s), transport: Transport::read(s), has_output, pending: ALL, due: Some(now + COALESCE) }
    }

    pub(super) fn observe(&mut self, s: &State, has_output: bool, now: Instant) {
        let mixer = Mixer::read(s);
        let transport = Transport::read(s);
        self.pending |= mixer.changes(&self.mixer);
        if transport != self.transport { self.pending |= TRANSPORT_LEDS; }
        if has_output && !self.has_output { self.pending |= ALL; }
        self.mixer = mixer;
        self.transport = transport;
        self.has_output = has_output;
        if self.pending != 0 {
            self.due.get_or_insert(now + COALESCE);
        }
    }

    pub(super) fn rebase_mixer(&mut self, s: &State) {
        self.mixer = Mixer::read(s);
    }

    pub(super) fn rebase_transport(&mut self, s: &State) {
        self.transport = Transport::read(s);
    }

    pub(super) fn take(&mut self, now: Instant) -> u16 {
        if self.due.is_some_and(|due| now >= due) {
            self.due = None;
            std::mem::take(&mut self.pending)
        } else {
            0
        }
    }
}
