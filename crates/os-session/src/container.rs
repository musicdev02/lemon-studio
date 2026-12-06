// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Containers, Lemon Studio's Patcher (slices 1 and 3): a mixer slot holding a serial chain of effects, or a channel
//! whose instrument is such a chain led by instruments, each member with its own wet and dry levels. The slot menu's
//! Wrap in container moves the slot's effect into a new container in the same slot; Wrap all in container moves the
//! track's effects, in slot order, into one container in this slot and empties the others; the channel menu's Wrap in
//! container moves the channel's instrument into a container on the channel, which plays the channel's notes. The
//! container's window (`ContainerUi`, `views::container`) lists the members with their wet and dry knobs, removes,
//! moves, adds and replaces them and opens their windows. Each edit is one undo step.
//!
//! The project keeps a container as a slot or channel plugin of its own name whose state lists the members (`Member`):
//! each plugin's identity, kind, name, levels and saved state. The chain is built from that list
//! (`App::sync_containers`) and plays as the slot's effect or the channel's instrument (`os_engine::chain::Chain`). A
//! container is named by its place, a track and a slot, the slot [`CHANNEL`] for a channel's (the track then being its
//! rack row). The members' instances are hosted under keys of their own (`plugins::MEMBER_KEY`), for their windows,
//! parameters and presets. A member's parameters and its wet and dry levels are automated and linked as parameters of
//! the container's slot or channel: the member's id and the item packed in the parameter index
//! (`os_model::target::member_item`), so that clips and links follow the member when it moves. Their windows' edits and
//! presets are undo steps by an owner id of their own (`control::command::member_owner`). A wrap points the clips,
//! recorded pattern events and links on the wrapped plugins' parameters at their members (`Moved`). A member has its
//! own name, colour, icon and CPU switches, as a slot's plugin has, saved with the container.
//!
//! An opened project's mixer slots holding the original's Patcher open as containers when their patch is one plain
//! serial chain of effects (slice 5's serial part, [`open_patchers`]); a Shift+drop of the browser's container entry on
//! a slot or channel wraps its plugin as the menu does (`App::drop_container_on_slot`, `App::drop_container_on_rack`).
// spec: plugins/patcher/README.md §3.1, §3.3, §4 slices 1, 3 and 5, §4.1, §4.2, §4.3, §4.4, §4.5

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
pub use crate::edit::container::*;

use os_engine::chain::{self, Chain};
pub use os_engine::chain::{AudioEndpoint, AudioRoute, MACRO_COUNT, MAX_MACRO_LINKS, MacroControl, MacroLink, NoteRoute};
use os_model::target::{self, Target as Auto, MEMBER_IDS, MEMBER_WET};
use os_model::{Id, Project};

use crate::plugins::{fx_key, fx_of, Hosted, Plugins, FX_KEY, MEMBER_KEY};

/// The slot plugin name a container is kept under (Lemon Studio's own; the original's Patcher slots whose patch is a
/// plain serial chain open as containers, [`open_patchers`]).
pub const CONTAINER: &str = "Lemon Container";

/// The state's first bytes and version (1: without the members' ids; 2: without their kinds; 3: without their CPU
/// switches, names, colours and icons; 4: without explicit stereo audio routes; 5: without note inputs;
/// 6: without macros; 7: without connections between note ports; 8: without auxiliary audio ports;
/// 9: without auxiliary outputs at the container boundary; 10: without instrument output assignments;
/// 11: without auxiliary inputs at the container boundary and mixer input assignments;
/// 12: without named event cable source ports).
pub const MAGIC: &[u8; 4] = b"LCNT";
const AUDIO_ROUTES: u32 = 5;
const NOTE_INPUTS: u32 = 6;
const MACROS: u32 = 7;
const NOTE_ROUTES: u32 = 8;
const AUX_AUDIO: u32 = 9;
const AUX_OUTPUTS: u32 = 10;
pub(crate) const CHANNEL_OUTPUTS: u32 = 11;
pub(crate) const AUX_INPUTS: u32 = 12;
pub const VERSION: u32 = 13;

/// Optional routing layers. A missing layer keeps the serial stack's original defaults.
#[derive(Default)]
pub(crate) struct Wiring {
    pub audio: Option<Vec<AudioRoute>>,
    pub notes: Option<Vec<u32>>,
    pub macros: Vec<MacroControl>,
    pub note_routes: Vec<NoteRoute>,
    /// Instrument auxiliary bus to stable Mixer track ID.
    pub channel_outputs: BTreeMap<u8, u32>,
    /// Physical effect input bus to the ID of its sending Mixer track. Bus zero is the main input.
    pub slot_inputs: BTreeMap<u8, u32>,
}

impl Wiring {
    pub fn uses_auxiliary_audio(&self) -> bool {
        self.audio.iter().flatten().any(|route|
            matches!(route.from, AudioEndpoint::MemberAux(..) | AudioEndpoint::InputAux(_))
                || matches!(route.to, AudioEndpoint::MemberAux(..) | AudioEndpoint::OutputAux(_))
        )
    }

    pub fn connected_outputs(&self) -> impl Iterator<Item = u8> + '_ {
        self.audio.iter().flatten().filter_map(|route| match route.to {
            AudioEndpoint::OutputAux(bus) => Some(bus),
            _ => None,
        })
    }

    pub fn output_buses(&self) -> usize {
        self.connected_outputs().max().map_or(0, |bus| usize::from(bus) + 1)
    }

    pub fn connected_inputs(&self) -> impl Iterator<Item = u8> + '_ {
        self.audio.iter().flatten().filter_map(|route| match route.from {
            AudioEndpoint::InputAux(bus) => Some(bus),
            _ => None,
        })
    }

    pub fn uses_input_ports(&self) -> bool {
        !self.slot_inputs.is_empty() || self.connected_inputs().next().is_some()
    }
}

/// A member's kind in the state (version 3): bit 0 set for an instrument.
const INSTRUMENT: u32 = 1;

/// A member's CPU switches in the state (version 4), the bits of a plugin window record's flags (spec: ui/plugin-
/// window.md "CPU"): Smart disable (Auto-bypass when silent) and Allow threaded processing.
const SMART_DISABLE: u32 = 0x20;
const THREADED: u32 = 0x40;

/// A member's colour in the state (version 4): this bit over 0xRRGGBB, 0 for none.
const HAS_COLOR: u32 = 0x0100_0000;

/// The slot a channel's container is named by: a container's place is (rack row, `CHANNEL`) on a channel, (track,
/// slot) in the mixer.
pub const CHANNEL: u8 = 0xFF;

/// One plugin of a container, as the project keeps it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Member {
    /// Its number in the container, kept while it is moved (an edit keeps its instance and window).
    pub id: u32,
    /// An instrument (it plays the channel's notes; a channel's container only), else an effect.
    pub instrument: bool,
    /// The plugin's identity (`os_host::Descriptor::uid`) and name.
    pub uid: String,
    pub name: String,
    /// The output is `wet` times the effect's output plus `dry` times its input.
    pub wet: f32,
    pub dry: f32,
    /// The plugin's own saved state (empty: the plugin's defaults).
    pub state: Vec<u8>,
    /// Its CPU switches, as a slot's plugin has them (spec: plugins/patcher/README.md §4.5): Auto-bypass when silent
    /// passes an effect member by while it is silent (`os_engine::chain`); Allow threaded processing is kept.
    pub cpu: os_model::PluginCpu,
    /// A name typed for it (Rename, color and icon...), shown in place of its plugin's; its colour and icon (§4.5).
    pub label: Option<String>,
    pub color: Option<os_model::Rgb>,
    pub icon: Option<crate::icon::Icon>,
}

impl Member {
    /// What the member is shown as: the name typed for it, else its plugin's.
    pub fn shown(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.name)
    }
}

/// The state of a container slot: the members in order.
pub fn encode(members: &[Member]) -> Vec<u8> {
    encode_routed(members, None)
}

pub(crate) fn encode_routed(members: &[Member], routes: Option<&[AudioRoute]>) -> Vec<u8> {
    encode_with_wiring(members, &Wiring { audio: routes.map(<[AudioRoute]>::to_vec), ..Wiring::default() })
}

