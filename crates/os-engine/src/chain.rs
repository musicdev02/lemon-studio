// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! A container's serial chain (Lemon Studio's Patcher, slices 1 and 3): one mixer slot effect, or one channel's
//! instrument, that runs other plugins in order, each with its own wet and dry levels. A member is an effect, which
//! works on what the members before it put out, or an instrument (in a channel's container), which plays the channel's
//! notes and puts out its own sound in place of its input. A member's dry part waits for the delay that member reports,
//! so the two parts meet in time, and the chain reports the sum of its members' delays to the mixer's delay
//! compensation. Tempo, transport and reset reach every member; the slot's sidechain input reaches the first member
//! only; the channel's notes, controllers, voicing and mod X / Y reach every instrument member, while its volume and pan
//! stay the engine's, on the chain's output. Automation and controller links reach a member as the container's
//! parameters: the member's id and an item packed in the parameter index (`os_model::target::member_item`), the item a
//! parameter of the member's plugin or the member's wet or dry level. An effect member with its own Auto-bypass when
//! silent on is passed by while it hears and puts out silence, as a slot's effect is.
// spec: plugins/patcher/README.md Â§3.2, Â§3.3, Â§4 slices 1 and 3, Â§4.2, Â§4.4; audio/mixer.md "An effect slot";
// audio/delay-compensation.md

use std::collections::VecDeque;

mod graph;
pub use graph::{AudioEndpoint, AudioRoute, validate_audio_routes};
mod macros;
pub use macros::{MACRO_COUNT, MAX_MACRO_LINKS, MacroControl, MacroLink, validate_macros};
mod events;
pub use events::NoteRoute;
pub(crate) use events::ROUTED_NOTE_ID;

use os_model::target::{member_of, MEMBER_DRY, MEMBER_WET};

use crate::engine::auto_bypass::{self, Quiet};
use crate::instrument::{ChannelLevels, ChannelVoicing, EffectInput, HostedEffect, Instrument, NoteLevels, SharedEffect, SharedInstrument, TransportInfo};

/// What a member plays: an effect on the chain's signal, or an instrument whose sound takes the signal's place.
#[derive(Clone)]
pub enum Node {
    Fx(SharedEffect),
    Inst(SharedInstrument),
}

/// One plugin of the chain: its id in the container, its levels (the output is `wet` times the plugin's output plus
/// `dry` times the member's input) and the line its dry part waits in.
pub struct Member {
    pub id: u32,
    pub node: Node,
    pub wet: f32,
    pub dry: f32,
    /// Its own Auto-bypass when silent (Lemon Studio's design, spec: plugins/patcher/README.md §4.5): an effect member
    /// that has heard and put out silence for the hosted hold is not run, as a slot's effect is not (audio/
    /// auto-bypass.md). An instrument member's switch is kept, not acted on (the channel's acts on the whole chain).
    pub smart: bool,
    /// How long the member has heard and put out silence.
    quiet: Quiet,
    /// The delay the plugin reported after its last block, and the dry part's line as long as that.
    delay: u32,
    line: [VecDeque<f32>; 2],
}

impl Member {
    /// An effect member.
    pub fn new(id: u32, fx: SharedEffect, wet: f32, dry: f32) -> Member {
        Member::of(id, Node::Fx(fx), wet, dry)
    }

    /// An instrument member (a channel's container): it plays the channel's notes.
    pub fn instrument(id: u32, inst: SharedInstrument, wet: f32, dry: f32) -> Member {
        Member::of(id, Node::Inst(inst), wet, dry)
    }

    fn of(id: u32, node: Node, wet: f32, dry: f32) -> Member {
        Member { id, node, wet, dry, smart: false, quiet: Quiet::default(), delay: 0, line: [VecDeque::new(), VecDeque::new()] }
    }

    /// The member with its Auto-bypass when silent switched on (`smart`) or off.
    pub fn with_smart(mut self, smart: bool) -> Member {
        self.smart = smart;
        self
    }

    /// Whether the member's input reaches its output beside the plugin.
    fn blends(&self) -> bool {
        self.dry != 0.0 || self.wet != 1.0
    }

    /// The dry line takes `delay` samples, empty (a new delay, or a reset).
    fn set_delay(&mut self, delay: u32) {
        self.delay = delay;
        for l in &mut self.line {
            l.clear();
            l.resize(delay as usize, 0.0);
        }
    }

    fn run(
        &mut self, rate: u32, left: &mut [f32], right: &mut [f32],
        inputs: &[Option<EffectInput<'_>>], auxiliary: &mut [f32], scratch: &mut [Vec<f32>; 2], auto: bool,
        generated: Option<&mut events::Output>,
    ) -> Option<bool> {
        let n = left.len().min(right.len());
        // Auto-bypass when silent: an effect member that has heard and put out silence for the hold passes its
        // silent input on without running (its dry line holds silence by then: the hold covers its delay).
        let smart = self.smart && auto && matches!(self.node, Node::Fx(_));
        let quiet_in = smart && auto_bypass::silent(&left[..n]) && auto_bypass::silent(&right[..n])
            && inputs.iter().flatten().all(|(l, r)| auto_bypass::silent(l) && auto_bypass::silent(r));
        let effect = if let Node::Fx(fx) = &self.node { fx.try_lock().ok() } else { None };
        if smart && self.quiet.skip(quiet_in, Some(auto_bypass::hold_frames(auto_bypass::HOSTED_HOLD, rate, self.delay)))
            && !effect.as_ref().is_some_and(|fx| fx.process_requested_fx())
        {
            return None;
        }
        let blend = self.blends();
        if blend {
            for (d, src) in scratch.iter_mut().zip([&left[..n], &right[..n]]) {
                d.clear();
                d.extend_from_slice(src);
            }
        }
        // A member still busy elsewhere passes the block through (as a busy slot does); a busy instrument is silent.
        let mut ran = true;
        let mut supplied_notes = None;
        let delay = match (&self.node, effect) {
            (Node::Fx(_), Some(mut fx)) => {
                let capacity = auxiliary.len().min(fx.extra_outputs_fx().saturating_mul(2 * n));
                if inputs.len() > 1 || capacity > 0 {
                    ran = fx.process_fx_buses(rate, &mut left[..n], &mut right[..n], inputs, &mut auxiliary[..capacity]);
                    if !ran {
                        auxiliary.fill(0.0);
                    }
                } else if let Some(key) = inputs.first().copied().flatten() {
                    fx.process_fx_keyed(rate, &mut left[..n], &mut right[..n], key);
                } else {
                    fx.process_fx(rate, &mut left[..n], &mut right[..n]);
                }
                fx.reported_delay_fx()
            }
            (Node::Fx(_), None) => {
                ran = false;
                self.delay
            }
            (Node::Inst(inst), _) => match inst.try_lock() {
                Ok(mut i) => {
                    let capacity = auxiliary.len().min(i.extra_outputs().saturating_mul(2 * n));
                    if capacity > 0 {
                        i.process_extra(rate, &mut left[..n], &mut right[..n], &mut auxiliary[..capacity]);
                    } else {
                        i.process(rate, &mut left[..n], &mut right[..n]);
                    }
                    if let Some(events) = generated {
                        i.drain_midi_output(&mut events.midi);
                        supplied_notes = Some(i.drain_note_output(&mut events.notes));
                    }
                    i.reported_delay()
                }
                Err(_) => {
                    left[..n].fill(0.0);
                    right[..n].fill(0.0);
                    self.delay
                }
            },
        };
        if delay != self.delay {
            self.set_delay(delay);
        }
        if smart {
            // A busy effect passed the block through: not counted as silence it made.
            self.quiet.note(ran && quiet_in && auto_bypass::silent(&left[..n]) && auto_bypass::silent(&right[..n])
                && auto_bypass::silent(auxiliary), n);
        }
        for sample in auxiliary {
            *sample *= self.wet;
        }
        if !blend {
            return supplied_notes;
        }
        for (c, out) in [&mut left[..n], &mut right[..n]].into_iter().enumerate() {
            let line = &mut self.line[c];
            for (o, &x) in out.iter_mut().zip(&scratch[c]) {
                let late = if self.delay == 0 {
                    x
                } else {
                    line.push_back(x);
                    line.pop_front().unwrap_or(0.0)
                };
                *o = *o * self.wet + late * self.dry;
            }
        }
        supplied_notes
    }

    fn measure_delay(&mut self) {
        let delay = match &self.node {
            Node::Fx(fx) => fx.try_lock().ok().map(|fx| fx.reported_delay_fx()),
            Node::Inst(inst) => inst.try_lock().ok().map(|inst| inst.reported_delay()),
        };
        if let Some(delay) = delay.filter(|&delay| self.delay != delay) {
            self.set_delay(delay);
        }
    }

    /// A parameter value for the member's plugin (a busy plugin misses it, as a busy slot's does).
    fn param(&self, offset: u32, index: u32, value: f64) -> bool {
        match &self.node {
            Node::Fx(fx) => fx.try_lock().map(|mut fx| fx.param_fx(offset, index, value)).is_ok(),
            Node::Inst(inst) => inst.try_lock().map(|mut inst| inst.param(offset, index, value)).is_ok(),
        }
    }

    fn tick_params(&self) -> bool {
        match &self.node {
            Node::Fx(fx) => fx.try_lock().is_ok_and(|fx| fx.tick_params_fx()),
            Node::Inst(inst) => inst.try_lock().is_ok_and(|i| i.tick_params()),
        }
    }

    fn param_range(&self, index: usize) -> Option<(f64, f64)> {
        match &self.node {
            Node::Fx(fx) => fx.try_lock().ok()?.param_range_fx(index),
            Node::Inst(inst) => inst.try_lock().ok()?.param_range(index),
        }
    }
}

/// The chain: its members in order, the buffers one block's dry parts are kept in, and whether its last block put
/// out sound (an instrument container keeps its effects' tails playing while it does).
#[derive(Default)]
pub struct Chain {
    pub members: Vec<Member>,
    dry: [Vec<f32>; 2],
    graph: Option<graph::Graph>,
    events: events::Events,
    note_inputs: Option<Vec<u32>>,
    macros: Vec<MacroControl>,
    macro_levels: [f32; MACRO_COUNT],
    macro_pending: Vec<(u16, f64)>,
    sounding: bool,
}

/// Below this, a block's output is taken as silence (`Chain::active`).
const QUIET: f32 = 1e-5;

impl Chain {
    pub fn new(members: Vec<Member>) -> Chain {
        Chain { members, ..Self::default() }
    }

