// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Stereo audio routes inside a container. The graph runs members once per block in dependency
//! order and aligns paths before summing signals at each destination.

use std::collections::{HashMap, HashSet, VecDeque};

use super::{Member, NoteRoute, events::Events};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioEndpoint {
    Input,
    Member(u32),
    Output,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioRoute {
    pub from: AudioEndpoint,
    pub to: AudioEndpoint,
    pub gain: f32,
}

pub fn validate_audio_routes(ids: &[u32], routes: &[AudioRoute]) -> Result<(), &'static str> {
    Graph::new(ids, routes, &[]).map(|_| ())
}

struct Route {
    source: usize,
    gain: f32,
    pad: Vec<[f32; 2]>,
    cursor: usize,
}

impl Route {
    fn add(&mut self, source: &[Vec<f32>; 2], sum: &mut [Vec<f32>; 2], delay: u32) {
        let delay = delay as usize;
        if self.pad.len() != delay {
            self.pad.clear();
            self.pad.resize(delay, [0.0; 2]);
            self.cursor = 0;
        }
        let [left, right] = sum;
        for ((l, r), (&a, &b)) in left.iter_mut().zip(right).zip(source[0].iter().zip(&source[1])) {
            let mut samples = [a, b];
            if delay > 0 {
                std::mem::swap(&mut self.pad[self.cursor], &mut samples);
                self.cursor += 1;
                if self.cursor == delay {
                    self.cursor = 0;
                }
            }
            *l += samples[0] * self.gain;
            *r += samples[1] * self.gain;
        }
    }
}

pub(super) struct Graph {
    ids: Vec<u32>,
    incoming: Vec<Vec<Route>>,
    order: Vec<usize>,
    signals: Vec<[Vec<f32>; 2]>,
    leaving: Vec<u32>,
    output: usize,
}