pub(crate) fn encode_with_wiring(members: &[Member], wiring: &Wiring) -> Vec<u8> {
    let mut b = MAGIC.to_vec();
    let version = if wiring.note_routes.iter().any(|route| route.source_port.is_some()) { VERSION }
        else if wiring.uses_input_ports() { AUX_INPUTS }
        else if !wiring.channel_outputs.is_empty() { CHANNEL_OUTPUTS }
        else if wiring.output_buses() > 0 { AUX_OUTPUTS }
        else if wiring.uses_auxiliary_audio() { AUX_AUDIO }
        else if !wiring.note_routes.is_empty() { NOTE_ROUTES }
        else if !wiring.macros.is_empty() { MACROS }
        else if wiring.notes.is_some() { NOTE_INPUTS }
        else if wiring.audio.is_some() { AUDIO_ROUTES }
        else { 4 };
    b.extend(version.to_le_bytes());
    b.extend((members.len() as u32).to_le_bytes());
    let bytes = |b: &mut Vec<u8>, v: &[u8]| {
        b.extend((v.len() as u32).to_le_bytes());
        b.extend_from_slice(v);
    };
    for m in members {
        b.extend(m.id.to_le_bytes());
        b.extend((if m.instrument { INSTRUMENT } else { 0 }).to_le_bytes());
        bytes(&mut b, m.uid.as_bytes());
        bytes(&mut b, m.name.as_bytes());
        b.extend(m.wet.to_le_bytes());
        b.extend(m.dry.to_le_bytes());
        bytes(&mut b, &m.state);
        // Version 4: the CPU switches, the name typed, the colour and the icon's name (empty: none).
        let cpu = if m.cpu.smart_disable { SMART_DISABLE } else { 0 } | if m.cpu.threaded { THREADED } else { 0 };
        b.extend(cpu.to_le_bytes());
        bytes(&mut b, m.label.as_deref().unwrap_or_default().as_bytes());
        let color = m.color.map_or(0, |c| HAS_COLOR | u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b));
        b.extend(color.to_le_bytes());
        bytes(&mut b, icon_name(m.icon).as_bytes());
    }
    if let Some(routes) = &wiring.audio {
        // Zero stands for the container's input in the source column and its output in the destination column.
        let bus = |p| match p {
            AudioEndpoint::MemberAux(_, bus) | AudioEndpoint::InputAux(bus) | AudioEndpoint::OutputAux(bus) => u32::from(bus) + 1,
            _ => 0,
        };
        b.extend((routes.len() as u32).to_le_bytes());
        for route in routes {
            b.extend(route.from.member().unwrap_or(0).to_le_bytes());
            b.extend(route.to.member().unwrap_or(0).to_le_bytes());
            b.extend(route.gain.to_le_bytes());
            if version >= AUX_AUDIO {
                b.extend((bus(route.from) | (bus(route.to) << 8)).to_le_bytes());
            }
        }
    } else if version >= NOTE_INPUTS {
        b.extend(u32::MAX.to_le_bytes());
    }
    if let Some(notes) = &wiring.notes {
        b.extend((notes.len() as u32).to_le_bytes());
        for id in notes {
            b.extend(id.to_le_bytes());
        }
    } else if version >= MACROS {
        b.extend(u32::MAX.to_le_bytes());
    }
    if version >= MACROS {
        b.extend((wiring.macros.len() as u32).to_le_bytes());
        for m in &wiring.macros {
            b.extend(u32::from(m.id).to_le_bytes());
            bytes(&mut b, m.name.as_bytes());
            b.extend(m.value.to_le_bytes());
            b.extend((m.links.len() as u32).to_le_bytes());
            for link in &m.links {
                b.extend(link.member.to_le_bytes());
                b.extend(u32::from(link.item).to_le_bytes());
                b.extend(link.low.to_le_bytes());
                b.extend(link.high.to_le_bytes());
                b.extend(link.restore.to_le_bytes());
            }
        }
    }
    if version >= NOTE_ROUTES {
        b.extend((wiring.note_routes.len() as u32).to_le_bytes());
        for route in &wiring.note_routes {
            b.extend(route.from.to_le_bytes());
            b.extend(route.to.to_le_bytes());
            if version == VERSION {
                b.extend(route.source_port.unwrap_or(u32::MAX).to_le_bytes());
            }
        }
    }
    let mut write_assignments = |choices: &BTreeMap<u8, u32>| {
        b.extend((choices.len() as u32).to_le_bytes());
        for (&bus, &track) in choices {
            b.extend(u32::from(bus).to_le_bytes());
            b.extend(track.to_le_bytes());
        }
    };
    if version >= CHANNEL_OUTPUTS {
        write_assignments(&wiring.channel_outputs);
    }
    if version >= AUX_INPUTS {
        write_assignments(&wiring.slot_inputs);
    }
    b
}

/// The name an icon is saved by: its name in the Change icon... list (empty: none).
fn icon_name(icon: Option<crate::icon::Icon>) -> &'static str {
    icon.and_then(|i| crate::icon::ICONS.iter().find(|(_, x)| *x == i)).map_or("", |(name, _)| name)
}

/// The icon saved as `name` (a name the list does not have: none).
fn icon_named(name: &str) -> Option<crate::icon::Icon> {
    crate::icon::ICONS.iter().find(|(n, _)| *n == name).map(|(_, i)| *i)
}

/// The members a container slot's state lists; `None` for bytes that are not one.
pub fn decode(b: &[u8]) -> Option<Vec<Member>> {
    Some(decode_routed(b)?.0)
}

pub fn has_audio_routes(b: &[u8]) -> bool {
    version(b) == Some(AUDIO_ROUTES)
        || (version(b).is_some_and(|v| v >= NOTE_INPUTS) && decode_routed(b).is_some_and(|(_, w)| w.audio.is_some()))
}

pub fn has_note_inputs(b: &[u8]) -> bool {
    version(b) == Some(NOTE_INPUTS)
        || (version(b).is_some_and(|v| v >= MACROS) && decode_routed(b).is_some_and(|(_, w)| w.notes.is_some()))
}

pub fn has_macros(b: &[u8]) -> bool {
    version(b) == Some(MACROS)
        || (version(b).is_some_and(|v| v >= NOTE_ROUTES) && decode_routed(b).is_some_and(|(_, w)| !w.macros.is_empty()))
}

pub fn has_note_routes(b: &[u8]) -> bool {
    version(b) == Some(NOTE_ROUTES)
        || (version(b).is_some_and(|v| v >= AUX_AUDIO) && decode_routed(b).is_some_and(|(_, w)| !w.note_routes.is_empty()))
}

pub(crate) fn version(b: &[u8]) -> Option<u32> {
    if !b.starts_with(MAGIC) {
        return None;
    }
    Some(u32::from_le_bytes(b.get(4..8)?.try_into().ok()?))
}

pub(crate) fn valid_note_inputs(list: &[Member], ids: &[u32]) -> bool {
    ids.iter().enumerate().all(|(at, &id)| {
        id != 0 && !ids[..at].contains(&id) && list.iter().any(|m| m.id == id && m.instrument)
    })
}

pub(crate) fn validate_wiring(list: &[Member], wiring: &Wiring) -> Result<(), &'static str> {
    let is_instrument = |id| list.iter().any(|m| m.id == id && m.instrument);
    if wiring.note_routes.iter().any(|r| !is_instrument(r.from) || !is_instrument(r.to)) {
        return Err("Connect note routes between instrument members");
    }
    if wiring.audio.iter().flatten().any(|route|
        matches!(route.to, AudioEndpoint::MemberAux(id, _) if is_instrument(id))
    ) {
        return Err("Connect auxiliary audio inputs to effect members");
    }
    let ids: Vec<_> = list.iter().map(|m| m.id).collect();
    chain::validate_graph(&ids, wiring.audio.as_deref(), &wiring.note_routes)
}