    /// Route stereo audio between members by ID. No explicit routes means the historical serial stack.
    /// Invalid routes are rejected before the playing chain is changed.
    pub fn set_audio_routes(&mut self, routes: Option<&[AudioRoute]>) -> Result<(), &'static str> {
        let notes = self.events.routes().to_vec();
        self.set_graph(routes, &notes)
    }

    /// Apply both routing layers after validating their combined dependency graph.
    pub fn set_graph(&mut self, audio: Option<&[AudioRoute]>, notes: &[NoteRoute]) -> Result<(), &'static str> {
        let ids: Vec<_> = self.members.iter().map(|m| m.id).collect();
        let is_instrument = |id| self.members.iter().any(|m| m.id == id && matches!(m.node, Node::Inst(_)));
        if notes.iter().any(|r| !is_instrument(r.from) || !is_instrument(r.to)) {
            return Err("Connect note routes between instrument members");
        }
        let mut graph = make_graph(&ids, audio, notes)?;
        if let Some(g) = graph.as_mut() {
            for m in &mut self.members {
                m.measure_delay();
            }
            g.measure(&self.members);
            if let Some(old) = self.graph.as_mut() {
                g.adopt_buffers(old);
            }
        }
        self.events.configure(&self.members, notes);
        self.graph = graph;
        Ok(())
    }

    /// Select the stable member IDs that receive new notes. A missing list uses the serial stack's
    /// default of triggering every instrument. Note releases still reach previously triggered voices.
    pub fn set_note_inputs(&mut self, members: Option<&[u32]>) {
        self.note_inputs = members.map(<[u32]>::to_vec);
    }

    /// Retire a patch before its member instances are moved into a replacement patch.
    pub fn retire_note_routes(&mut self) {
        self.events.retire(&self.members);
    }

    /// Change the macro layout, keeping unchanged controls at their playing values.
    pub fn set_macros(&mut self, controls: &[MacroControl]) {
        if self.macros == controls {
            return;
        }
        // The session validates against the saved members, some of which may be unavailable on this machine.
        let saved_members: Vec<_> = controls.iter().flat_map(|m| m.links.iter().map(|l| l.member)).collect();
        if validate_macros(&saved_members, controls).is_err() {
            return;
        }
        self.macro_pending.reserve(MAX_MACRO_LINKS * 2);
        let before = std::mem::take(&mut self.macros);
        for link in before.iter().flat_map(|m| &m.links) {
            let still_connected = controls.iter().flat_map(|m| &m.links)
                .any(|l| (l.member, l.item) == (link.member, link.item));
            if !still_connected {
                Self::queue_macro_value(&mut self.macro_pending, link.index(), f64::from(link.restore));
            }
        }
        for control in controls {
            let old = before.iter().find(|m| m.id == control.id);
            let level = &mut self.macro_levels[usize::from(control.id)];
            let moved = old.is_none_or(|m| m.value != control.value);
            if moved {
                *level = control.value;
            }
            let level = *level;
            for &link in &control.links {
                if moved || old.is_none_or(|m| !m.links.contains(&link)) {
                    Self::queue_macro_value(&mut self.macro_pending, link.index(), link.value(level));
                }
            }
        }
        self.macros = controls.to_vec();
        self.apply_macro_pending();
    }

    pub fn macro_level(&self, id: u8) -> Option<f32> {
        self.macros.iter().any(|m| m.id == id).then(|| self.macro_levels[usize::from(id)])
    }

    fn queue_macro_value(pending: &mut Vec<(u16, f64)>, index: u16, value: f64) {
        if let Some(write) = pending.iter_mut().find(|w| w.0 == index) {
            write.1 = value;
        } else {
            pending.push((index, value));
        }
    }

    fn apply_macro_pending(&mut self) {
        self.macro_pending.retain(|&(target, value)| !Self::set_member_param(&mut self.members, 0, target, value));
    }

    /// Member `i`'s levels (a change in the container's list).
    pub fn set_levels(&mut self, i: usize, wet: f32, dry: f32) {
        if let Some(m) = self.members.get_mut(i) {
            let driven = |item| self.macros.iter().flat_map(|macro_control| &macro_control.links)
                .any(|link| (link.member, link.item) == (m.id, item));
            if !driven(MEMBER_WET) {
                m.wet = wet;
            }
            if !driven(MEMBER_DRY) {
                m.dry = dry;
            }
        }
    }

    /// Member `i`'s Auto-bypass when silent (a change in the container's list); switched off, it runs again at once.
    pub fn set_smart(&mut self, i: usize, smart: bool) {
        if let Some(m) = self.members.get_mut(i).filter(|m| m.smart != smart) {
            m.smart = smart;
            m.quiet = Quiet::default();
        }
    }

    /// The member and item that parameter `index` of the container names.
    fn item(&self, index: u32) -> Option<(&Member, u16)> {
        let (id, item) = member_of(u16::try_from(index).ok()?)?;
        Some((self.members.iter().find(|m| m.id == id)?, item))
    }

    /// The instrument members' plugins that are not busy elsewhere, for the channel's notes and settings.
    fn instruments(&self, selection: Option<&[u32]>, mut f: impl FnMut(&mut dyn Instrument)) {
        for m in &self.members {
            if selection.is_some_and(|ids| !ids.contains(&m.id)) {
                continue;
            }
            if let Node::Inst(inst) = &m.node {
                if let Ok(mut i) = inst.try_lock() {
                    f(&mut *i);
                }
            }
        }
    }

    fn run(&mut self, rate: u32, left: &mut [f32], right: &mut [f32], inputs: &[Option<EffectInput<'_>>], outputs: &mut [f32]) {
        self.apply_macro_pending();
        self.events.flush_releases(&self.members);
        outputs.fill(0.0);
        if let Some(graph) = self.graph.as_mut() {
            return graph.run(&mut self.members, &mut self.dry, &mut self.events, rate, left, right, inputs, outputs);
        }
        let auto = auto_bypass::enabled();
        let mut key = inputs.first().copied().flatten();
        for member in &mut self.members {
            // The sidechain input is the first effect's, run or not.
            let k = if matches!(member.node, Node::Fx(_)) { key.take() } else { None };
            let _ = member.run(rate, left, right, &[k], &mut [], &mut self.dry, auto, None);
        }
    }

    /// A member's parameter goes to its plugin; its wet and dry levels are set here, for the whole of the next block.
    fn set_param(&mut self, offset: u32, index: u32, value: f64) {
        let Ok(index) = u16::try_from(index) else { return };
        if let Some(control) = self.macros.iter().find(|m| u16::from(m.id) == index) {
            let level = value.clamp(0.0, 1.0) as f32;
            self.macro_levels[usize::from(control.id)] = level;
            for &link in &control.links {
                let index = link.index();
                let value = link.value(level);
                let sent = Self::set_member_param(&mut self.members, offset, index, value);
                self.macro_pending.retain(|w| w.0 != index);
                if !sent {
                    self.macro_pending.push((index, value));
                }
            }
            return;
        }
        Self::set_member_param(&mut self.members, offset, index, value);
    }

    fn set_member_param(members: &mut [Member], offset: u32, index: u16, value: f64) -> bool {
        let Some((id, item)) = member_of(index) else { return true };
        let Some(m) = members.iter_mut().find(|m| m.id == id) else { return true };
        let level = value.clamp(0.0, 1.0) as f32;
        match item {
            MEMBER_WET => m.wet = level,
            MEMBER_DRY => m.dry = level,
            k => return m.param(offset, u32::from(k), value),
        }
        true
    }

    /// Each member's plugin takes its parameters as it would in a slot or channel; the levels take events.
    fn ticks_at(&self, index: u32) -> bool {
        if let Some(control) = self.macros.iter().find(|m| u32::from(m.id) == index) {
            return control.links.iter().any(|link| self.ticks_at(u32::from(link.index())));
        }
        match self.item(index) {
            Some((m, k)) if k < MEMBER_WET => m.tick_params(),
            _ => false,
        }
    }

    fn range(&self, index: usize) -> Option<(f64, f64)> {
        if self.macros.iter().any(|m| usize::from(m.id) == index) {
            return Some((0.0, 1.0));
        }
        let (m, k) = self.item(u32::try_from(index).ok()?)?;
        if k >= MEMBER_WET {
            return Some((0.0, 1.0));
        }
        m.param_range(usize::from(k))
    }

    fn reset_all(&mut self) {
        for m in &mut self.members {
            match &m.node {
                Node::Fx(fx) => {
                    if let Ok(mut fx) = fx.try_lock() {
                        fx.reset_fx();
                    }
                }
                Node::Inst(inst) => {
                    if let Ok(mut i) = inst.try_lock() {
                        i.reset();
                    }
                }
            }
            let d = m.delay;
            m.set_delay(d);
            m.quiet = Quiet::default();
        }
        if let Some(graph) = self.graph.as_mut() {
            graph.reset();
        }
        for control in &self.macros {
            let level = self.macro_levels[usize::from(control.id)];
            for &link in &control.links {
                Self::queue_macro_value(&mut self.macro_pending, link.index(), link.value(level));
            }
        }
        self.events.reset(&self.members);
        self.sounding = false;
    }

    fn transport_all(&self, info: &TransportInfo) {
        for m in &self.members {
            match &m.node {
                Node::Fx(fx) => {
                    if let Ok(mut fx) = fx.try_lock() {
                        fx.transport_fx(info);
                    }
                }
                Node::Inst(inst) => {
                    if let Ok(mut i) = inst.try_lock() {
                        i.transport(info);
                    }
                }
            }
        }
    }

    /// Delay of the longest audio path to the output, or the sum of the serial members' delays.
    fn delay(&self) -> u32 {
        self.graph.as_ref().map_or_else(|| self.members.iter().map(|m| m.delay).fold(0, u32::saturating_add), graph::Graph::delay)
    }

    fn output_buses(&self) -> usize {
        self.graph.as_ref().map_or(0, graph::Graph::output_buses)
    }
}

