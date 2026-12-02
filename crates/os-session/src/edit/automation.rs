// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_model::target::{self, Target};
use os_engine::effects::control_surface::{self, Surface};
use os_model::{ChannelKind, ControllerLink, Project, SlotPlugin};
use std::borrow::Cow;
use serde::{Deserialize, Serialize};

pub use target::same as same_target;

pub fn has_target(p: &Project, id: u32) -> bool {
    let channel = |ch| p.channel(ch).is_some_and(|c| c.kind != ChannelKind::Automation);
    let mixer = |track| p.mixer.iter().find(|m| m.index == track);
    match target::decode(id) {
        Target::ChannelVolume(ch) | Target::ChannelPan(ch) | Target::ChannelPitch(ch) | Target::ChannelLevel(ch, _) | Target::ChannelOn(ch) | Target::ChannelMixerTrack(ch) => channel(ch),
        Target::ChannelParam(ch, _) => p.channel(ch).is_some_and(|c| c.kind.is_sampler() || c.kind == ChannelKind::Plugin),
        Target::MixerVolume(t) | Target::MixerPan(t) | Target::MixerSeparation(t) | Target::MixerEq(t, _, _) | Target::SlotOn(t, _) | Target::SlotMix(t, _) => mixer(t).is_some(),
        Target::MixerSend(t, d) => mixer(t).is_some_and(|m| m.routes.contains(&d)) && mixer(d).is_some(),
        Target::SlotParam(t, s, index) => mixer(t).and_then(|m| m.slots.get(usize::from(s))).and_then(Option::as_ref)
            .is_some_and(|effect| effect.name != control_surface::NAME || surface_input(p, t, s, usize::from(index)).is_some()),
        Target::Tempo | Target::MainVolume | Target::MainSwing | Target::MainPitch => true,
        Target::Other(_) => false,
    }
}

/// A routable output on a mixer-slot controller. The output number is zero-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct ControllerSource {
    pub track: u16,
    pub slot: u8,
    pub output: u16,
}

impl ControllerSource {
    pub fn of(link: &ControllerLink) -> Option<Self> {
        let (track, slot) = link.source_slot()?;
        Some(Self { track, slot, output: link.output() })
    }

    pub fn to_link(self, target: u32) -> ControllerLink {
        ControllerLink::new(0x7000 + self.track * 64 + u16::from(self.slot), self.output, target)
    }
}

/// The outputs of a stock controller, including the file names for imported equivalents. Project
/// saves can store a stock controller in a CLAP wrapper, whose plugin name identifies it to the host.
pub fn controller_outputs(plugin: &SlotPlugin) -> &'static [&'static str] {
    let wrapped = crate::project_plugins::wrapped_slot(plugin);
    let name = match &wrapped {
        Some(reference) if os_host::Format::parse(&reference.format) == Some(os_host::Format::Clap) => reference.name.as_str(),
        Some(_) => return &[],
        None => crate::plugins::slot_label(&plugin.name),
    };
    match name {
        crate::plugins::LEMON_PEAK_CONTROLLER => &["Peak + LFO", "Peak", "LFO"],
        crate::plugins::LEMON_FORMULA_CONTROLLER => &["Formula"],
        _ => &[],
    }
}

pub fn slot_outputs(plugin: &SlotPlugin) -> Vec<(u16, Cow<'static, str>)> {
    if plugin.name == control_surface::NAME {
        return Surface::from_state(&plugin.state).map_or_else(Vec::new, |surface| {
            surface.controls().iter().flat_map(|control| {
                control.outputs().map(|axis| {
                    let name = if control.y.is_none() {
                        control.name.clone()
                    } else {
                        let suffix = if axis.id == control.id { "X" } else { "Y" };
                        format!("{} {suffix}", control.name)
                    };
                    (axis.id, Cow::Owned(name))
                })
            }).collect()
        });
    }
    controller_outputs(plugin).iter().enumerate().map(|(i, &name)| (i as u16, Cow::Borrowed(name))).collect()
}

pub fn controller_output(p: &Project, source: ControllerSource) -> Option<Cow<'static, str>> {
    if source.track > os_model::MAX_MIXER_INSERTS {
        return None;
    }
    let plugin = p.mixer.iter().find(|m| m.index == source.track)?.slots.get(usize::from(source.slot))?.as_ref()?;
    slot_outputs(plugin).into_iter().find_map(|(id, name)| (id == source.output).then_some(name))
}

/// A Control Surface's display-order edits; each existing controller is addressed by its stable output ID.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SurfaceLayout {
    Insert { after: Option<u16> },
    InsertXy { after: Option<u16> },
    Move { output: u16, earlier: bool },
    Remove { output: u16 },
    ApplyPreset { state: Vec<u8> },
}

pub fn surface_output_links(p: &Project, owner: u32, output: u16) -> usize {
    let Some((track, slot)) = surface_slot(p, owner) else { return 0 };
    let place = (p.mixer[track].index, slot as u8);
    p.controller_links.iter().filter(|link| link.source_slot() == Some(place) && link.output() == output).count()
}

/// A native Surface's addressable input, with its owner, display name and persisted level.
pub fn surface_input(p: &Project, track: u16, slot: u8, output: usize) -> Option<(u32, String, u16)> {
    let effect = p.mixer.iter().find(|m| m.index == track)?.slots.get(usize::from(slot))?.as_ref()?;
    if effect.name != control_surface::NAME {
        return None;
    }
    let surface = Surface::from_state(&effect.state)?;
    let (control, axis) = surface.input(output)?;
    let name = if control.y.is_none() {
        control.name.clone()
    } else {
        let suffix = if control.id == axis.id { "X" } else { "Y" };
        format!("{} {suffix}", control.name)
    };
    Some((effect.id.0, name, axis.level))
}

/// A native surface follows its slot ID through normal mixer graph edits.
pub fn surface_slot(p: &Project, owner: u32) -> Option<(usize, usize)> {
    if owner == 0 {
        return None;
    }
    p.mixer.iter().enumerate().find_map(|(track, m)| {
        let slot = m.slots.iter().position(|slot| slot.as_ref().is_some_and(|s| s.id.0 == owner && s.name == control_surface::NAME))?;
        Some((track, slot))
    })
}

/// Change only links for this destination. Keep a link's formula, smoothing and opaque fields on
/// reassignment, and preserve every other destination's records in file order.
pub fn set_controller_link(links: &mut Vec<ControllerLink>, target: u32, source: Option<ControllerSource>) {
    let mut kept = links.iter().rposition(|l| same_target(l.target(), target));
    if let (Some(i), Some(source)) = (kept, source) {
        let template = source.to_link(target);
        let current = &mut links[i];
        current.set_source(template.source());
        current.bytes[..2].copy_from_slice(&template.bytes[..2]);
    } else if let Some(source) = source {
        kept = Some(links.len());
        links.push(source.to_link(target));
    }
    let keep = kept.filter(|_| source.is_some());
    let mut i = 0;
    links.retain(|l| {
        let retain = Some(i) == keep || !same_target(l.target(), target);
        i += 1;
        retain
    });
}

/// Remove routes that belonged to the effect being deleted or replaced. A loaded mixer track
/// state replaces all of its effect sources. Routes driven from elsewhere are left in order.
pub fn remove_controller_sources(p: &mut Project, track: u16, slot: Option<u8>) {
    p.controller_links.retain(|link| !link.source_slot().is_some_and(|(t, s)| t == track && slot.is_none_or(|k| s == k)));
}