impl Graph {
    pub(super) fn new(ids: &[u32], routes: &[AudioRoute], notes: &[NoteRoute]) -> Result<Self, &'static str> {
        // Vertices 0 and output are the container's audio ports. Other vertices follow member
        // order in the container so dependencies with no link between them have a stable order.
        let output = ids.len() + 1;
        let mut indices = HashMap::from([(AudioEndpoint::Input, 0), (AudioEndpoint::Output, output)]);
        for (i, &id) in ids.iter().enumerate() {
            if id == 0 {
                return Err("Container member IDs must be positive");
            }
            if indices.insert(AudioEndpoint::Member(id), i + 1).is_some() {
                return Err("Container member IDs must be unique");
            }
        }
        let count = output + 1;
        let mut edges = HashSet::new();
        let mut incoming = (0..count).map(|_| Vec::new()).collect::<Vec<_>>();
        let mut outgoing = vec![Vec::new(); count];
        let mut needed = vec![0usize; count];
        for route in routes {
            if route.from == AudioEndpoint::Output || route.to == AudioEndpoint::Input {
                return Err("Connect audio from an output to an input");
            }
            if !(0.0..=1.0).contains(&route.gain) {
                return Err("Audio route gain must be between 0% and 100%");
            }
            let source = *indices.get(&route.from).ok_or("Audio route source is missing")?;
            let dest = *indices.get(&route.to).ok_or("Audio route destination is missing")?;
            if !edges.insert((source, dest)) {
                return Err("These audio ports are already connected");
            }
            incoming[dest].push(Route { source, gain: route.gain, pad: Vec::new(), cursor: 0 });
            outgoing[source].push(dest);
            needed[dest] += 1;
        }
        let mut note_edges = HashSet::new();
        for route in notes {
            let source = *indices.get(&AudioEndpoint::Member(route.from)).ok_or("Note source is missing")?;
            let dest = *indices.get(&AudioEndpoint::Member(route.to)).ok_or("Note destination is missing")?;
            if !note_edges.insert((source, dest)) {
                return Err("These note ports are already connected");
            }
            if edges.insert((source, dest)) {
                outgoing[source].push(dest);
                needed[dest] += 1;
            }
        }
        let mut ready = (0..count).filter(|&i| needed[i] == 0).collect::<VecDeque<_>>();
        let mut order = Vec::with_capacity(count);
        while let Some(src) = ready.pop_front() {
            if src != 0 {
                order.push(src);
            }
            for &dest in &outgoing[src] {
                needed[dest] -= 1;
                if needed[dest] == 0 {
                    ready.push_back(dest);
                }
            }
        }
        if order.len() + 1 != count {
            return Err("These container connections would create feedback");
        }
        Ok(Self {
            ids: ids.to_vec(),
            incoming,
            order,
            signals: vec![[Vec::new(), Vec::new()]; count],
            leaving: vec![0; count],
            output,
        })
    }

    fn arrival(&self, node: usize) -> u32 {
        self.incoming[node].iter().map(|route| self.leaving[route.source]).max().unwrap_or(0)
    }

    pub(super) fn measure(&mut self, members: &[Member]) {
        for &node in &self.order {
            let delay = members.get(node - 1).map_or(0, |member| member.delay);
            self.leaving[node] = self.arrival(node).saturating_add(delay);
        }
    }

    pub(super) fn delay(&self) -> u32 {
        self.leaving[self.output]
    }

    pub(super) fn adopt_buffers(&mut self, old: &mut Graph) {
        // Nodes still refer to the same members. Keep the delay history of cables that stayed connected.
        if self.ids != old.ids {
            return;
        }
        std::mem::swap(&mut self.signals, &mut old.signals);
        for (incoming, old) in self.incoming.iter_mut().zip(&mut old.incoming) {
            for route in incoming {
                if let Some(prior) = old.iter_mut().find(|r| r.source == route.source) {
                    route.pad = std::mem::take(&mut prior.pad);
                    route.cursor = prior.cursor;
                }
            }
        }
    }

    pub(super) fn reset(&mut self) {
        for route in self.incoming.iter_mut().flatten() {
            route.pad.fill([0.0; 2]);
            route.cursor = 0;
        }
    }

    pub(super) fn run(
        &mut self,
        members: &mut [Member],
        scratch: &mut [Vec<f32>; 2],
        events: &mut Events,
        rate: u32,
        left: &mut [f32],
        right: &mut [f32],
        mut key: Option<(&[f32], &[f32])>,
    ) {
        let frames = left.len().min(right.len());
        let auto = crate::engine::auto_bypass::enabled();
        for (signal, input) in self.signals[0].iter_mut().zip([&left[..frames], &right[..frames]]) {
            signal.clear();
            signal.extend_from_slice(input);
        }
        // Keep the existing slot sidechain assignment when a serial container is converted.
        let keyed = members.iter().position(|member| matches!(member.node, super::Node::Fx(_)));
        for &node in &self.order {
            let mut signal = std::mem::take(&mut self.signals[node]);
            for channel in &mut signal {
                channel.resize(frames, 0.0);
                channel.fill(0.0);
            }
            let arrival = self.arrival(node);
            for route in &mut self.incoming[node] {
                route.add(&self.signals[route.source], &mut signal, arrival - self.leaving[route.source]);
            }
            let mut delay = 0;
            if let Some(member) = members.get_mut(node - 1) {
                let member_key = if keyed == Some(node - 1) { key.take() } else { None };
                let [left, right] = &mut signal;
                let id = member.id;
                let supplied_notes = member.run(rate, left, right, member_key, scratch, auto, events.output_for(id));
                delay = member.delay;
                if supplied_notes == Some(false) {
                    events.lost_source(id, members);
                } else {
                    events.dispatch(id, frames, members);
                }
            }
            self.leaving[node] = arrival.saturating_add(delay);
            self.signals[node] = signal;
        }
        left[..frames].copy_from_slice(&self.signals[self.output][0]);
        right[..frames].copy_from_slice(&self.signals[self.output][1]);
    }
}