/// Validate saved routes without creating any plugin instances.
pub fn validate_graph(ids: &[u32], audio: Option<&[AudioRoute]>, notes: &[NoteRoute]) -> Result<(), &'static str> {
    make_graph(ids, audio, notes).map(|_| ())
}

fn make_graph(ids: &[u32], audio: Option<&[AudioRoute]>, notes: &[NoteRoute]) -> Result<Option<graph::Graph>, &'static str> {
    if let Some(routes) = audio {
        return graph::Graph::new(ids, routes, notes).map(Some);
    }
    if notes.is_empty() {
        return Ok(None);
    }
    let serial = serial_audio_routes(ids.iter().copied());
    graph::Graph::new(ids, &serial, notes).map(Some)
}

pub fn serial_audio_routes(ids: impl IntoIterator<Item = u32>) -> Vec<AudioRoute> {
    let mut from = AudioEndpoint::Input;
    ids.into_iter().map(AudioEndpoint::Member).chain([AudioEndpoint::Output]).map(|to| {
        let route = AudioRoute { from, to, gain: 1.0 };
        from = to;
        route
    }).collect()
}

impl HostedEffect for Chain {
    fn process_fx(&mut self, rate: u32, left: &mut [f32], right: &mut [f32]) {
        self.run(rate, left, right, &[], &mut []);
    }

    fn process_fx_keyed(&mut self, rate: u32, left: &mut [f32], right: &mut [f32], key: (&[f32], &[f32])) {
        self.run(rate, left, right, &[Some(key)], &mut []);
    }

    fn key_from_main_fx(&self) -> bool {
        self.graph.as_ref().is_none_or(|graph| !graph.has_explicit_key())
    }

    fn extra_outputs_fx(&self) -> usize {
        self.output_buses()
    }

    fn process_fx_extra(&mut self, rate: u32, left: &mut [f32], right: &mut [f32], key: Option<EffectInput<'_>>, extra: &mut [f32]) -> bool {
        self.process_fx_buses(rate, left, right, &[key], extra)
    }

    fn process_fx_buses(&mut self, rate: u32, left: &mut [f32], right: &mut [f32], inputs: &[Option<EffectInput<'_>>], extra: &mut [f32]) -> bool {
        self.run(rate, left, right, inputs, extra);
        true
    }

    fn reset_fx(&mut self) {
        self.reset_all();
    }

    fn transport_fx(&mut self, info: &TransportInfo) {
        self.transport_all(info);
    }

    fn reported_delay_fx(&self) -> u32 {
        self.delay()
    }

    fn param_fx(&mut self, offset: u32, index: u32, value: f64) {
        self.set_param(offset, index, value);
    }

    fn tick_params_at(&self, index: u32) -> bool {
        self.ticks_at(index)
    }

    fn param_range_fx(&self, index: usize) -> Option<(f64, f64)> {
        self.range(index)
    }
}

/// A channel's container: the chain as the channel's instrument (spec: plugins/patcher/README.md Â§4.4). Its input is
/// silence; the instrument members' sound goes through the effects after them.
impl Instrument for Chain {
    fn note_on(&mut self, offset: u32, key: u8, velocity: f32) {
        self.instruments(self.note_inputs.as_deref(), |i| i.note_on(offset, key, velocity));
    }

    fn note_off(&mut self, offset: u32, key: u8) {
        self.instruments(None, |i| i.note_off(offset, key));
    }

    fn note_release(&mut self, offset: u32, key: u8, velocity: u8) {
        self.instruments(None, |i| i.note_release(offset, key, velocity));
    }
    fn scheduled_note_off(&mut self, offset: u32, key: u8, velocity: Option<u8>, id: u32) {
        self.instruments(None, |i| i.scheduled_note_off(offset, key, velocity, id));
    }