pub(crate) fn decode_routed(b: &[u8]) -> Option<(Vec<Member>, Wiring)> {
    if b.get(..4)? != MAGIC {
        return None;
    }
    let mut at = 4;
    let word = |at: &mut usize| -> Option<u32> {
        let w = u32::from_le_bytes(b.get(*at..*at + 4)?.try_into().ok()?);
        *at += 4;
        Some(w)
    };
    let bytes = |at: &mut usize| -> Option<Vec<u8>> {
        let n = word(at)? as usize;
        let s = b.get(*at..at.checked_add(n)?)?.to_vec();
        *at += n;
        Some(s)
    };
    let version = word(&mut at)?;
    if !(1..=VERSION).contains(&version) {
        return None;
    }
    let count = word(&mut at)?;
    let mut v = Vec::new();
    for i in 0..count {
        let id = if version >= 2 { word(&mut at)? } else { i + 1 };
        let instrument = version >= 3 && word(&mut at)? & INSTRUMENT != 0;
        let uid = String::from_utf8(bytes(&mut at)?).ok()?;
        let name = String::from_utf8(bytes(&mut at)?).ok()?;
        let wet = f32::from_bits(word(&mut at)?);
        let dry = f32::from_bits(word(&mut at)?);
        let state = bytes(&mut at)?;
        let mut m = Member { id, instrument, uid, name, wet, dry, state, ..Member::default() };
        if version >= 4 {
            let cpu = word(&mut at)?;
            m.cpu = os_model::PluginCpu { threaded: cpu & THREADED != 0, smart_disable: cpu & SMART_DISABLE != 0 };
            m.label = Some(String::from_utf8(bytes(&mut at)?).ok()?).filter(|l| !l.is_empty());
            let c = word(&mut at)?;
            m.color = (c & HAS_COLOR != 0).then(|| os_model::Rgb::new((c >> 16) as u8, (c >> 8) as u8, c as u8));
            m.icon = icon_named(std::str::from_utf8(&bytes(&mut at)?).ok()?);
        }
        v.push(m);
    }
    let mut wiring = Wiring::default();
    if version >= AUDIO_ROUTES {
        let count = word(&mut at)?;
        if version == AUDIO_ROUTES || count != u32::MAX {
            let count = usize::try_from(count).ok()?;
            let route_size = if version >= AUX_AUDIO { 16 } else { 12 };
            if b.len().checked_sub(at)? < count.checked_mul(route_size)? {
                return None;
            }
            let mut edges = Vec::with_capacity(count);
            for _ in 0..count {
                let (from, to, gain) = (word(&mut at)?, word(&mut at)?, f32::from_bits(word(&mut at)?));
                let buses = if version >= AUX_AUDIO { word(&mut at)? } else { 0 };
                if buses > 0xffff {
                    return None;
                }
                let end = |member, bus: u32, terminal| match (member, bus) {
                    (0, 0) => Some(terminal),
                    (0, n) if version >= AUX_OUTPUTS && terminal == AudioEndpoint::Output => Some(AudioEndpoint::OutputAux((n - 1) as u8)),
                    (0, n) if version >= AUX_INPUTS && terminal == AudioEndpoint::Input => Some(AudioEndpoint::InputAux((n - 1) as u8)),
                    (0, _) => None,
                    (id, 0) => Some(AudioEndpoint::Member(id)),
                    (id, n) => Some(AudioEndpoint::MemberAux(id, (n - 1) as u8)),
                };
                edges.push(AudioRoute {
                    from: end(from, buses & 0xff, AudioEndpoint::Input)?,
                    to: end(to, buses >> 8, AudioEndpoint::Output)?,
                    gain,
                });
            }
            wiring.audio = Some(edges);
        }
        if version >= NOTE_INPUTS {
            let count = word(&mut at)?;
            if version == NOTE_INPUTS || count != u32::MAX {
                let count = usize::try_from(count).ok()?;
                if count > v.len() || b.len().checked_sub(at)? < count.checked_mul(4)? {
                    return None;
                }
                let ids = (0..count).map(|_| word(&mut at)).collect::<Option<Vec<_>>>()?;
                if !valid_note_inputs(&v, &ids) {
                    return None;
                }
                wiring.notes = Some(ids);
            }
        }
        if version >= MACROS {
            let count = usize::try_from(word(&mut at)?).ok()?;
            if count > MACRO_COUNT || (version == MACROS && count == 0) {
                return None;
            }
            let mut remaining_links = MAX_MACRO_LINKS;
            for _ in 0..count {
                let id = u8::try_from(word(&mut at)?).ok()?;
                let name = String::from_utf8(bytes(&mut at)?).ok()?;
                let value = f32::from_bits(word(&mut at)?);
                let n = usize::try_from(word(&mut at)?).ok()?;
                remaining_links = remaining_links.checked_sub(n)?;
                let mut links = Vec::with_capacity(n);
                for _ in 0..n {
                    links.push(MacroLink {
                        member: word(&mut at)?,
                        item: u16::try_from(word(&mut at)?).ok()?,
                        low: f32::from_bits(word(&mut at)?),
                        high: f32::from_bits(word(&mut at)?),
                        restore: f32::from_bits(word(&mut at)?),
                    });
                }
                wiring.macros.push(MacroControl { id, name, value, links });
            }
            chain::validate_macros(&v.iter().map(|m| m.id).collect::<Vec<_>>(), &wiring.macros).ok()?;
        }
        if version >= NOTE_ROUTES {
            let count = usize::try_from(word(&mut at)?).ok()?;
            let width = if version == VERSION { 12 } else { 8 };
            if (version == NOTE_ROUTES && count == 0) || count > v.len().saturating_mul(v.len().saturating_sub(1))
                || b.len().checked_sub(at)? < count.checked_mul(width)?
            {
                return None;
            }
            for _ in 0..count {
                let (from, to) = (word(&mut at)?, word(&mut at)?);
                let source_port = if version == VERSION {
                    let id = word(&mut at)?;
                    (id != u32::MAX).then_some(id)
                } else { None };
                wiring.note_routes.push(NoteRoute { from, to, source_port });
            }
        }
        let assignments = |at: &mut usize, limit: usize| -> Option<BTreeMap<u8, u32>> {
            let count = usize::try_from(word(at)?).ok()?;
            if count > limit || b.len().checked_sub(*at)? < count * 8 {
                return None;
            }
            let mut choices = BTreeMap::new();
            for _ in 0..count {
                let bus = u8::try_from(word(at)?).ok()?;
                let track = word(at)?;
                if usize::from(bus) >= limit || track == 0 || choices.insert(bus, track).is_some() {
                    return None;
                }
            }
            Some(choices)
        };
        if version >= CHANNEL_OUTPUTS {
            wiring.channel_outputs = assignments(&mut at, os_engine::MAX_HOSTED_AUX_INPUTS)?;
        }
        if version >= AUX_INPUTS {
            wiring.slot_inputs = assignments(&mut at, os_engine::MAX_HOSTED_AUX_INPUTS + 1)?;
        }
        if (version == AUX_AUDIO && !wiring.uses_auxiliary_audio()) || (version == AUX_OUTPUTS && wiring.output_buses() == 0)
            || (version == CHANNEL_OUTPUTS && wiring.channel_outputs.is_empty()) || (version == AUX_INPUTS && !wiring.uses_input_ports())
            || (version == VERSION && wiring.note_routes.iter().all(|route| route.source_port.is_none()))
        {
            return None;
        }
        validate_wiring(&v, &wiring).ok()?;
        if at != b.len() {
            return None;
        }
    }
    Some((v, wiring))
}

#[cfg(test)]
mod routing_tests {
    use super::*;

    #[test]
    fn auxiliary_buses_keep_existing_macro_and_note_connections_in_the_same_patch() {
        let members = [
            Member { id: 1, instrument: true, ..Member::default() },
            Member { id: 2, instrument: true, ..Member::default() },
            Member { id: 3, ..Member::default() },
        ];
        let mut wiring = Wiring {
            audio: Some(vec![AudioRoute { from: AudioEndpoint::Member(3), to: AudioEndpoint::Output, gain: 1.0 }]),
            notes: Some(vec![1]),
            note_routes: vec![NoteRoute { from: 1, to: 2, source_port: None }],
            macros: vec![MacroControl { id: 0, name: "Mix".into(), value: 0.5, links: vec![MacroLink {
                member: 3, item: MEMBER_WET, low: 0.0, high: 1.0, restore: 0.75,
            }] }],
            ..Wiring::default()
        };
        let legacy = encode_with_wiring(&members, &wiring);
        assert_eq!(version(&legacy), Some(NOTE_ROUTES));
        let routes = wiring.audio.as_mut().unwrap();
        routes.push(AudioRoute { from: AudioEndpoint::MemberAux(2, 1), to: AudioEndpoint::MemberAux(3, 2), gain: 0.25 });
        let packed = encode_with_wiring(&members, &wiring);
        assert_eq!(version(&packed), Some(AUX_AUDIO));
        let (decoded, back) = decode_routed(&packed).unwrap();
        assert_eq!(decoded, members);
        assert_eq!(back.audio, wiring.audio);
        assert_eq!(back.notes, wiring.notes);
        assert_eq!(back.note_routes, wiring.note_routes);
        assert_eq!(back.macros, wiring.macros);
        assert_eq!(encode_with_wiring(&decoded, &back), packed);

        wiring.audio.as_mut().unwrap().push(AudioRoute {
            from: AudioEndpoint::MemberAux(2, 1), to: AudioEndpoint::OutputAux(4), gain: 0.5,
        });
        let exposed = encode_with_wiring(&members, &wiring);
        assert_eq!(version(&exposed), Some(AUX_OUTPUTS));
        let (_, back) = decode_routed(&exposed).unwrap();
        assert_eq!(back.audio, wiring.audio);
        assert_eq!(back.output_buses(), 5);
        wiring.channel_outputs.insert(4, 501);
        let assigned = encode_with_wiring(&members, &wiring);
        assert_eq!(version(&assigned), Some(CHANNEL_OUTPUTS));
        let (decoded, back) = decode_routed(&assigned).unwrap();
        assert_eq!(back.channel_outputs, wiring.channel_outputs);
        assert_eq!(encode_with_wiring(&decoded, &back), assigned);
        wiring.audio.as_mut().unwrap().push(AudioRoute {
            from: AudioEndpoint::InputAux(3), to: AudioEndpoint::MemberAux(3, 0), gain: 1.0,
        });
        wiring.slot_inputs.insert(4, 502);
        let inputs = encode_with_wiring(&members, &wiring);
        assert_eq!(version(&inputs), Some(AUX_INPUTS));
        let (decoded, back) = decode_routed(&inputs).unwrap();
        assert_eq!(back.slot_inputs, wiring.slot_inputs);
        assert_eq!(back.channel_outputs, wiring.channel_outputs);
        assert_eq!(back.audio, wiring.audio);
        assert_eq!(encode_with_wiring(&decoded, &back), inputs);

        wiring.note_routes[0].source_port = Some(83);
        wiring.note_routes.push(NoteRoute { from: 1, to: 4, source_port: None });
        let mut extended_members = members.to_vec();
        extended_members.push(Member { id: 4, instrument: true, ..Member::default() });
        let named = encode_with_wiring(&extended_members, &wiring);
        assert_eq!(version(&named), Some(VERSION));
        let (decoded, back) = decode_routed(&named).unwrap();
        assert_eq!(back.note_routes, wiring.note_routes);
        assert_eq!(back.audio, wiring.audio);
        assert_eq!(back.macros, wiring.macros);
        assert_eq!(back.slot_inputs, wiring.slot_inputs);
        assert_eq!(back.channel_outputs, wiring.channel_outputs);
        assert_eq!(encode_with_wiring(&decoded, &back), named);
        assert!(decode_routed(&named[..named.len() - 1]).is_none());
        wiring.note_routes.pop();
        wiring.note_routes[0].source_port = None;
        assert_eq!(encode_with_wiring(&members, &wiring), inputs);
        wiring.slot_inputs.clear();
        wiring.audio.as_mut().unwrap().pop();
        assert_eq!(encode_with_wiring(&members, &wiring), assigned);
        wiring.channel_outputs.clear();
        assert_eq!(encode_with_wiring(&members, &wiring), exposed);
        wiring.audio.as_mut().unwrap().pop();
        assert_eq!(encode_with_wiring(&members, &wiring), packed);
        wiring.audio.as_mut().unwrap().pop();
        assert_eq!(encode_with_wiring(&members, &wiring), legacy);
    }
}

