// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Note connections between members. A connection owns the voices it starts, so removing it
//! can release those voices while other inputs on the same instrument keep playing.

use super::{Member, Node};
use crate::{MidiOutput, NoteLevels, NoteOutput};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NoteRoute {
    pub from: u32,
    pub to: u32,
    /// Stable output ID, or all ports when absent.
    pub source_port: Option<u32>,
}

/// The top bit separates the patch's generated notes from the engine's channel voices.
pub(crate) const ROUTED_NOTE_ID: u32 = 1 << 31;
const MAX_OUTPUT_EVENTS: usize = 4096;
const MAX_HELD: usize = os_model::target::MEMBER_IDS as usize * crate::voices::MAX_VOICES;

struct Voice {
    route: NoteRoute,
    id: u32,
    note: NoteOutput,
    pending_release: Option<u8>,
}

#[derive(Default)]
pub(super) struct Output {
    pub notes: Vec<NoteOutput>,
    pub midi: Vec<MidiOutput>,
}

impl Output {
    fn clear(&mut self) {
        self.notes.clear();
        self.midi.clear();
    }
}

#[derive(Default)]
pub(super) struct Events {
    routes: Vec<NoteRoute>,
    port_indices: Vec<Option<u32>>,
    sources: Vec<u32>,
    output: Output,
    held: Vec<Voice>,
    next_id: u32,
}

impl Events {
    fn instrument(members: &[Member], id: u32) -> Option<&crate::SharedInstrument> {
        members.iter().find_map(|m| match &m.node {
            Node::Inst(inst) if m.id == id => Some(inst),
            _ => None,
        })
    }

    pub(super) fn routes(&self) -> &[NoteRoute] {
        &self.routes
    }

    pub(super) fn configure(&mut self, members: &[Member], routes: &[NoteRoute]) {
        if self.routes == routes {
            return;
        }
        self.output.notes.reserve(MAX_OUTPUT_EVENTS);
        self.output.midi.reserve(MAX_OUTPUT_EVENTS);
        if self.held.capacity() < MAX_HELD {
            self.held.reserve(MAX_HELD - self.held.len());
        }
        self.sources.clear();
        self.port_indices.clear();
        self.port_indices.resize(routes.len(), None);
        for member in members {
            let source = routes.iter().any(|r| r.from == member.id);
            let was_source = self.routes.iter().any(|r| r.from == member.id);
            if !source && !was_source {
                continue;
            }
            if let Node::Inst(inst) = &member.node
                && let Ok(mut inst) = inst.lock()
                && inst.capture_note_output(source)
                && source
            {
                self.sources.push(member.id);
                let ports = inst.note_output_ports();
                for (route, index) in routes.iter().zip(&mut self.port_indices) {
                    if route.from == member.id && let Some(id) = route.source_port {
                        *index = ports.iter().find(|port| port.id == id).map(|port| port.index);
                    }
                }
            }
        }
        for voice in &mut self.held {
            if !routes.contains(&voice.route) {
                voice.pending_release = Some(0);
            }
        }
        self.routes = routes.to_vec();
        self.flush_releases(members);
    }

    pub(super) fn output_for(&mut self, id: u32) -> Option<&mut Output> {
        self.output.clear();
        self.sources.contains(&id).then_some(&mut self.output)
    }

    pub(super) fn dispatch(&mut self, from: u32, frames: usize, members: &[Member]) {
        if frames == 0 || (self.output.notes.is_empty() && self.output.midi.is_empty()) {
            return;
        }
        for (&route, &index) in self.routes.iter().zip(&self.port_indices).filter(|(route, _)| route.from == from) {
            if route.source_port.is_some() && index.is_none() {
                continue;
            }
            let accepts = |port| index.is_none_or(|index| port == index);
            let Some(receiver) = Self::instrument(members, route.to) else { continue };
            let mut receiver = receiver.try_lock().ok();
            if let Some(receiver) = &mut receiver {
                for event in self.output.midi.iter().filter(|event| (event.offset as usize) < frames && accepts(event.port)) {
                    receiver.midi(event.offset, event.bytes);
                }
            }
            for e in &self.output.notes {
                if !accepts(e.port) || e.offset as usize >= frames || e.key > 127 || e.channel > 15 || !e.velocity.is_finite() {
                    continue;
                }
                if e.on && e.velocity > 0.0 {
                    let Some(receiver) = receiver.as_mut().filter(|_| self.held.len() < MAX_HELD) else { continue };
                    let id = self.next_id | ROUTED_NOTE_ID;
                    self.next_id = self.next_id.wrapping_add(1) & !(ROUTED_NOTE_ID | crate::instrument::MIDI_PORT_NOTE_ID);
                    let levels = NoteLevels { channel: e.channel, ..NoteLevels::default() };
                    receiver.scheduled_note_start(e.offset, e.key, e.velocity.clamp(0.0, 1.0), 0.0, levels, id);
                    self.held.push(Voice { route, id, note: *e, pending_release: None });
                } else if let Some(at) = self.held.iter().position(|v|
                    v.route == route && e.releases(&v.note) && v.pending_release.is_none()
                ) {
                    let velocity = (e.velocity.clamp(0.0, 1.0) * 128.0).round() as u8;
                    if let Some(receiver) = receiver.as_mut() {
                        let voice = self.held.remove(at);
                        receiver.scheduled_note_off(e.offset, voice.note.key, Some(velocity), voice.id);
                    } else {
                        self.held[at].pending_release = Some(velocity);
                    }
                }
            }
        }
    }

    pub(super) fn flush_releases(&mut self, members: &[Member]) {
        self.held.retain(|voice| {
            let Some(velocity) = voice.pending_release else { return true };
            let Some(receiver) = Self::instrument(members, voice.route.to) else { return false };
            let Ok(mut receiver) = receiver.try_lock() else { return true };
            receiver.scheduled_note_off(0, voice.note.key, Some(velocity), voice.id);
            false
        });
    }

    pub(super) fn lost_source(&mut self, from: u32, members: &[Member]) {
        self.sources.retain(|&id| id != from);
        for voice in self.held.iter_mut().filter(|v| v.route.from == from) {
            voice.pending_release = Some(0);
        }
        self.flush_releases(members);
    }

    pub(super) fn reset(&mut self, members: &[Member]) {
        for voice in &mut self.held {
            voice.pending_release = Some(0);
        }
        self.flush_releases(members);
        self.output.clear();
    }

    pub(super) fn retire(&mut self, members: &[Member]) {
        self.configure(members, &[]);
        for voice in self.held.drain(..) {
            if let Some(receiver) = Self::instrument(members, voice.route.to)
                && let Ok(mut receiver) = receiver.lock()
            {
                receiver.scheduled_note_off(0, voice.note.key, voice.pending_release, voice.id);
            }
        }
    }
}