    fn note_on_from(&mut self, offset: u32, key: u8, velocity: f32, start: f32) {
        self.instruments(self.note_inputs.as_deref(), |i| i.note_on_from(offset, key, velocity, start));
    }

    fn note_start(&mut self, offset: u32, key: u8, velocity: f32, start: f32, levels: NoteLevels) {
        self.instruments(self.note_inputs.as_deref(), |i| i.note_start(offset, key, velocity, start, levels));
    }
    fn scheduled_note_start(&mut self, offset: u32, key: u8, velocity: f32, start: f32, levels: NoteLevels, id: u32) {
        self.instruments(self.note_inputs.as_deref(), |i| i.scheduled_note_start(offset, key, velocity, start, levels, id));
    }

    fn choke(&mut self, offset: u32, key: u8) {
        self.instruments(None, |i| i.choke(offset, key));
    }

    fn tune(&mut self, offset: u32, key: u8, semitones: f32) {
        self.instruments(None, |i| i.tune(offset, key, semitones));
    }

    fn tunes_scheduled(&self) -> bool {
        let mut all = None;
        self.instruments(self.note_inputs.as_deref(), |i| all = Some(all.unwrap_or(true) && i.tunes_scheduled()));
        all.unwrap_or(false)
    }

    fn tune_scheduled(&mut self, offset: u32, key: u8, semitones: f32, id: u32) {
        self.instruments(None, |i| i.tune_scheduled(offset, key, semitones, id));
    }

    fn set_bend_range(&mut self, semitones: u32) {
        self.instruments(None, |i| i.set_bend_range(semitones));
    }

    /// Only when every instrument inside plays a note's tuning: otherwise the engine moves the keys by whole semitones,
    /// which every instrument plays right.
    fn takes_tuning(&self) -> bool {
        let mut all = None;
        self.instruments(self.note_inputs.as_deref(), |i| all = Some(all.unwrap_or(true) && i.takes_tuning()));
        all.unwrap_or(false)
    }

    /// Only when every instrument inside bends: otherwise the keys move.
    fn tunes_by_bend(&self) -> bool {
        let mut all = None;
        self.instruments(self.note_inputs.as_deref(), |i| all = Some(all.unwrap_or(true) && i.tunes_by_bend()));
        all.unwrap_or(false)
    }

    fn process(&mut self, rate: u32, left: &mut [f32], right: &mut [f32]) {
        self.process_extra(rate, left, right, &mut []);
    }

    fn extra_outputs(&self) -> usize {
        self.output_buses()
    }

    fn process_extra(&mut self, rate: u32, left: &mut [f32], right: &mut [f32], extra: &mut [f32]) {
        left.fill(0.0);
        right.fill(0.0);
        self.run(rate, left, right, &[], extra);
        self.sounding = left.iter().chain(right.iter()).chain(extra.iter()).any(|x| x.abs() > QUIET);
    }

    /// While an instrument inside rings, or the chain's last block was not silent (an effect's tail).
    fn active(&self) -> bool {
        let mut any = self.sounding;
        self.instruments(None, |i| any |= i.active());
        any
    }

    fn voices(&self) -> usize {
        let mut n = 0;
        self.instruments(None, |i| n += i.voices());
        n
    }

    fn reset(&mut self) {
        self.reset_all();
    }

    fn param(&mut self, offset: u32, index: u32, value: f64) {
        self.set_param(offset, index, value);
    }

    fn tick_params_at(&self, index: u32) -> bool {
        self.ticks_at(index)
    }

    fn param_range(&self, index: usize) -> Option<(f64, f64)> {
        self.range(index)
    }

    /// The instruments inside get the channel's mod X and mod Y, centred, at a volume of `sqrt(2)`: the engine puts the
    /// channel's volume and pan on the chain's output (the channel's settings act after the container), with a split
    /// of its own, so an instrument that splits its levels itself (spec: audio/conventions.md "Pan split") is at unity
    /// when centred.
    fn channel_levels(&mut self, levels: ChannelLevels) -> bool {
        let inner = ChannelLevels { volume: os_dsp::level::unity_at_centre(1.0), pan: 0.0, ..levels };
        self.instruments(None, |i| {
            i.channel_levels(inner);
        });
        false
    }

    fn channel_voicing(&mut self, voicing: &ChannelVoicing) {
        self.instruments(None, |i| i.channel_voicing(voicing));
    }

    fn transport(&mut self, info: &TransportInfo) {
        self.transport_all(info);
    }

    fn midi(&mut self, offset: u32, bytes: [u8; 3]) {
        let status = bytes[0] & 0xf0;
        let release = status == 0x80 || (status == 0x90 && bytes[2] == 0);
        // A member fed only by a cable must not also receive the direct controller message.
        // Note releases still reach members that may have held notes before the input selection changed.
        let selection = if release { None } else { self.note_inputs.as_deref() };
        self.instruments(selection, |i| i.midi(offset, bytes));
    }