/// Whether channel `ch` is a container (its instrument a chain).
pub fn is_container_channel(ch: &os_model::Channel) -> bool {
    ch.kind == os_model::ChannelKind::Plugin && ch.plugin.as_deref() == Some(CONTAINER)
}

/// The state of the container at place (`t`, `k`): slot `k` of track `t`, or rack row `t`'s for `k` = [`CHANNEL`].
pub fn state_in(p: &Project, t: u16, k: u8) -> Option<&[u8]> {
    if k == CHANNEL {
        let ch = p.channels.get(usize::from(t)).filter(|c| is_container_channel(c))?;
        return ch.plugin_state.as_deref().or(Some(&[][..]));
    }
    let slot = p.mixer.iter().find(|m| m.index == t)?.slots.get(usize::from(k))?.as_ref()?;
    (slot.name == CONTAINER).then_some(slot.state.as_slice())
}

/// `state_in` to write.
pub fn state_in_mut(p: &mut Project, t: u16, k: u8) -> Option<&mut Vec<u8>> {
    if k == CHANNEL {
        let ch = p.channels.get_mut(usize::from(t)).filter(|c| is_container_channel(c))?;
        return Some(ch.plugin_state.get_or_insert_with(Vec::new));
    }
    let slot = p.mixer.iter_mut().find(|m| m.index == t)?.slots.get_mut(usize::from(k))?.as_mut()?;
    (slot.name == CONTAINER).then_some(&mut slot.state)
}

/// A level knob's hint: "Lemon Limiter wet: 60%".
pub fn level_text(name: &str, wet: bool, v: f32) -> String {
    format!("{name} {}: {:.0}%", if wet { "wet" } else { "dry" }, v * 100.0)
}

/// The `Plugins::containers` key of the container at place (`t`, `k`): its slot's `fx_key`, or its channel's row.
pub fn place_key(t: u16, k: u8) -> usize {
    if k == CHANNEL {
        usize::from(t)
    } else {
        fx_key(t, k)
    }
}

/// The place of the container under `Plugins::containers` key `key` (`place_key`'s other way).
pub fn key_place(key: usize) -> Option<(u16, u8)> {
    if key < FX_KEY {
        return Some((u16::try_from(key).ok()?, CHANNEL));
    }
    fx_of(key)
}

/// The wet and dry levels of a slot at stored mix `mix` (0..1) and switch `on`, as the slot blends them (spec:
/// audio/mixer.md "An effect slot"): an effect switched off keeps only its dry part (the manual's "mix 0").
pub fn levels(mix: f64, on: bool) -> (f32, f32) {
    if !on {
        return (0.0, 1.0);
    }
    let d = os_dsp::mixer::dry_level((mix.clamp(0.0, 1.0) * 12800.0).round() as i32);
    (1.0 - d, d)
}

/// A container being played: the slot's or channel's id, the state its chain was built from, the members' instances
/// and the chain.
pub struct Live {
    pub id: Id,
    /// The slot's state the chain was built from: compared every tick, decoded only when it changed.
    src: Vec<u8>,
    wiring: Wiring,
    /// The members' ids and identities by position (another list rebuilds the chain; other levels only set them).
    pub shape: Vec<(u32, String)>,
    /// Whether it plays a channel (its members' instruments play the channel's notes).
    pub channel: bool,
    /// The members' `hosted` keys by position (`None`: its effect was not found, left out of the chain).
    pub keys: Vec<Option<usize>>,
    pub fx: Arc<Mutex<Chain>>,
    note_sources: Vec<u32>,
    note_ports: BTreeMap<u32, Vec<os_engine::NoteOutputPort>>,
    note_only: Vec<u32>,
    audio_ports: BTreeMap<u32, MemberAudioPorts>,
    scan_generation: u64,
}

impl Live {
    pub(crate) fn output_names(&self) -> Vec<String> {
        (1..=self.wiring.output_buses()).map(|n| format!("Auxiliary {n}")).collect()
    }

    pub(crate) fn input_names(&self) -> Vec<Option<String>> {
        let mut names = Vec::new();
        for bus in self.wiring.connected_inputs().map(usize::from) {
            names.resize_with(names.len().max(bus + 1), || None);
            names[bus] = Some(format!("Auxiliary {}", bus + 1));
        }
        names
    }
}

pub struct MemberAudioPorts {
    inputs: Vec<Option<String>>,
    outputs: Vec<Option<String>>,
}

pub fn auxiliary_audio_ports(s: &crate::session::Session, t: u16, k: u8, member: u32, output: bool) -> &[Option<String>] {
    let Some(ports) = s.plugins.containers.get(&place_key(t, k)).and_then(|live| live.audio_ports.get(&member)) else {
        return &[];
    };
    if output { &ports.outputs } else { &ports.inputs }
}

pub fn sends_notes(s: &crate::session::Session, row: u16, member: u32) -> bool {
    s.plugins.containers.get(&place_key(row, CHANNEL)).is_some_and(|live| live.note_sources.contains(&member))
}

pub fn note_output_ports(s: &crate::session::Session, row: u16, member: u32) -> &[os_engine::NoteOutputPort] {
    s.plugins.containers.get(&place_key(row, CHANNEL))
        .and_then(|live| live.note_ports.get(&member)).map(Vec::as_slice).unwrap_or_default()
}

pub(crate) fn is_note_only(s: &crate::session::Session, row: u16, member: u32) -> bool {
    s.plugins.containers.get(&place_key(row, CHANNEL)).is_some_and(|live| live.note_only.contains(&member))
}

// Keep an unavailable member's place in a routed graph so that its wires still carry audio.
struct MissingEffect;

impl os_engine::HostedEffect for MissingEffect {
    fn process_fx(&mut self, _: u32, _: &mut [f32], _: &mut [f32]) {}
}

struct MissingInstrument;

impl os_engine::Instrument for MissingInstrument {
    fn note_on(&mut self, _: u32, _: u8, _: f32) {}
    fn note_off(&mut self, _: u32, _: u8) {}
    fn process(&mut self, _: u32, left: &mut [f32], right: &mut [f32]) {
        left.fill(0.0);
        right.fill(0.0);
    }
}

fn member_index(plugins: &Plugins, member: &Member, channel: bool) -> Option<usize> {
    match (member.instrument, channel) {
        (true, true) => plugins.index_of_uid(&member.uid),
        (true, false) => None,
        (false, _) => plugins.effect_index_of_uid(&member.uid),
    }
}

fn instantiate_member(plugins: &mut Plugins, member: &Member, index: usize) -> Option<os_host::SharedPlugin> {
    let state = (!member.state.is_empty()).then_some(member.state.as_slice());
    if member.instrument {
        plugins.instantiate(index, state)
    } else {
        plugins.instantiate_effect(index, state)
    }.ok().map(|(plugin, _)| plugin)
}

pub fn shape(members: &[Member]) -> Vec<(u32, String)> {
    members.iter().map(|m| (m.id, m.uid.clone())).collect()
}

/// The undo step names of the menu entries.
/// The slot menu's Wrap in container and the channel menu's (the original's Patcherize) are named alike.
pub const WRAP: &str = "Wrap in container";
pub const WRAP_ALL: &str = "Wrap all in container";
pub const REMOVE: &str = "Remove effect from container";
pub const MOVE: &str = "Move effect in container";
pub const ADD: &str = "Add effect to container";
pub const ADD_INSTRUMENT: &str = "Add instrument to container";
pub const REPLACE: &str = "Replace effect in container";
pub const LEVEL: &str = "Effect level in container";

/// The undo step names of a member's own name, colour and icon (its CPU switches' are a slot's: `playlist::
/// flip_plugin_cpu`).
pub const NAME: &str = "Effect name in container";
pub const COLOR: &str = "Effect color in container";
pub const ICON: &str = "Effect icon in container";

