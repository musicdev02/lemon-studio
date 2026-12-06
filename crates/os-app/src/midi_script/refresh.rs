// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::time::{Duration, Instant};

use crate::{app::State, transport::State as TransportState};

use super::ui;

const MIXER_SELECTION: u16 = 1;
const MIXER_CONTROLS: u16 = 4;
const FOCUSED_WINDOW: u16 = 16;
const TRANSPORT_LEDS: u16 = 256;
const PATTERNS: u16 = 2048;
const CHANNEL_RACK: u16 = 4096;
const ALL: u16 = MIXER_SELECTION | MIXER_CONTROLS | TRANSPORT_LEDS;
const COALESCE: Duration = Duration::from_millis(50);

#[derive(PartialEq)]
struct Mixer {
    selected: u16,
    // Use bitwise levels so an unchanged malformed imported float never triggers repeated refreshes.
    controls: Vec<(u16, u32, u64, u64, bool, bool)>,
}

impl Mixer {
    fn read(s: &State) -> Self {
        let visible = crate::mixer::inserts(&s.session);
        let controls = s.session.project.mixer.iter().filter(|t| t.index <= visible).map(|t| {
            (t.index, t.id.0, t.volume.unwrap_or(0.8).to_bits(), t.pan.unwrap_or_default().to_bits(), t.enabled, t.armed)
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
    recording: bool,
    metronome: bool,
}

impl Transport {
    fn read(s: &State) -> Self {
        Self {
            song: s.song_mode(),
            playback: s.session.transport.state(),
            recording: s.session.rec.armed,
            metronome: crate::metronome::on(),
        }
    }
}

#[derive(PartialEq)]
struct Rack {
    selected: usize,
    pattern: u16,
    channels: Vec<(u32, u64, u64, bool, u16)>,
}

impl Rack {
    fn read(s: &State) -> Self {
        let channels = s
            .session
            .project
            .channels
            .iter()
            .map(|c| (c.id.0, c.volume.to_bits(), c.pan.to_bits(), c.enabled, c.mixer_track))
            .collect();
        Self { selected: s.selected_channel, pattern: s.pattern(), channels }
    }

    fn changes(&self, before: &Self) -> u16 {
        let mut flags = 0;
        if self.pattern != before.pattern { flags |= PATTERNS; }
        if self.selected != before.selected || self.channels != before.channels { flags |= CHANNEL_RACK; }
        flags
    }
}

/// Keeps only merged flags and the last observed state. The normal script worker owns delivery.
pub(super) struct Watch {
    mixer: Mixer,
    transport: Transport,
    rack: Rack,
    ui: ui::Snapshot,
    has_output: bool,
    pending: u16,
    due: Option<Instant>,
}

impl Watch {
    pub(super) fn start(s: &State, has_output: bool, now: Instant) -> Self {
        Self {
            mixer: Mixer::read(s),
            transport: Transport::read(s),
            rack: Rack::read(s),
            ui: ui::Snapshot::take(s),
            has_output,
            pending: ALL,
            due: Some(now + COALESCE),
        }
    }

    pub(super) fn observe(&mut self, s: &State, has_output: bool, now: Instant) {
        let mixer = Mixer::read(s);
        let transport = Transport::read(s);
        let rack = Rack::read(s);
        let ui = ui::Snapshot::take(s);
        self.pending |= mixer.changes(&self.mixer);
        self.pending |= rack.changes(&self.rack);
        if transport != self.transport { self.pending |= TRANSPORT_LEDS; }
        if ui != self.ui { self.pending |= FOCUSED_WINDOW; }
        if has_output && !self.has_output { self.pending |= ALL; }
        self.mixer = mixer;
        self.transport = transport;
        self.rack = rack;
        self.ui = ui;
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

    pub(super) fn rebase_rack(&mut self, s: &State) {
        self.rack = Rack::read(s);
    }

    pub(super) fn rebase_ui(&mut self, s: &State) {
        self.ui = ui::Snapshot::take(s);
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