    fn reported_delay(&self) -> u32 {
        self.delay()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A test effect: a gain, put out `late` samples late. Its parameter 0 sets the gain (0..1 to 0..4); it takes values
    /// per tick when `ticks`.
    struct Late {
        gain: f32,
        late: usize,
        line: [VecDeque<f32>; 2],
        ticks: bool,
        got: Vec<(u32, u32, f64)>,
        /// How many blocks it ran.
        runs: usize,
    }

    impl Late {
        fn shared(gain: f32, late: usize) -> SharedEffect {
            Arc::new(Mutex::new(Late::new(gain, late)))
        }

        fn new(gain: f32, late: usize) -> Late {
            Late { gain, late, line: [VecDeque::from(vec![0.0; late]), VecDeque::from(vec![0.0; late])], ticks: false, got: Vec::new(), runs: 0 }
        }
    }

    impl HostedEffect for Late {
        fn param_fx(&mut self, offset: u32, index: u32, value: f64) {
            self.got.push((offset, index, value));
            if index == 0 {
                self.gain = value as f32 * 4.0;
            }
        }
        fn tick_params_fx(&self) -> bool {
            self.ticks
        }
        fn param_range_fx(&self, index: usize) -> Option<(f64, f64)> {
            (index == 0).then_some((0.0, 4.0))
        }
        fn process_fx(&mut self, _rate: u32, left: &mut [f32], right: &mut [f32]) {
            self.runs += 1;
            for (c, buf) in [left, right].into_iter().enumerate() {
                for x in buf.iter_mut() {
                    self.line[c].push_back(*x * self.gain);
                    *x = self.line[c].pop_front().unwrap();
                }
            }
        }
        fn reported_delay_fx(&self) -> u32 {
            self.late as u32
        }
    }

    #[test]
    fn a_macro_drives_two_normalized_parameters_and_restores_disconnected_values() {
        let first = Arc::new(Mutex::new(Late::new(0.75, 0)));
        let second = Arc::new(Mutex::new(Late::new(1.25, 0)));
        first.lock().unwrap().ticks = true;
        let mut chain = Chain::new(vec![
            Member::new(1, first.clone(), 1.0, 0.0),
            Member::new(2, second.clone(), 1.0, 0.0),
        ]);
        let mut control = MacroControl {
            id: 1, name: "Sweep".into(), value: 0.0,
            links: vec![
                MacroLink { member: 1, item: 0, low: 0.25, high: 0.125, restore: 0.1875 },
                MacroLink { member: 2, item: 0, low: 0.5, high: 0.75, restore: 0.3125 },
            ],
        };
        chain.set_macros(&[control.clone()]);
        assert_eq!(chain.param_range_fx(1), Some((0.0, 1.0)));
        assert!(HostedEffect::tick_params_at(&chain, 1));
        let audio = |chain: &mut Chain| {
            let mut left = [0.25; 16];
            let mut right = [0.5; 16];
            chain.process_fx(48_000, &mut left, &mut right);
            (left[15], right[15])
        };
        assert_eq!(audio(&mut chain), (0.5, 1.0));

        let busy = first.lock().unwrap();
        chain.param_fx(7, 1, 0.5);
        assert_eq!(second.lock().unwrap().got.last(), Some(&(7, 0, 0.625)));
        drop(busy);
        assert_eq!(audio(&mut chain), (0.46875, 0.9375));
        assert_eq!(first.lock().unwrap().got.last(), Some(&(0, 0, 0.1875)));
        assert_eq!(chain.macro_level(1), Some(0.5));

        control.name = "Tilt".into();
        chain.set_macros(&[control.clone()]);
        assert_eq!(audio(&mut chain), (0.46875, 0.9375), "renaming keeps the automated position");
        control.value = 1.0;
        chain.set_macros(&[control]);
        assert_eq!(audio(&mut chain), (0.375, 0.75));
        chain.set_macros(&[]);
        assert_eq!(audio(&mut chain), (0.234375, 0.46875));
        assert_eq!(chain.macro_level(1), None);
    }

    fn impulse(chain: &mut Chain, len: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for b in 0..4 {
            let mut l = vec![0.0; len];
            let mut r = vec![0.0; len];
            if b == 1 {
                l[0] = 1.0;
                r[0] = 1.0;
            }
            chain.process_fx(48000, &mut l, &mut r);
            assert_eq!(l, r);
            out.extend(l);
        }
        out
    }

    #[test]
    fn auxiliary_container_cables_align_independent_stereo_inputs_and_outputs() {
        use AudioEndpoint::{Input, Member as Main, MemberAux as Aux, Output};

        struct Split(VecDeque<[f32; 2]>);
        impl HostedEffect for Split {
            fn process_fx(&mut self, _: u32, _: &mut [f32], _: &mut [f32]) {
                panic!("the two requested outputs must be processed with the main pair");
            }
            fn extra_outputs_fx(&self) -> usize { 2 }
            fn reported_delay_fx(&self) -> u32 { 3 }
            fn process_fx_buses(&mut self, _: u32, left: &mut [f32], right: &mut [f32], inputs: &[Option<EffectInput<'_>>], extra: &mut [f32]) -> bool {
                assert!(inputs.is_empty());
                let n = left.len();
                assert_eq!(extra.len(), 4 * n);
                for (i, (l, r)) in left.iter_mut().zip(right).enumerate() {
                    self.0.push_back([*l, *r]);
                    let [a, b] = self.0.pop_front().unwrap();
                    *l = a * 0.25;
                    *r = b * 0.25;
                    extra[i] = a * 0.5;
                    extra[i + n] = b * 0.5;
                    extra[i + 2 * n] = a * 0.75;
                    extra[i + 3 * n] = b * 0.75;
                }
                true
            }
        }

        struct Combine;
        impl HostedEffect for Combine {
            fn process_fx(&mut self, _: u32, _: &mut [f32], _: &mut [f32]) {
                panic!("the separate key buses must reach the same invocation");
            }
            fn process_fx_buses(&mut self, _: u32, left: &mut [f32], right: &mut [f32], inputs: &[Option<EffectInput<'_>>], extra: &mut [f32]) -> bool {
                let [Some((key_l, key_r)), None, Some((other_l, other_r))] = inputs else {
                    panic!("the second key bus should be unconnected");
                };
                assert!(extra.is_empty());
                for i in 0..left.len() {
                    left[i] += key_l[i] - other_l[i];
                    right[i] += key_r[i] - other_r[i];
                }
                true
            }
        }

        let mut c = Chain::new(vec![
            Member::new(2, Arc::new(Mutex::new(Combine)), 1.0, 0.0),
            Member::new(1, Arc::new(Mutex::new(Split(VecDeque::from([[0.0; 2]; 3])))), 1.0, 0.0),
        ]);
        let cable = |from, to| AudioRoute { from, to, gain: 1.0 };
        let mut routes = vec![
            cable(Input, Main(1)),
            cable(Main(1), Main(2)),
            cable(Input, Aux(2, 0)),
            cable(Aux(1, 1), Aux(2, 2)),
            cable(Main(2), Output),
            cable(Aux(1, 0), Output),
        ];
        c.set_audio_routes(Some(&routes)).unwrap();
        let mut left = [0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1.0];
        let mut right = [-0.5, 0.375, -0.25, 0.125, 0.0, -0.125, 0.25, -0.375];
        let (source_l, source_r) = (left, right);
        c.process_fx(48_000, &mut left, &mut right);
        assert_eq!(c.reported_delay_fx(), 3);
        assert_eq!((&left[..3], &right[..3]), (&[0.0; 3][..], &[0.0; 3][..]));
        assert_eq!((&left[3..], &right[3..]), (&source_l[..5], &source_r[..5]));

        let mut invalid = routes.clone();
        invalid.push(cable(Main(2), Aux(1, 0)));
        assert!(c.set_audio_routes(Some(&invalid)).is_err(), "feedback across auxiliary ports");
        invalid.pop();
        invalid.push(routes[2]);
        assert!(c.set_audio_routes(Some(&invalid)).is_err(), "duplicate cable between the same ports");
        invalid.pop();
        invalid.push(cable(Aux(1, u8::MAX), Output));
        assert!(c.set_audio_routes(Some(&invalid)).is_err(), "no unbounded buffers for invalid buses");

        routes[5].gain = 0.5;
        c.set_audio_routes(Some(&routes)).unwrap();
        let mut left = [0.125; 6];
        let mut right = [-0.125; 6];
        c.process_fx(48_000, &mut left, &mut right);
        assert_eq!(&left[..3], &source_l[5..].iter().map(|v| v * 0.75).collect::<Vec<_>>());
        assert_eq!(&right[..3], &source_r[5..].iter().map(|v| v * 0.75).collect::<Vec<_>>());
        assert_eq!((&left[3..], &right[3..]), (&[0.09375; 3][..], &[-0.09375; 3][..]));
    }

    #[test]
    fn parallel_container_routes_align_at_their_destination() {
        use AudioEndpoint::{Input, Member as Port, Output};
        let mut chain = Chain::new(vec![
            Member::new(10, Late::shared(2.0, 3), 1.0, 0.0),
            Member::new(20, Late::shared(1.0, 0), 1.0, 0.0),
        ]);
        let routes = [
            AudioRoute { from: Input, to: Port(10), gain: 1.0 },
            AudioRoute { from: Input, to: Port(20), gain: 0.25 },
            AudioRoute { from: Port(10), to: Output, gain: 0.5 },
            AudioRoute { from: Port(20), to: Output, gain: 1.0 },
        ];
        chain.set_audio_routes(Some(&routes)).unwrap();
        assert_eq!(chain.reported_delay_fx(), 3);
        // The compensated sum crosses the boundary between two process calls.
        assert_eq!(impulse(&mut chain, 2), [0.0, 0.0, 0.0, 0.0, 0.0, 1.25, 0.0, 0.0]);
        chain.reset_fx();
        assert_eq!(impulse(&mut chain, 2), [0.0, 0.0, 0.0, 0.0, 0.0, 1.25, 0.0, 0.0]);
    }

    #[test]
    fn container_outputs_keep_sparse_pairs_and_share_latency() {
        use AudioEndpoint::{Input, Member as Port, Output, OutputAux};
        let mut c = Chain::new(vec![Member::new(4, Late::shared(0.5, 3), 1.0, 0.0)]);
        let cable = |from, to, gain| AudioRoute { from, to, gain };
        let routes = [
            cable(Input, Output, 0.25),
            cable(Input, Port(4), 1.0),
            cable(Port(4), OutputAux(2), 1.0),
        ];
        c.set_audio_routes(Some(&routes)).unwrap();
        assert_eq!(c.extra_outputs_fx(), 3);
        assert_eq!(Instrument::extra_outputs(&c), 3);
        let source = [0.25, 0.5, 0.75, 1.0, 0.125, 0.0];
        let mut l = source;
        let mut r = source.map(|v| -v);
        let mut outputs = [9.0; 36];
        assert!(c.process_fx_extra(48_000, &mut l, &mut r, None, &mut outputs));
        assert_eq!(c.reported_delay_fx(), 3);
        assert_eq!(l, [0.0, 0.0, 0.0, 0.0625, 0.125, 0.1875]);
        assert_eq!(r, l.map(|v| -v));
        assert_eq!(outputs[..24], [0.0; 24]);
        assert_eq!(outputs[24..30], l.map(|v| 2.0 * v));
        assert_eq!(outputs[30..36], r.map(|v| 2.0 * v));
        assert!(c.set_audio_routes(Some(&[cable(OutputAux(2), Port(4), 1.0)])).is_err());
        c.set_audio_routes(None).unwrap();
        assert_eq!(c.extra_outputs_fx(), 0);
        c.process_fx_extra(48_000, &mut l, &mut r, None, &mut outputs);
        assert_eq!(outputs, [0.0; 36]);
    }

    #[test]
    fn container_input_pairs_are_independent_of_the_legacy_key() {
        use AudioEndpoint::{Input, InputAux, Member as Port, Output, OutputAux};

        struct KeyMix;
        impl HostedEffect for KeyMix {
            fn process_fx(&mut self, _: u32, _: &mut [f32], _: &mut [f32]) {}
            fn process_fx_keyed(&mut self, _: u32, left: &mut [f32], right: &mut [f32], (key_l, key_r): EffectInput<'_>) {
                for (out, key) in left.iter_mut().zip(key_l).chain(right.iter_mut().zip(key_r)) {
                    *out += *key;
                }
            }
        }

        let mut c = Chain::new(vec![Member::new(1, Arc::new(Mutex::new(KeyMix)), 1.0, 0.0)]);
        let cable = |from, to| AudioRoute { from, to, gain: 1.0 };
        let base = [cable(Input, Port(1)), cable(Port(1), Output)];
        let routes = [
            base[0],
            base[1],
            cable(InputAux(0), Output),
            cable(InputAux(2), OutputAux(2)),
        ];
        let inputs: [_; 3] = [Some((&[0.25; 4][..], &[-0.25; 4][..])), None,
            Some((&[0.5; 4][..], &[0.125; 4][..]))];
        let process = |chain: &mut Chain, inputs: &[Option<EffectInput<'_>>]| {
            let (mut left, mut right, mut extra) = ([0.125; 4], [0.5; 4], [9.0; 24]);
            assert!(chain.process_fx_buses(48_000, &mut left, &mut right, inputs, &mut extra));
            (left, right, extra)
        };
        c.set_audio_routes(Some(&routes)).unwrap();
        let (left, right, extra) = process(&mut c, &inputs);
        // The explicit first key cable is heard once, not also forwarded to the first member.
        assert_eq!((left, right), ([0.375; 4], [0.25; 4]));
        assert_eq!(&extra[..16], &[0.0; 16]);
        assert_eq!(&extra[16..20], &[0.5; 4]);
        assert_eq!(&extra[20..], &[0.125; 4]);
        assert_eq!(process(&mut c, &inputs[..1]).2, [0.0; 24], "disconnected input does not retain audio");
        assert!(c.set_audio_routes(Some(&[cable(Input, InputAux(2))])).is_err());
        assert!(c.set_audio_routes(Some(&[cable(InputAux(u8::MAX), Output)])).is_err());
        c.set_audio_routes(Some(&[base[0], base[1], routes[3]])).unwrap();
        let (left, right, _) = process(&mut c, &inputs);
        assert_eq!((left, right), ([0.375; 4], [0.25; 4]), "an unrelated auxiliary cable keeps legacy first-key routing");
    }

    #[test]
    fn invalid_container_routes_do_not_replace_a_playing_graph() {
        use AudioEndpoint::{Input, Member as Port, Output};
        let mut chain = Chain::new(vec![Member::new(1, Late::shared(0.5, 0), 1.0, 0.0)]);
        let direct = AudioRoute { from: Input, to: Output, gain: 0.75 };
        chain.set_audio_routes(Some(&[direct])).unwrap();
        assert!(chain.set_audio_routes(Some(&[direct, direct])).is_err());
        assert!(chain.set_audio_routes(Some(&[AudioRoute { from: Port(1), to: Port(1), gain: 1.0 }])).is_err());
        assert!(chain.set_audio_routes(Some(&[AudioRoute { from: Port(2), to: Output, gain: 1.0 }])).is_err());
        assert_eq!(impulse(&mut chain, 2), [0.0, 0.0, 0.75, 0.0, 0.0, 0.0, 0.0, 0.0]);
    }

    /// Members run in order; the chain's delay is the sum of theirs; a member's dry part meets its wet part in time.
    #[test]
    fn a_serial_chain_with_wet_and_dry() {
        let mut c = Chain::new(vec![Member::new(1, Late::shared(0.5, 3), 1.0, 0.0), Member::new(2, Late::shared(2.0, 5), 0.25, 0.75)]);
        // The first block finds out the delays.
        impulse(&mut c, 16);
        assert_eq!(c.reported_delay_fx(), 8);
        let out = impulse(&mut c, 16);
        // In at sample 16: the first member puts out 0.5 at 19; the second takes it 5 later at 24, times 2 times wet
        // 0.25 plus its dry 0.5 times 0.75, delayed to the same 24.
        let at: Vec<(usize, f32)> = out.iter().copied().enumerate().filter(|&(_, v)| v != 0.0).collect();
        assert_eq!(at, vec![(24, 0.5 * 2.0 * 0.25 + 0.5 * 0.75)]);
        c.set_levels(1, 0.0, 1.0);
        let out = impulse(&mut c, 16);
        assert_eq!(out.iter().position(|&v| v != 0.0), Some(24), "dry only: still delayed to match");
        // A busy member passes the block through.
        let Node::Fx(held) = c.members[0].node.clone() else { panic!("an effect") };
        let _guard = held.lock().unwrap();
        let mut l = vec![1.0; 4];
        let mut r = vec![1.0; 4];
        c.members[1].wet = 1.0;
        c.members[1].dry = 0.0;
        c.reset_fx();
        c.process_fx(48000, &mut l, &mut r);
        assert_eq!(c.reported_delay_fx(), 8);
    }

    /// The container's parameters reach its members by id (wherever they are in the chain): a parameter to the effect,
    /// the levels to the member; an id or item the chain has not goes nowhere.
    #[test]
    fn members_parameters_and_levels() {
        use os_model::target::member_item;
        let ticked = Late { ticks: true, ..Late::new(1.0, 0) };
        let (a, b) = (Arc::new(Mutex::new(Late::new(1.0, 0))), Arc::new(Mutex::new(ticked)));
        let mut c = Chain::new(vec![Member::new(4, b.clone(), 1.0, 0.0), Member::new(2, a.clone(), 1.0, 0.0)]);
        let k = |id: u32, item: u16| u32::from(member_item(id, item).unwrap());
        c.param_fx(5, k(2, 0), 0.5);
        c.param_fx(0, k(2, 9), 0.25);
        assert_eq!(a.lock().unwrap().got, vec![(5, 0, 0.5), (0, 9, 0.25)]);
        assert_eq!(a.lock().unwrap().gain, 2.0);
        assert!(b.lock().unwrap().got.is_empty());
        c.param_fx(0, k(4, MEMBER_WET), 0.5);
        c.param_fx(0, k(4, MEMBER_DRY), 1.5);
        assert_eq!((c.members[0].wet, c.members[0].dry), (0.5, 1.0), "levels clamp to 0..1");
        // Not a member: a plain index, an id not in the chain.
        c.param_fx(0, 3, 1.0);
        c.param_fx(0, k(3, 0), 1.0);
        assert_eq!(a.lock().unwrap().got.len(), 2);
        assert!(b.lock().unwrap().got.is_empty());
        // Per tick as the member's effect takes them; the levels and other indexes as events.
        assert!(HostedEffect::tick_params_at(&c, k(4, 0)));
        assert!(!HostedEffect::tick_params_at(&c, k(2, 0)));
        assert!(!HostedEffect::tick_params_at(&c, k(4, MEMBER_WET)));
        assert_eq!(c.param_range_fx(k(2, 0) as usize), Some((0.0, 4.0)));
        assert_eq!(c.param_range_fx(k(2, MEMBER_DRY) as usize), Some((0.0, 1.0)));
        assert_eq!(c.param_range_fx(k(2, 1) as usize), None);
        // The levels sound: member 4 at wet 0.5, dry 1 over member 2 at gain 2.
        let (mut l, mut r) = (vec![1.0; 4], vec![1.0; 4]);
        c.process_fx(48000, &mut l, &mut r);
        assert_eq!(l, vec![(0.5 + 1.0) * 2.0; 4]);
    }
    /// A member's own Auto-bypass when silent: switched on, an effect member that has heard and put out silence for the
    /// hosted hold is not run (its input passes on), and runs again on the block sound reaches it; switched off, or
    /// with the program's setting off, it always runs. The other members run either way.
    #[test]
    fn a_members_auto_bypass() {
        let (a, b) = (Arc::new(Mutex::new(Late::new(1.0, 0))), Arc::new(Mutex::new(Late::new(0.5, 0))));
        let mut c = Chain::new(vec![Member::new(1, a.clone(), 1.0, 0.0).with_smart(true), Member::new(2, b.clone(), 1.0, 0.0)]);
        // At 1000 Hz the hold is 4000 frames: four silent blocks of 1000, then it is passed by.
        let block = |c: &mut Chain, v: f32| {
            let (mut l, mut r) = (vec![v; 1000], vec![v; 1000]);
            c.process_fx(1000, &mut l, &mut r);
            l[999]
        };
        let runs = |x: &Arc<Mutex<Late>>| x.lock().unwrap().runs;
        for _ in 0..4 {
            block(&mut c, 0.0);
        }
        assert_eq!((runs(&a), runs(&b)), (4, 4));
        // Silent in, held long enough: passed by; the second member still runs.
        assert_eq!(block(&mut c, 0.0), 0.0);
        assert_eq!((runs(&a), runs(&b)), (4, 5));
        // Sound in: it runs at once (gain 1, then the second's 0.5).
        assert_eq!(block(&mut c, 1.0), 0.5);
        assert_eq!(runs(&a), 5);
        // Switched off: it runs on silence too.
        for _ in 0..5 {
            block(&mut c, 0.0);
        }
        assert_eq!(runs(&a), 9, "four more runs, then passed by");
        c.set_smart(0, false);
        block(&mut c, 0.0);
        assert_eq!(runs(&a), 10);
        // The program's setting off: always run.
        c.set_smart(0, true);
        auto_bypass::set_enabled(false);
        for _ in 0..6 {
            block(&mut c, 0.0);
        }
        auto_bypass::set_enabled(true);
        assert_eq!(runs(&a), 16);
        assert!(!c.members[1].smart);
    }

    /// A test instrument: while a key is held it puts out `level` times the velocity on both sides, `late` samples late;
    /// it notes what it was given.
    struct Tone {
        level: f32,
        held: Vec<(u8, f32)>,
        late: u32,
        got: Vec<String>,
        tuning: bool,
    }

    #[test]
    fn generated_notes_follow_the_graph_in_the_same_block_and_own_their_releases() {
        use std::collections::BTreeMap;
        use crate::{NoteOutput, NoteOutputPort};

        #[derive(Default)]
        struct Transpose {
            capture: bool,
            outgoing: Vec<NoteOutput>,
        }

        impl Instrument for Transpose {
            fn note_on(&mut self, offset: u32, key: u8, velocity: f32) {
                if self.capture {
                    self.outgoing.push(NoteOutput { offset, key: key + 12, channel: 9, velocity, on: true, ..NoteOutput::default() });
                }
            }
            fn note_off(&mut self, offset: u32, key: u8) {
                if self.capture {
                    self.outgoing.push(NoteOutput { offset, key: key + 12, channel: 9, velocity: 0.4, on: false, ..NoteOutput::default() });
                }
            }
            fn scheduled_note_start(&mut self, offset: u32, key: u8, velocity: f32, _: f32, _: NoteLevels, id: u32) {
                if self.capture {
                    self.outgoing.push(NoteOutput { offset, key: key + 12, channel: 9, velocity, on: true, voice: Some(id as i32), port: 1 });
                }
            }
            fn scheduled_note_off(&mut self, offset: u32, key: u8, _: Option<u8>, id: u32) {
                if self.capture {
                    self.outgoing.push(NoteOutput { offset, key: key + 12, channel: 9, velocity: 0.4, on: false, voice: Some(id as i32), port: 1 });
                }
            }
            fn process(&mut self, _: u32, left: &mut [f32], right: &mut [f32]) {
                left.fill(0.0);
                right.fill(0.0);
            }
            fn note_output_ports(&self) -> Vec<NoteOutputPort> {
                vec![NoteOutputPort { id: 102, index: 1, name: "Second output".into() }]
            }
            fn capture_note_output(&mut self, enabled: bool) -> bool {
                self.capture = enabled;
                true
            }
            fn drain_note_output(&mut self, events: &mut Vec<NoteOutput>) -> bool {
                events.append(&mut self.outgoing);
                self.capture
            }
        }

        #[derive(Default)]
        struct Oscillator {
            voices: BTreeMap<u32, f32>,
            queue: Vec<(u32, u32, Option<f32>)>,
            starts: Vec<(u8, u8, u32)>,
            releases: Vec<(u8, Option<u8>, u32)>,
        }

        impl Instrument for Oscillator {
            fn note_on(&mut self, _: u32, _: u8, _: f32) {}
            fn note_off(&mut self, _: u32, _: u8) {}
            fn scheduled_note_start(&mut self, offset: u32, key: u8, velocity: f32, _: f32, levels: NoteLevels, id: u32) {
                self.starts.push((key, levels.channel, id));
                self.queue.push((offset, id, Some(velocity)));
            }
            fn scheduled_note_off(&mut self, offset: u32, key: u8, velocity: Option<u8>, id: u32) {
                self.releases.push((key, velocity, id));
                self.queue.push((offset, id, None));
            }
            fn process(&mut self, _: u32, left: &mut [f32], right: &mut [f32]) {
                for (i, (l, r)) in left.iter_mut().zip(right).enumerate() {
                    for &(_, id, start) in self.queue.iter().filter(|e| e.0 == i as u32) {
                        if let Some(level) = start { self.voices.insert(id, level); } else { self.voices.remove(&id); }
                    }
                    *l = self.voices.values().sum();
                    *r = *l;
                }
                self.queue.clear();
            }
        }

        let source = Arc::new(Mutex::new(Transpose::default()));
        let receiver = Arc::new(Mutex::new(Oscillator::default()));
        let mut chain = Chain::new(vec![
            Member::instrument(2, receiver.clone(), 1.0, 0.0),
            Member::instrument(1, source.clone(), 1.0, 0.0),
        ]);
        chain.set_note_inputs(Some(&[1]));
        let note = NoteRoute { from: 1, to: 2, source_port: None };
        let bus = AudioRoute { from: AudioEndpoint::Member(2), to: AudioEndpoint::Output, gain: 1.0 };
        assert!(chain.set_graph(None, &[note]).is_err(), "the reverse serial audio connection creates feedback");
        chain.set_graph(Some(&[bus]), &[note]).unwrap();
        let block = |chain: &mut Chain| {
            let (mut left, mut right) = ([0.0; 8], [0.0; 8]);
            chain.process(48_000, &mut left, &mut right);
            assert_eq!(left, right);
            left
        };
        chain.note_on(3, 60, 0.25);
        assert_eq!(block(&mut chain), [0.0, 0.0, 0.0, 0.25, 0.25, 0.25, 0.25, 0.25]);
        chain.note_on(1, 60, 0.5);
        chain.note_off(4, 60);
        assert_eq!(block(&mut chain), [0.25, 0.75, 0.75, 0.75, 0.5, 0.5, 0.5, 0.5]);
        let starts = receiver.lock().unwrap().starts.clone();
        assert_eq!(starts, [(72, 9, ROUTED_NOTE_ID), (72, 9, ROUTED_NOTE_ID + 1)]);
        assert_eq!(receiver.lock().unwrap().releases, [(72, Some(51), ROUTED_NOTE_ID)]);

        let busy = receiver.lock().unwrap();
        chain.set_graph(Some(&[bus]), &[]).unwrap();
        drop(busy);
        assert_eq!(block(&mut chain), [0.0; 8], "disconnect releases the other held voice");
        assert_eq!(receiver.lock().unwrap().releases[1], (72, Some(0), ROUTED_NOTE_ID + 1));
        assert!(!source.lock().unwrap().capture);

        chain.set_graph(Some(&[bus]), &[note]).unwrap();
        chain.note_on(0, 60, 0.25);
        assert_eq!(block(&mut chain), [0.25; 8]);
        source.lock().unwrap().capture = false;
        assert_eq!(block(&mut chain), [0.0; 8], "the target releases when its source stops supplying events");

        chain.set_graph(Some(&[bus]), &[]).unwrap();
        chain.set_graph(Some(&[bus]), &[note]).unwrap();
        chain.scheduled_note_start(1, 60, 0.25, 0.0, NoteLevels::default(), 11);
        chain.scheduled_note_start(3, 60, 0.5, 0.0, NoteLevels::default(), 12);
        chain.scheduled_note_off(5, 60, None, 12);
        assert_eq!(block(&mut chain), [0.0, 0.25, 0.25, 0.75, 0.75, 0.25, 0.25, 0.25]);
        chain.retire_note_routes();
        assert_eq!(block(&mut chain), [0.0; 8]);

        let selected = NoteRoute { source_port: Some(102), ..note };
        chain.set_graph(Some(&[bus]), &[selected]).unwrap();
        chain.note_on(0, 60, 1.0); // port zero
        chain.scheduled_note_start(2, 62, 0.5, 0.0, NoteLevels::default(), 13); // port one
        assert_eq!(block(&mut chain), [0.0, 0.0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5]);
        let missing = NoteRoute { source_port: Some(1), ..note };
        let busy = receiver.lock().unwrap();
        chain.set_graph(Some(&[bus]), &[missing]).unwrap();
        drop(busy);
        chain.scheduled_note_start(2, 62, 0.5, 0.0, NoteLevels::default(), 14);
        assert_eq!(block(&mut chain), [0.0; 8], "missing ID stays silent and releases the former port");
    }

    impl Tone {
        fn shared(level: f32, late: u32, tuning: bool) -> Arc<Mutex<Tone>> {
            Arc::new(Mutex::new(Tone { level, held: Vec::new(), late, got: Vec::new(), tuning }))
        }
    }

    impl Instrument for Tone {
        fn note_on(&mut self, _offset: u32, key: u8, velocity: f32) {
            self.held.push((key, velocity));
        }
        fn note_off(&mut self, _offset: u32, key: u8) {
            self.held.retain(|h| h.0 != key);
        }
        fn process(&mut self, _rate: u32, left: &mut [f32], right: &mut [f32]) {
            let v: f32 = self.held.iter().map(|h| h.1 * self.level).sum();
            left.fill(v);
            right.fill(v);
        }
        fn active(&self) -> bool {
            !self.held.is_empty()
        }
        fn voices(&self) -> usize {
            self.held.len()
        }
        fn param(&mut self, offset: u32, index: u32, value: f64) {
            self.got.push(format!("param {offset} {index} {value}"));
        }
        fn channel_levels(&mut self, levels: ChannelLevels) -> bool {
            self.got.push(format!("levels {} {} {}", levels.volume, levels.pan, levels.mod_x));
            true
        }
        fn takes_tuning(&self) -> bool {
            self.tuning
        }
        fn reported_delay(&self) -> u32 {
            self.late
        }
    }

    #[test]
    fn note_inputs_change_while_a_voice_is_held() {
        let (a, b) = (Tone::shared(1.0, 0, true), Tone::shared(0.25, 0, false));
        let mut c = Chain::new(vec![
            Member::instrument(1, a.clone(), 1.0, 1.0),
            Member::instrument(4, b.clone(), 1.0, 1.0),
        ]);
        c.set_note_inputs(Some(&[1]));
        assert!(c.takes_tuning());
        c.scheduled_note_start(0, 60, 0.5, 0.0, NoteLevels::default(), 12);
        assert_eq!(a.lock().unwrap().held, [(60, 0.5)]);
        assert!(b.lock().unwrap().held.is_empty());
        c.set_note_inputs(Some(&[4]));
        c.scheduled_note_off(0, 60, Some(31), 12);
        assert!(a.lock().unwrap().held.is_empty());
        assert!(!c.takes_tuning());
        c.note_on(0, 62, 0.75);
        let (mut l, mut r) = ([0.0; 8], [0.0; 8]);
        Instrument::process(&mut c, 48_000, &mut l, &mut r);
        assert_eq!(l, [0.1875; 8]);
        assert_eq!(l, r);
        c.set_note_inputs(Some(&[]));
        c.note_off(0, 62);
        c.note_on(0, 65, 0.75);
        assert_eq!(c.voices(), 0);
        c.set_note_inputs(None);
        c.note_on(0, 65, 0.75);
        assert_eq!(c.voices(), 2);
    }

    /// A channel's container: the channel's notes reach every instrument inside, whose sound goes through the effects
    /// after it; an instrument at dry 1 adds its sound to what came before (a layer); the channel's volume and pan stay
    /// the engine's; parameters reach an instrument member by id; an effect's tail keeps the chain active.
    #[test]
    fn an_instrument_container() {
        use os_model::target::member_item;
        let (a, b) = (Tone::shared(1.0, 0, true), Tone::shared(0.25, 0, false));
        let fx = Late::shared(0.5, 0);
        let mut c = Chain::new(vec![
            Member::instrument(1, a.clone(), 1.0, 0.0),
            Member::instrument(3, b.clone(), 1.0, 1.0),
            Member::new(2, fx, 1.0, 0.0),
        ]);
        let inst: &mut dyn Instrument = &mut c;
        assert!(!inst.active());
        inst.note_on(0, 60, 0.8);
        assert_eq!(inst.voices(), 2, "both instruments play the note");
        let (mut l, mut r) = (vec![9.0; 4], vec![9.0; 4]);
        inst.process(48000, &mut l, &mut r);
        // (0.8 from the first, plus the second's 0.2 at dry 1) through the effect's gain of 0.5.
        assert_eq!(l, vec![(0.8 + 0.2) * 0.5; 4]);
        assert_eq!(l, r);
        assert!(inst.active());
        assert!(!inst.takes_tuning(), "the second does not take a tuning");
        assert!(!inst.channel_levels(ChannelLevels { volume: 0.5, pan: -1.0, mod_x: 0.25, mod_y: 0.0 }), "the engine applies the volume");
        assert_eq!(a.lock().unwrap().got, vec!["levels 1.4142135 0 0.25".to_string()]);
        let k = |id: u32, item: u16| u32::from(member_item(id, item).unwrap());
        inst.param(7, k(3, 12), 0.5);
        inst.param(0, k(1, MEMBER_DRY), 1.0);
        assert_eq!(b.lock().unwrap().got.last().map(String::as_str), Some("param 7 12 0.5"));
        assert_eq!(c.members[0].dry, 1.0);
        let inst: &mut dyn Instrument = &mut c;
        assert_eq!(inst.param_range(k(3, MEMBER_WET) as usize), Some((0.0, 1.0)));
        inst.note_off(0, 60);
        assert_eq!(inst.voices(), 0);
        let (mut l, mut r) = (vec![0.0; 4], vec![0.0; 4]);
        inst.process(48000, &mut l, &mut r);
        assert!(!inst.active(), "no voice, a silent block");
        // A delay inside an instrument is the chain's; its dry part waits for it.
        let late = Tone::shared(1.0, 2, false);
        let mut c = Chain::new(vec![Member::instrument(1, late, 1.0, 0.0), Member::new(2, Late::shared(1.0, 3), 1.0, 0.0)]);
        let (mut l, mut r) = (vec![0.0; 4], vec![0.0; 4]);
        Instrument::process(&mut c, 48000, &mut l, &mut r);
        assert_eq!(Instrument::reported_delay(&c), 5);
        assert_eq!(HostedEffect::reported_delay_fx(&c), 5);
    }
}