/// A new instrument member's levels: its sound added to what the members before it put out (a layer).
pub const INSTRUMENT_LEVELS: (f32, f32) = (1.0, 1.0);

/// The most effects a container holds (the ids its members' automation targets have room for).
pub const MAX_MEMBERS: usize = MEMBER_IDS as usize;

/// The container's window (Lemon Studio's design: spec plugins/patcher/README.md §4.3): where it is, the container it
/// shows, and the levels that container's chain plays, read every tick (`App::mirror_levels`) so that an automated
/// level turns its knob.
#[derive(Debug, Clone)]
pub struct ContainerUi {
    pub pos: (f32, f32),
    /// The place of the container shown: track and slot, or rack row and [`CHANNEL`].
    pub at: (u16, u8),
    /// The chain's wet and dry by member id, as last read.
    pub live: BTreeMap<u32, (f32, f32)>,
    pub panel: Panel,
    pub route_from: Option<AudioEndpoint>,
    /// Custom 2D node positions in the Patcher visual graph canvas (relative to canvas top-left).
    pub node_pos: BTreeMap<AudioEndpoint, (f32, f32)>,
}

impl Default for ContainerUi {
    fn default() -> Self {
        ContainerUi {
            pos: (420.0, 160.0),
            at: (0, 0),
            live: BTreeMap::new(),
            panel: Panel::Members,
            route_from: None,
            node_pos: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Members,
    Audio,
    Notes,
    Macros,
}

/// What the window's controls do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CAct {
    /// Member `.0`'s name (its place in the list): opens its window; a right click, its menu.
    Open(usize),
    /// Member `.0`'s ▸ button: its menu.
    Menu(usize),
    /// Add effect: the effect list of an empty slot (a channel's container: the instruments too).
    Add,
    Presets,
    Panel(Panel),
    ToggleNoteInput(u32),
    RestoreNoteInputs,
    NoteRouteMenu(u32),
    AudioSource(AudioEndpoint),
    AudioDestination(AudioEndpoint),
    AuxiliaryAudioPorts(u32, bool),
    ContainerAudioInputs,
    ContainerAudioOutputs,
    ChannelOutputTracks,
    RestoreSerial,
    GraphNode(AudioEndpoint),
    AutoLayout,
    AddMacro,
    MacroMenu(u8),
}

/// What the container's list does to a member.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    /// Opens its plugin window (no undo step).
    Open,
    Up,
    Down,
    Remove,
}

pub fn pct(v: f32) -> i32 {
    (v * 100.0).round() as i32
}

/// Every container member's CPU switches in project `p`, for `f` to read or change (Switch auto-bypass for all plugins,
/// `mixer::switch_auto_bypass`); a container whose members `f` changed is written again.
/// `each_member_cpu` reading: `f` sees each member's CPU settings.
pub fn each_member_cpu_of(p: &Project, mut f: impl FnMut(&os_model::PluginCpu)) {
    let slots = p.mixer.iter().flat_map(|m| m.slots.iter().flatten()).filter(|s| s.name == CONTAINER).map(|s| &s.state);
    let channels = p.channels.iter().filter(|c| is_container_channel(c)).filter_map(|c| c.plugin_state.as_ref());
    for b in slots.chain(channels) {
        for m in decode(b).unwrap_or_default() {
            f(&m.cpu);
        }
    }
}

pub fn each_member_cpu(p: &mut Project, mut f: impl FnMut(&mut os_model::PluginCpu)) {
    let slots = p.mixer.iter_mut().flat_map(|m| m.slots.iter_mut().flatten()).filter(|s| s.name == CONTAINER).map(|s| &mut s.state);
    let channels = p.channels.iter_mut().filter(|c| is_container_channel(c)).filter_map(|c| c.plugin_state.as_mut());
    for b in slots.chain(channels) {
        let Some((mut list, wiring)) = decode_routed(b) else { continue };
        let before = list.clone();
        list.iter_mut().for_each(|m| f(&mut m.cpu));
        if list != before {
            *b = encode_with_wiring(&list, &wiring);
        }
    }
}

/// What an edit of the container at place (`t`, `k`) changes, for its undo step: its track, or its channel.
pub fn region(t: u16, k: u8) -> crate::control::command::Region {
    use crate::control::command::Region;
    if k == CHANNEL {
        Region::Channel(usize::from(t))
    } else {
        Region::Track(t)
    }
}

/// The smallest id no member of `list` has, up to the targets' limit (`None`: the container is full).
pub fn free_id(list: &[Member]) -> Option<u32> {
    (1..=MEMBER_IDS).find(|id| list.iter().all(|m| m.id != *id))
}

pub fn label(i: usize, m: &Member) -> String {
    format!("{}. {} (wet {}%, dry {}%)", i + 1, m.shown(), pct(m.wet), pct(m.dry))
}

/// Before an edit of the containers' lists: each member's state as its instance holds it now, so that the edit (and its
/// undo) keeps what was set in the members' windows. A save stores them the same way (`project_plugins::store_hosted`).
/// `store_members` on the session's project.
pub fn store_members_in(s: &mut crate::session::Session) {
    store_members(s.project.get_mut(), &s.plugins);
}

pub fn store_members(proj: &mut Project, plugins: &Plugins) {
    for &key in plugins.containers.keys() {
        let Some((t, k)) = key_place(key) else { continue };
        let Some(p) = state_in_mut(proj, t, k) else { continue };
        if let Some(state) = capture_live_members(p, plugins, key) {
            *p = state;
        }
    }
}

/// Captures the Container without editing the project or resetting its saved point.
pub fn snapshot_state(s: &crate::session::Session, t: u16, k: u8) -> Option<Vec<u8>> {
    let bytes = state_in(&s.project, t, k)?;
    Some(capture_live_members(bytes, &s.plugins, place_key(t, k)).unwrap_or_else(|| bytes.to_vec()))
}

fn capture_live_members(bytes: &[u8], plugins: &Plugins, key: usize) -> Option<Vec<u8>> {
    let live = plugins.containers.get(&key)?;
    let (mut list, wiring) = decode_routed(bytes)?;
    let mut changed = false;
    for m in &mut list {
        let Some(at) = live.shape.iter().position(|s| (s.0, s.1.as_str()) == (m.id, m.uid.as_str())) else { continue };
        let Some(key) = live.keys[at] else { continue };
        if let Some(state) = plugins.state(key).filter(|st| *st != m.state) {
            m.state = state;
            changed = true;
        }
    }
    changed.then(|| encode_with_wiring(&list, &wiring))
}

/// A plugin a wrap moved into a container (Lemon Studio's design, spec: plugins/patcher/README.md §4.5): where it was,
/// and which member it became.
#[derive(Debug, Clone, PartialEq)]
pub struct Move {
    /// Its place before: slot `.1` of mixer track `.0`, or rack row `.0`'s channel for [`CHANNEL`].
    pub from: (u16, u8),
    pub ids: Ids,
}

/// The member a moved plugin became: one member's id, or for a container wrapped again (Wrap all) its members' ids, old
/// and new.
#[derive(Debug, Clone, PartialEq)]
pub enum Ids {
    Plugin(u32),
    Members(Vec<(u32, u32)>),
}

impl Ids {
    /// The container item that parameter `i` of the moved plugin (or item `i` of the moved container) is now; `None`
    /// for a plugin parameter past a member's room (index 2046 and up, spec §4.2) or a member that is not there.
    pub fn item(&self, i: u16) -> Option<u16> {
        match self {
            Ids::Plugin(id) => target::member_item(*id, i).filter(|_| i < MEMBER_WET),
            Ids::Members(ids) => {
                let (old, item) = target::member_of(i)?;
                target::member_item(ids.iter().find(|p| p.0 == old)?.1, item)
            }
        }
    }
}

/// What a wrap moved into the container at place `to` (a slot, or a rack row's channel of index `index`): the
/// automation targets and remote control links naming the moved plugins' parameters follow them onto the members.
#[derive(Debug, Clone, PartialEq)]
pub struct Moved {
    pub to: (u16, u8),
    /// The channel's index (automation names a channel by it), for a channel's container.
    pub index: u16,
    pub moves: Vec<Move>,
}

/// The hint bar's note on the targets a wrap could not move ("" for none).
pub fn stuck_text(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => "; 1 automation target past parameter 2046 left as it was".into(),
        n => format!("; {n} automation targets past parameter 2046 left as they were"),
    }
}

