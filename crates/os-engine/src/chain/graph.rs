// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Stereo audio routes inside a container. The graph runs members once per block in dependency
//! order and aligns paths before summing signals at each destination.

use std::collections::{HashMap, HashSet, VecDeque};

use super::{Member, NoteRoute, events::Events};
use crate::{EffectInput, MAX_HOSTED_AUX_INPUTS};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AudioEndpoint {
    Input,
    /// An auxiliary stereo pair entering the container, numbered from zero after its main pair.
    InputAux(u8),
    Member(u32),
    /// The member's auxiliary input or output, numbered from zero after its main stereo pair.
    MemberAux(u32, u8),
    Output,
    /// A separate stereo pair exposed by the container, numbered from zero after its main pair.
    OutputAux(u8),
}

impl AudioEndpoint {
    pub fn member(self) -> Option<u32> {
        match self {
            Self::Member(id) | Self::MemberAux(id, _) => Some(id),
            Self::Input | Self::InputAux(_) | Self::Output | Self::OutputAux(_) => None,
        }
    }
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
    source_bus: usize,
    dest_bus: usize,
    gain: f32,
    pad: Vec<[f32; 2]>,
    cursor: usize,
}

impl Route {
    fn add(&mut self, source: EffectInput<'_>, sum: &mut [Vec<f32>; 2], delay: u32) {
        let delay = delay as usize;
        if self.pad.len() != delay {
            self.pad.clear();
            self.pad.resize(delay, [0.0; 2]);
            self.cursor = 0;
        }
        let [left, right] = sum;
        for ((l, r), (&a, &b)) in left.iter_mut().zip(right).zip(source.0.iter().zip(source.1)) {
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

#[derive(Clone, Default)]
struct Signal {
    main: [Vec<f32>; 2],
    auxiliary: Vec<f32>,
}

impl Signal {
    fn pair(&self, bus: usize, frames: usize) -> EffectInput<'_> {
        if bus == 0 {
            (&self.main[0], &self.main[1])
        } else {
            let start = (bus - 1) * 2 * frames;
            self.auxiliary[start..start + 2 * frames].split_at(frames)
        }
    }
}

fn zero_block(signal: &mut [Vec<f32>; 2], frames: usize) {
    for channel in signal {
        channel.resize(frames, 0.0);
        channel.fill(0.0);
    }
}

type AuxInputs = Vec<Option<[Vec<f32>; 2]>>;

pub(super) struct Graph {
    ids: Vec<u32>,
    incoming: Vec<Vec<Route>>,
    order: Vec<usize>,
    signals: Vec<Signal>,
    input_buses: Vec<AuxInputs>,
    output_counts: Vec<usize>,
    explicit_key: bool,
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
        let lookup = |endpoint| {
            let (base, bus) = match endpoint {
                AudioEndpoint::InputAux(bus) => (AudioEndpoint::Input, usize::from(bus) + 1),
                AudioEndpoint::MemberAux(id, bus) => (AudioEndpoint::Member(id), usize::from(bus) + 1),
                AudioEndpoint::OutputAux(bus) => (AudioEndpoint::Output, usize::from(bus) + 1),
                other => (other, 0),
            };
            if bus > MAX_HOSTED_AUX_INPUTS {
                return None;
            }
            Some((*indices.get(&base)?, bus))
        };
        let mut edges = HashSet::new();
        let mut cables = HashSet::new();
        let mut incoming = (0..count).map(|_| Vec::new()).collect::<Vec<_>>();
        let mut outgoing = vec![Vec::new(); count];
        let mut input_buses: Vec<AuxInputs> = vec![Vec::new(); count];
        let mut output_counts = vec![0; count];
        let mut explicit_key = false;
        let mut needed = vec![0usize; count];
        for route in routes {
            if matches!(route.from, AudioEndpoint::Output | AudioEndpoint::OutputAux(_))
                || matches!(route.to, AudioEndpoint::Input | AudioEndpoint::InputAux(_))
            {
                return Err("Connect audio from an output to an input");
            }
            if !(0.0..=1.0).contains(&route.gain) {
                return Err("Audio route gain must be between 0% and 100%");
            }
            let (source, source_bus) = lookup(route.from).ok_or("Audio route source is missing")?;
            let (dest, dest_bus) = lookup(route.to).ok_or("Audio route destination is missing")?;
            if !cables.insert((route.from, route.to)) {
                return Err("These audio ports are already connected");
            }
            incoming[dest].push(Route { source, source_bus, dest_bus, gain: route.gain, pad: Vec::new(), cursor: 0 });
            output_counts[source] = output_counts[source].max(source_bus);
            explicit_key |= route.from == AudioEndpoint::InputAux(0);
            if dest_bus > 0 {
                let inputs = &mut input_buses[dest];
                if inputs.len() < dest_bus {
                    inputs.resize_with(dest_bus, || None);
                }
                inputs[dest_bus - 1] = Some([Vec::new(), Vec::new()]);
            }
            if edges.insert((source, dest)) {
                outgoing[source].push(dest);
                needed[dest] += 1;
            }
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
            signals: vec![Signal::default(); count],
            input_buses,
            output_counts,
            explicit_key,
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

    pub(super) fn output_buses(&self) -> usize {
        self.input_buses[self.output].len()
    }

    pub(super) fn has_explicit_key(&self) -> bool {
        self.explicit_key
    }

    pub(super) fn adopt_buffers(&mut self, old: &mut Graph) {
        // Nodes still refer to the same members. Keep the delay history of cables that stayed connected.
        if self.ids != old.ids {
            return;
        }
        std::mem::swap(&mut self.signals, &mut old.signals);
        for (buses, prior) in self.input_buses.iter_mut().zip(&mut old.input_buses) {
            for (input, old_input) in buses.iter_mut().zip(prior) {
                if let (Some(input), Some(old_input)) = (input, old_input) {
                    std::mem::swap(input, old_input);
                }
            }
        }
        for (incoming, old) in self.incoming.iter_mut().zip(&mut old.incoming) {
            for route in incoming {
                if let Some(prior) = old.iter_mut().find(|r|
                    (r.source, r.source_bus, r.dest_bus) == (route.source, route.source_bus, route.dest_bus)
                ) {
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
        inputs: &[Option<EffectInput<'_>>],
        outputs: &mut [f32],
    ) {
        let frames = left.len().min(right.len());
        let auto = crate::engine::auto_bypass::enabled();
        let source = &mut self.signals[0];
        for (signal, input) in source.main.iter_mut().zip([&left[..frames], &right[..frames]]) {
            signal.clear();
            signal.extend_from_slice(input);
        }
        source.auxiliary.resize(self.output_counts[0] * 2 * frames, 0.0);
        source.auxiliary.fill(0.0);
        if frames > 0 {
            for (dest, input) in source.auxiliary.chunks_exact_mut(2 * frames).zip(inputs) {
                if let Some((l, r)) = input {
                    let (left, right) = dest.split_at_mut(frames);
                    let (left_frames, right_frames) = (frames.min(l.len()), frames.min(r.len()));
                    left[..left_frames].copy_from_slice(&l[..left_frames]);
                    right[..right_frames].copy_from_slice(&r[..right_frames]);
                }
            }
        }
        // Keep the existing slot sidechain assignment when a serial container is converted.
        let mut key = if self.explicit_key { None } else { inputs.first().copied().flatten() };
        let keyed = members.iter().position(|member| matches!(member.node, super::Node::Fx(_)));
        for &node in &self.order {
            let mut signal = std::mem::take(&mut self.signals[node]);
            zero_block(&mut signal.main, frames);
            signal.auxiliary.resize(self.output_counts[node] * 2 * frames, 0.0);
            signal.auxiliary.fill(0.0);
            let arrival = self.arrival(node);
            let buses = &mut self.input_buses[node];
            for input in buses.iter_mut().flatten() {
                zero_block(input, frames);
            }
            for route in &mut self.incoming[node] {
                let src = self.signals[route.source].pair(route.source_bus, frames);
                let dst = if route.dest_bus == 0 {
                    &mut signal.main
                } else {
                    buses[route.dest_bus - 1].as_mut().expect("each auxiliary cable has an input buffer")
                };
                route.add(src, dst, arrival - self.leaving[route.source]);
            }
            let mut delay = 0;
            if let Some(member) = members.get_mut(node - 1) {
                let member_key = if keyed == Some(node - 1) { key.take() } else { None };
                let [left, right] = &mut signal.main;
                let mut inputs = [None; MAX_HOSTED_AUX_INPUTS];
                for (slot, buffer) in inputs.iter_mut().zip(buses.iter()) {
                    *slot = buffer.as_ref().map(|pair| (pair[0].as_slice(), pair[1].as_slice()));
                }
                let count = if let Some(legacy_key) = member_key {
                    if inputs[0].is_none() {
                        inputs[0] = Some(legacy_key);
                    }
                    buses.len().max(1)
                } else {
                    buses.len()
                };
                let id = member.id;
                let supplied_notes = member.run(rate, left, right, &inputs[..count], &mut signal.auxiliary, scratch, auto, events.output_for(id));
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
        left[..frames].copy_from_slice(&self.signals[self.output].main[0]);
        right[..frames].copy_from_slice(&self.signals[self.output].main[1]);
        if frames > 0 {
            for (dest, pair) in outputs.chunks_exact_mut(2 * frames).zip(&self.input_buses[self.output]) {
                if let Some([left, right]) = pair {
                    let (l, r) = dest.split_at_mut(frames);
                    l.copy_from_slice(left);
                    r.copy_from_slice(right);
                }
            }
        }
    }
}
