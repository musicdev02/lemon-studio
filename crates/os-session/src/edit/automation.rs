// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_model::target::{self, Target};
use os_model::{ChannelKind, ControllerLink, Project, SlotPlugin};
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
        Target::SlotParam(t, s, _) => mixer(t).and_then(|m| m.slots.get(usize::from(s))).is_some_and(Option::is_some),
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

pub fn controller_output(p: &Project, source: ControllerSource) -> Option<&'static str> {
    if source.track >= 128 {
        return None;
    }
    let plugin = p.mixer.iter().find(|m| m.index == source.track)?.slots.get(usize::from(source.slot))?.as_ref()?;
    controller_outputs(plugin).get(usize::from(source.output)).copied()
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