/// The member a node of the original's Patcher opens as, its plugin found among `effects` the way a plain mixer slot
/// holding that plugin is played on opening (spec: plugins/patcher/state.md §7):
/// 1. with the "installed native plugins first" setting, the installed native plugin (`App::host_native`);
/// 2. an FL effect a Lemon effect recreates: that effect, with the state its reader makes of the node's stream
///    (`App::sync_effects`);
/// 3. a wrapped plugin (the wrapper's stream, `flp/events/plugins.md` §4): the plugin `project_plugins::find` gives,
///    from its defaults when it is a copy in another format (`App::sync_wrapped`);
/// 4. else the installed native plugin of that name.
///
/// A plugin not found is kept with its stream, and the chain passes it by, as a container's member that is not found
/// always is (a plain slot keeps its bytes and plays nothing). Lemon Studio's own: the effects the engine plays for a
/// plain slot without a plugin instance (`os_engine::effects::from_slot`, Fruity Stereo Shaper) are not found here, as
/// a container's members are plugin instances.
fn member_of(n: &os_flp::patcher::Node, effects: &[crate::plugins::Available]) -> Member {
    use crate::plugins::{recreation_of, recreation_state_from_fl, EDISON_FILE_NAME, EQ_FILE_NAME, LEMON_EQ, LOVE_PHILTER_FILE_NAME, MAXIMUS_FILE_NAME, PRESS, PULP_FILTER, TESLA};
    use crate::project_plugins::{find, find_native, native_first, switched_format};
    let (fl, file) = (n.state.as_slice(), n.plugin.as_str());
    let found = |i: usize, state: Vec<u8>| (effects[i].desc.uid(), effects[i].desc.name.clone(), state);
    let lemon = match file {
        EQ_FILE_NAME => Some(LEMON_EQ),
        LOVE_PHILTER_FILE_NAME => Some(PULP_FILTER),
        MAXIMUS_FILE_NAME => Some(PRESS),
        EDISON_FILE_NAME => Some(TESLA),
        _ => recreation_of(file),
    };
    let wrapped = (file == os_flp::wrapper::WRAPPER).then(|| os_flp::wrapper::decode(fl)).flatten();
    let (uid, name, state) = if let Some(i) = find_native(effects, file).filter(|_| native_first()) {
        found(i, fl.to_vec())
    } else if let Some((i, lemon)) = lemon.and_then(|l| Some((effects.iter().position(|a| a.desc.name == l)?, l))) {
        let state = match file {
            EQ_FILE_NAME => crate::plugins::eq_state_from_fl(fl),
            LOVE_PHILTER_FILE_NAME => crate::plugins::pulp_filter_state_from_fl(fl),
            MAXIMUS_FILE_NAME => crate::plugins::press_state_from_fl(fl),
            EDISON_FILE_NAME => tesla::plugin_state_from_edison(fl),
            _ => recreation_state_from_fl(lemon, fl),
        };
        // No state: the effect's defaults, as for a slot.
        found(i, state.unwrap_or_default())
    } else if let Some(r) = wrapped {
        match find(effects, &r) {
            Some(i) => {
                let other = switched_format(&effects[i].desc, &r);
                found(i, if other.is_none() { r.state } else { Vec::new() })
            }
            None => {
                let format = os_host::Format::parse(&r.format).map_or_else(|| r.format.to_ascii_lowercase(), |f| f.as_str().to_string());
                (format!("{format}:{}", r.id), r.name, r.state)
            }
        }
    } else if let Some(i) = find_native(effects, file) {
        found(i, fl.to_vec())
    } else {
        // A native plugin's identity is its file id (`Descriptor::uid` of a native plugin).
        (format!("native:{file}"), if n.display.is_empty() { file.to_string() } else { n.display.clone() }, fl.to_vec())
    };
    // The node's own name in the map, when the user gave it one (spec: plugins/patcher/state.md §3).
    let label = imported_member_label(n, &name);
    Member { uid, name, wet: 1.0, dry: 0.0, state, label, ..Member::default() }
}

fn imported_member_label(n: &os_flp::patcher::Node, name: &str) -> Option<String> {
    let own = n.name.trim();
    (!own.is_empty() && own != name && own != n.plugin && !own.eq_ignore_ascii_case(&n.display)).then(|| own.to_owned())
}

fn imported_instrument(n: &os_flp::patcher::Node, available: &[crate::plugins::Available]) -> Option<Member> {
    use crate::project_plugins::{find, find_native, native_first, switched_format};
    use os_flp::wrapper;
    let (name, raw) = (n.plugin.as_str(), n.state.as_slice());
    let native = || find_native(available, name).filter(|&i| available[i].desc.is_instrument());
    let stock = || -> Option<(&'static str, Vec<u8>)> {
        match name {
            #[cfg(feature = "stock-trio")]
            crate::osc3::FILE_NAME => Some((crate::osc3::LEMON_TRIO, lemon_3x_osc::params::plugin_state_from_fl(raw))),
            #[cfg(feature = "stock-citrus")]
            crate::citrus::FILE_NAME => Some((crate::citrus::CITRUS, citrus::plugin_state_from_fl(raw))),
            #[cfg(feature = "stock-smith")]
            crate::smith::FILE_NAME => Some((crate::smith::SMITH, smith::plugin_state_from_fl(raw))),
            _ => None,
        }
    };
    let (index, state) = if let Some(i) = native().filter(|_| native_first()) {
        (i, raw.to_vec())
    } else if let Some((i, state)) = stock().and_then(|(plugin, state)| {
        available.iter().position(|a| a.desc.is_instrument() && a.desc.name == plugin).map(|i| (i, state))
    }) {
        (i, state)
    } else if name == wrapper::WRAPPER {
        let saved = wrapper::decode(raw)?;
        let i = find(available, &saved).filter(|&i| available[i].desc.is_instrument())?;
        (i, if switched_format(&available[i].desc, &saved).is_none() { saved.state } else { Vec::new() })
    } else {
        (native()?, raw.to_vec())
    };
    let d = &available[index].desc;
    Some(Member {
        uid: d.uid(), name: d.name.clone(), label: imported_member_label(n, &d.name),
        instrument: true, wet: 1.0, dry: 0.0, state, ..Member::default()
    })
}

fn patch_member_id(order: &[usize], node: usize) -> u32 {
    1 + order.binary_search(&node).expect("the graph lists every linked node") as u32
}

fn patch_routes(graph: &os_flp::patcher::StereoGraph) -> Vec<AudioRoute> {
    use os_flp::patcher::StereoPort;
    let port = |endpoint| match endpoint {
        StereoPort::Input => AudioEndpoint::Input,
        StereoPort::ExternalKey => AudioEndpoint::InputAux(0),
        StereoPort::Output => AudioEndpoint::Output,
        StereoPort::Node(index) => AudioEndpoint::Member(patch_member_id(&graph.members, index)),
        StereoPort::NodeKey(index) => AudioEndpoint::MemberAux(patch_member_id(&graph.members, index), 0),
    };
    graph.routes.iter().map(|e| AudioRoute { from: port(e.from), to: port(e.to), gain: e.level }).collect()
}

/// Keep disconnected effects with recognized main audio ports. Routing remains explicit so they stay silent
/// until the user connects them. A controller surface has no equivalent member state here.
fn patch_effect_nodes(patch: &os_flp::patcher::Patch) -> impl Iterator<Item = usize> + '_ {
    use os_flp::patcher::{AUDIO_IN, AUDIO_OUT, EFFECT_NODE};

    patch.nodes.iter().enumerate().filter_map(|(index, node)| {
        let has = |kind| node.ports.iter().any(|&(_, port_kind)| port_kind == kind);
        (node.kind == EFFECT_NODE && node.plugin != "Control Surface" && has(AUDIO_IN) && has(AUDIO_OUT)).then_some(index)
    })
}

fn keep_patch_effects(graph: &mut os_flp::patcher::StereoGraph, patch: &os_flp::patcher::Patch) {
    graph.members.extend(patch_effect_nodes(patch));
    graph.members.sort_unstable();
    graph.members.dedup();
}

pub fn patcher_sidechain_label(effect: &os_model::SlotPlugin) -> Option<String> {
    if effect.name != os_flp::patcher::PATCHER {
        return None;
    }
    let patch = os_flp::patcher::parse(&effect.state)?;
    let (_, label) = patch.external_key_graph().ok()?;
    Some(label.to_owned())
}

/// Prepare the repaired track for a single undoable edit. The user supplies the sender's stable mixer ID.
pub fn repair_patcher_sidechain(
    s: &crate::session::Session, owner: u32, source: u32,
) -> Result<(os_model::MixerTrack, u8), String> {
    if owner == 0 || source == 0 {
        return Err("The Patcher or its mixer input is unavailable".into());
    }
    let project = &s.project;
    let (track, slot) = project.mixer.iter().find_map(|track| {
        track.slots.iter().position(|slot| slot.as_ref().is_some_and(|effect| effect.id.0 == owner))
            .map(|slot| (track, slot))
    }).ok_or("The Patcher slot is unavailable")?;
    let effect = track.slots[slot].as_ref().unwrap();
    if effect.name != os_flp::patcher::PATCHER {
        return Err("This slot is no longer an imported Patcher".into());
    }
    let from = project.mixer.iter().find(|track| track.id.0 == source).ok_or("The source mixer track is unavailable")?;
    if !crate::effect_ports::valid_output(project, from.index, track.index) {
        return Err("Route the source mixer track into this Patcher's track first".into());
    }
    let patch = os_flp::patcher::parse(&effect.state).ok_or("This Patcher state is unsupported")?;
    let (mut graph, _) = patch.external_key_graph().map_err(|why| why.text())?;
    keep_patch_effects(&mut graph, &patch);
    if graph.members.len() > MAX_MEMBERS {
        return Err(format!("The Patcher has more than {MAX_MEMBERS} effects"));
    }
    let effects = &s.plugins.effects;
    let list = graph.members.iter().map(|&node| Member {
        id: patch_member_id(&graph.members, node),
        ..member_of(&patch.nodes[node], effects)
    }).collect::<Vec<_>>();
    let wiring = Wiring {
        audio: Some(patch_routes(&graph)),
        slot_inputs: [(1, source)].into(),
        ..Wiring::default()
    };
    validate_wiring(&list, &wiring).map_err(|_| "This Patcher has unsupported audio routes")?;
    let mut track = track.clone();
    let effect = track.slots[slot].as_mut().unwrap();
    effect.name = CONTAINER.into();
    effect.state = encode_with_wiring(&list, &wiring);
    Ok((track, slot as u8))
}

/// Open Patcher slots and channels whose links can be represented as Containers. Import diagnostics
/// identify unsupported patches, and slot controls remain attached to the converted effect Container.
// spec: plugins/patcher/state.md §1 to §7; plugins/patcher/README.md §3.1, §4 slice 5
pub fn open_patchers(s: &mut crate::session::Session, effects: &[crate::plugins::Available]) -> Option<String> {
    use os_flp::patcher::{self, PATCHER};
    let mut opened = Vec::new();
    let mut left = Vec::new();
    let places: Vec<(u16, u8)> = s
        .project
        .mixer
        .iter()
        .flat_map(|m| m.slots.iter().enumerate().filter(|(_, p)| p.as_ref().is_some_and(|p| p.name == PATCHER)).map(move |(k, _)| (m.index, k as u8)))
        .collect();
    for (t, k) in places {
        let place = format!("{}, slot {}", crate::edit::mixer::name(s, t), k + 1);
        let Some(slot) = crate::edit::mixer::track_mut(s, t).and_then(|m| m.slots[usize::from(k)].as_mut()) else { continue };
        let Some(patch) = patcher::parse(&slot.state) else {
            left.push(format!("{place} (a state Lemon Studio does not read)"));
            continue;
        };
        let serial = patch.serial_chain().ok().filter(|order| patch_effect_nodes(&patch).all(|index| order.contains(&index)));
        let (order, routes) = if let Some(order) = serial {
            (order, None)
        } else {
            let mut graph = match patch.stereo_graph() {
                Ok(graph) => graph,
                Err(why) => {
                    let detail = match patch.external_key_graph() {
                        Ok((_, label)) => format!("{label} needs a mixer input. Use Reconnect Patcher sidechain in the slot menu"),
                        Err(_) => why.text().into(),
                    };
                    left.push(format!("{place} ({detail})"));
                    continue;
                }
            };
            keep_patch_effects(&mut graph, &patch);
            let routes = patch_routes(&graph);
            (graph.members, Some(routes))
        };
        if order.len() > MAX_MEMBERS {
            left.push(format!("{place} (more than {MAX_MEMBERS} effects)"));
            continue;
        }
        let list: Vec<Member> = order.iter().zip(1..).map(|(&i, id)| Member { id, ..member_of(&patch.nodes[i], effects) }).collect();
        if let Some(routes) = &routes
            && chain::validate_audio_routes(&list.iter().map(|m| m.id).collect::<Vec<_>>(), routes).is_err()
        {
            left.push(format!("{place} (invalid stereo audio routes)"));
            continue;
        }
        slot.name = CONTAINER.into();
        slot.state = encode_routed(&list, routes.as_deref());
        opened.push(place);
    }
    for row in 0..s.project.channels.len() {
        let ch = &s.project.channels[row];
        if ch.plugin.as_deref() != Some(PATCHER) {
            continue;
        }
        let name = ch.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| format!("channel {}", row + 1));
        let Some(raw) = ch.plugin_state.as_deref() else {
            left.push(format!("{name} ({})", patcher::NotChain::Instrument.text()));
            continue;
        };
        let Some(patch) = patcher::parse(raw) else {
            left.push(format!("{name} (a state Lemon Studio does not read)"));
            continue;
        };
        let graph = match patch.instrument_graph() {
            Ok(graph) => graph,
            Err(why) => {
                left.push(format!("{name} ({})", why.text()));
                continue;
            }
        };
        let order = &graph.audio.members;
        if order.len() > MAX_MEMBERS {
            left.push(format!("{name} (more than {MAX_MEMBERS} plugins)"));
            continue;
        }
        let list = order.iter().map(|&i| {
            let n = &patch.nodes[i];
            let mut member = if n.kind == patcher::INSTRUMENT_NODE {
                imported_instrument(n, &s.plugins.available).ok_or(n.plugin.as_str())?
            } else {
                member_of(n, effects)
            };
            member.id = patch_member_id(order, i);
            Ok(member)
        }).collect::<Result<Vec<_>, &str>>();
        let list = match list {
            Ok(list) => list,
            Err(plugin) => {
                left.push(format!("{name} (instrument {plugin} unavailable)"));
                continue;
            }
        };
        let wiring = Wiring {
            audio: Some(patch_routes(&graph.audio)),
            notes: Some(graph.note_inputs.into_iter().map(|i| patch_member_id(order, i)).collect()),
            ..Wiring::default()
        };
        if validate_wiring(&list, &wiring).is_err() {
            left.push(format!("{name} (invalid Container connections)"));
            continue;
        }
        let ch = &mut s.project.get_mut().channels[row];
        ch.plugin = Some(CONTAINER.into());
        ch.plugin_state = Some(encode_with_wiring(&list, &wiring));
        opened.push(name);
    }
    let mut parts = Vec::new();
    if !opened.is_empty() {
        parts.push(format!("{} opened as {}", opened.join(", "), if opened.len() == 1 { "a container" } else { "containers" }));
    }
    if !left.is_empty() {
        parts.push(format!("{}: {}", if left.len() == 1 { "left as it was" } else { "left as they were" }, left.join(", ")));
    }
    (!parts.is_empty()).then(|| format!("Patcher: {}", parts.join("; ")))
}

/// Every tick: the containers played follow the project's container slots and channels (a wrap, an edit of the
/// list, an undo, an opened project, a slot or channel moved). A container whose list changed is built again from
/// it: a member still there (by its id and plugin) keeps its instance and window; a new one is an instance of its
/// plugin started from its saved state, or left out of the chain when its plugin is not found (the list keeps it). A
/// list whose levels or Auto-bypass switches alone changed sets them on the chain.
pub fn sync_containers_in(ses: &mut crate::session::Session) -> Option<String> {
    let mut want: Vec<(usize, Id)> = Vec::new();
    for m in &ses.project.mixer {
        for (k, p) in m.slots.iter().enumerate() {
            if let Some(p) = p.as_ref().filter(|p| p.name == CONTAINER) {
                want.push((fx_key(m.index, k as u8), p.id));
            }
        }
    }
    for (r, ch) in ses.project.channels.iter().enumerate() {
        if is_container_channel(ch) && u16::try_from(r).is_ok() {
            want.push((r, ch.id));
        }
    }
    if want.is_empty() && ses.plugins.containers.is_empty() {
        ses.plugin_members.clear();
        return None;
    }
    let mut changed = false;
    let mut channels = false;
    // Gone, or moved to another slot or row (found by the slot's or channel's id).
    let keys: Vec<usize> = ses.plugins.containers.keys().copied().collect();
    for key in keys {
        if want.iter().any(|w| w.0 == key) {
            continue;
        }
        let live = ses.plugins.containers.remove(&key).unwrap();
        channels |= live.channel;
        let to = want.iter().find(|w| w.1 == live.id && !live.id.is_none() && !ses.plugins.containers.contains_key(&w.0) && (w.0 < FX_KEY) == live.channel).map(|w| w.0);
        match to {
            Some(to) => {
                ses.plugins.containers.insert(to, live);
            }
            None => {
                if let Ok(mut chain) = live.fx.lock() {
                    chain.retire_note_routes();
                }
                for k in live.keys.into_iter().flatten() {
                    ses.plugins.drop_key(k);
                }
            }
        }
        changed = true;
    }
    let mut missing = Vec::new();
    let scan_generation = ses.plugins.scan_generation;
    for (key, id) in want {
        let Some((t, k)) = key_place(key) else { continue };
        let Some(p) = state_in(&ses.project, t, k) else { continue };
        let (unchanged, check_missing) = ses.plugins.containers.get_mut(&key).map_or((false, false), |live| {
            live.id = id;
            let check_missing = live.scan_generation != scan_generation && live.keys.iter().any(Option::is_none);
            live.scan_generation = scan_generation;
            (live.src == p, check_missing)
        });
        if unchanged && !check_missing {
            continue;
        }
        let (list, wiring) = decode_routed(p).unwrap_or_default();
        let channel = k == CHANNEL;
        let mut discovered = if unchanged {
            let live = &ses.plugins.containers[&key];
            let candidates = list.iter().zip(&live.keys).map(|(member, key)| {
                if key.is_some() {
                    return None;
                }
                let i = member_index(&ses.plugins, member, channel)?;
                let entries = if member.instrument { &ses.plugins.available } else { &ses.plugins.effects };
                (!ses.plugins.missing.contains(&entries[i].desc.uid())).then_some(i)
            }).collect::<Vec<_>>();
            let instances = list.iter().zip(candidates).map(|(member, index)| {
                index.and_then(|i| instantiate_member(&mut ses.plugins, member, i))
            }).collect::<Vec<_>>();
            if instances.iter().all(Option::is_none) {
                continue;
            }
            Some(instances)
        } else {
            None
        };
        let src = p.to_vec();
        let shape = shape(&list);
        let routed = wiring.audio.is_some() || !wiring.note_routes.is_empty();
        if let Some(live) = ses.plugins.containers.get_mut(&key).filter(|l| {
            let was_routed = l.wiring.audio.is_some() || !l.wiring.note_routes.is_empty();
            discovered.is_none() && l.shape == shape && (was_routed == routed || l.keys.iter().all(Option::is_some))
        }) {
            if let Ok(mut c) = live.fx.lock() {
                let playing = list.iter().zip(&live.keys).filter(|(_, k)| routed || k.is_some());
                for (at, (m, key)) in playing.enumerate() {
                    if key.is_some() {
                        c.set_levels(at, m.wet, m.dry);
                        c.set_smart(at, m.cpu.smart_disable);
                    }
                }
                if live.wiring.audio != wiring.audio || live.wiring.note_routes != wiring.note_routes {
                    let _ = c.set_graph(wiring.audio.as_deref(), &wiring.note_routes);
                }
                if live.wiring.notes != wiring.notes {
                    c.set_note_inputs(wiring.notes.as_deref());
                }
                if live.wiring.macros != wiring.macros {
                    c.set_macros(&wiring.macros);
                }
                live.wiring = wiring;
            }
            live.src = src;
            continue;
        }
        // Built again: the instances of the members still there are kept.
        let mut pool: Vec<((u32, String), usize)> = match ses.plugins.containers.remove(&key) {
            Some(old) => {
                if let Ok(mut chain) = old.fx.lock() {
                    chain.retire_note_routes();
                }
                old.shape.into_iter().zip(old.keys).filter_map(|(s, k)| Some((s, k?))).collect()
            }
            None => Vec::new(),
        };
        let mut keys = Vec::new();
        for (at, m) in list.iter().enumerate() {
            if let Some(at) = pool.iter().position(|(s, _)| (s.0, s.1.as_str()) == (m.id, m.uid.as_str())) {
                keys.push(Some(pool.remove(at).1));
                continue;
            }
            let made = match &mut discovered {
                Some(instances) => instances[at].take(),
                None => member_index(&ses.plugins, m, channel).and_then(|i| instantiate_member(&mut ses.plugins, m, i)),
            };
            match made {
                Some(plugin) => {
                    let k = MEMBER_KEY + ses.plugins.next_member;
                    ses.plugins.next_member += 1;
                    ses.plugins.hosted.insert(k, Hosted::new(plugin));
                    keys.push(Some(k));
                }
                None => {
                    missing.push(m.name.clone());
                    keys.push(None);
                }
            }
        }
        for (_, k) in pool {
            ses.plugins.drop_key(k);
        }
        let hosted = &ses.plugins.hosted;
        let mut note_sources = Vec::new();
        let mut note_ports = BTreeMap::new();
        let mut note_only = Vec::new();
        let mut audio_ports = BTreeMap::new();
        let fx = list
            .iter()
            .zip(&keys)
            .filter_map(|(m, k)| {
                match k.and_then(|key| hosted.get(&key)).map(|h| h.plugin.clone()) {
                    Some(plugin) => {
                        if let Ok(instance) = plugin.lock() {
                            if m.instrument && instance.puts_out_notes() {
                                note_sources.push(m.id);
                                note_ports.insert(m.id, instance.note_output_ports());
                            }
                            if m.instrument && instance.note_only() {
                                note_only.push(m.id);
                            }
                            let mut inputs = if m.instrument { Vec::new() } else { instance.extra_input_names() };
                            inputs.truncate(os_engine::MAX_HOSTED_AUX_INPUTS);
                            let outputs = instance.extra_output_names().into_iter().take(os_engine::MAX_HOSTED_AUX_INPUTS)
                                .map(Some).collect::<Vec<_>>();
                            if !inputs.is_empty() || !outputs.is_empty() {
                                audio_ports.insert(m.id, MemberAudioPorts { inputs, outputs });
                            }
                        }
                        if m.instrument {
                            Some(chain::Member::instrument(m.id, plugin as os_engine::SharedInstrument, m.wet, m.dry))
                        } else {
                            Some(chain::Member::new(m.id, plugin as os_engine::SharedEffect, m.wet, m.dry).with_smart(m.cpu.smart_disable))
                        }
                    }
                    None if routed && m.instrument => Some(chain::Member::instrument(m.id, Arc::new(Mutex::new(MissingInstrument)), 0.0, 1.0)),
                    None if routed => Some(chain::Member::new(m.id, Arc::new(Mutex::new(MissingEffect)), 1.0, 0.0)),
                    None => None,
                }
            })
            .collect();
        let mut fx = Chain::new(fx);
        // The serialized graph was validated against the same member IDs.
        let _ = fx.set_graph(wiring.audio.as_deref(), &wiring.note_routes);
        fx.set_note_inputs(wiring.notes.as_deref());
        fx.set_macros(&wiring.macros);
        let live = Live { id, src, wiring, shape, channel, keys, fx: Arc::new(Mutex::new(fx)), note_sources, note_ports, note_only, audio_ports, scan_generation };
        ses.plugins.containers.insert(key, live);
        channels |= channel;
        changed = true;
    }
    let note = (!missing.is_empty()).then(|| format!("Container: not found, left out of the chain: {}", missing.join(", ")));
    if channels {
        ses.transport.set_instruments(ses.plugins.instruments());
    }
    if changed {
        // Which member each hosted key is, for its parameters' targets and links (`params::target_of`).
        let members = &mut ses.plugin_members;
        members.clear();
        for (&slot_key, live) in &ses.plugins.containers {
            let Some((t, k)) = key_place(slot_key) else { continue };
            for ((id, _), key) in live.shape.iter().zip(&live.keys) {
                if let Some(key) = key {
                    members.insert(*key, (t, k, *id));
                }
            }
        }
        ses.transport.set_effects(ses.plugins.effects());
        ses.dirty = true;
    }
    note
}

impl Moved {
    /// The move whose plugin's parameters automation target `tg` names, and the parameter (or container item).
    pub fn named(&self, tg: u32) -> Option<(&Move, u16)> {
        match target::decode(tg) {
            Auto::SlotParam(t, k, i) => Some((self.moves.iter().find(|m| m.from == (t, k) && k != CHANNEL)?, i)),
            Auto::ChannelParam(ch, i) if ch == self.index => Some((self.moves.iter().find(|m| m.from.1 == CHANNEL)?, i)),
            _ => None,
        }
    }

    /// The automation target of item `item` of the container.
    pub fn item_target(&self, item: u16) -> u32 {
        if self.to.1 == CHANNEL {
            target::channel_param(self.index, item)
        } else {
            target::slot_param(self.to.0, self.to.1, item)
        }
    }

    /// Where target `tg` goes: `None` when it names nothing moved, `Some(None)` for a moved plugin's parameter with no
    /// room as a member's (it stays as it is), else its member's target.
    pub fn target(&self, tg: u32) -> Option<Option<u32>> {
        let (m, i) = self.named(tg)?;
        Some(m.ids.item(i).map(|item| self.item_target(item)))
    }

    /// Where remote control link target `l` goes (`None`: it stays): a moved plugin's parameter, kept by its hosted key,
    /// becomes its member's (kept by place and id), and a moved container's member's follows it.
    pub fn link(&self, l: crate::typein::Target) -> Option<crate::typein::Target> {
        use crate::typein::Target as T;
        let (t, k) = self.to;
        let key = |m: &Move| if m.from.1 == CHANNEL { usize::from(m.from.0) } else { fx_key(m.from.0, m.from.1) };
        let new_id = |m: &Move, old: u32| match &m.ids {
            Ids::Members(ids) => ids.iter().find(|p| p.0 == old).map(|p| p.1),
            Ids::Plugin(_) => None,
        };
        match l {
            T::Param(at, i) => {
                let m = self.moves.iter().find(|m| key(m) == at)?;
                let Ids::Plugin(id) = m.ids else { return None };
                (i < usize::from(MEMBER_WET)).then_some(T::MemberParam(t, k, id, i))
            }
            T::MemberParam(mt, mk, old, i) => Some(T::MemberParam(t, k, new_id(self.moves.iter().find(|m| m.from == (mt, mk))?, old)?, i)),
            T::Member(mt, mk, old, wet) => Some(T::Member(t, k, new_id(self.moves.iter().find(|m| m.from == (mt, mk))?, old)?, wet)),
            _ => None,
        }
    }
}
