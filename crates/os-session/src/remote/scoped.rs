// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Project links identify concrete owners. Global mappings identify a window or plugin type.

use super::{link_text, parse_link, KnobId, Link, Target};
use crate::control::command::{key_owner, owner_key};
use crate::session::Session;

pub fn canonical(target: Target) -> Target {
    match target {
        Target::Knob(KnobId::MixVol(track)) => Target::Fader(track),
        _ => target,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectLink {
    link: Link,
    owners: [u32; 2],
}

impl ProjectLink {
    pub fn new(s: &Session, mut link: Link) -> Option<Self> {
        use KnobId::*;
        use Target::*;
        link.target = canonical(link.target);
        let rack = |row| s.project.channels.get(row).map(|c: &os_model::Channel| c.id.0).filter(|&id| id != 0);
        let track = |number| s.project.mixer.iter().find(|t| t.index == number).map(|t| t.id.0).filter(|&id| id != 0);
        let host = |key| key_owner(s, key).filter(|&id| id != 0);
        let single = |id| [id, 0];
        let owners = match link.target {
            Tempo | Knob(MasterVol | MasterPitch | Swing) => [0, 0],
            Knob(ChanVol(row) | ChanPan(row)) | RackTrack(row) | RackLed(row) => single(rack(row)?),
            Fader(m) | Knob(MixPan(m) | MixSep(m) | Eq(m, _, _)) => single(track(m)?),
            Knob(Send(a, b)) => [track(a)?, track(b)?],
            Knob(SlotMix(m, k)) => single(host(crate::plugins::fx_key(m, k))?),
            Param(key, _) => single(host(key)?),
            Target::Member(m, k, _, _) | MemberParam(m, k, _, _) => {
                single(crate::edit::container::place_id(s, m, k)?.0)
            }
            _ => return None,
        };
        Some(Self { link, owners })
    }

    pub fn configured(self, link: Link) -> Self {
        Self { link: Link { target: self.link.target, ..link }, ..self }
    }

    pub fn resolve(self, s: &Session) -> Option<Link> {
        if self.owners[0] == 0 && !matches!(self.link.target, Target::Tempo | Target::Knob(KnobId::MasterVol | KnobId::MasterPitch | KnobId::Swing)) {
            return None;
        }
        use KnobId::*;
        use Target::*;
        let [owner, other] = self.owners;
        let rack = || s.project.channels.iter().position(|c| c.id.0 == owner);
        let track = |id| s.project.mixer.iter().find(|t| t.id.0 == id).map(|t| t.index);
        let member = |id| {
            let (m, k) = crate::edit::container::id_place(s, owner)?;
            crate::edit::container::member(s, m, k, id)?;
            Some((m, k))
        };
        let target = match self.link.target {
            t @ (Tempo | Knob(MasterVol | MasterPitch | Swing)) => t,
            Knob(ChanVol(_)) => Knob(ChanVol(rack()?)),
            Knob(ChanPan(_)) => Knob(ChanPan(rack()?)),
            RackTrack(_) => RackTrack(rack()?),
            RackLed(_) => RackLed(rack()?),
            Fader(_) => Fader(track(owner)?),
            Knob(MixPan(_)) => Knob(MixPan(track(owner)?)),
            Knob(MixSep(_)) => Knob(MixSep(track(owner)?)),
            Knob(Eq(_, band, field)) => Knob(Eq(track(owner)?, band, field)),
            Knob(Send(..)) => {
                let dest = track(other)?;
                let src = s.project.mixer.iter().find(|t| t.id.0 == owner && t.routes.contains(&dest))?;
                Knob(Send(src.index, dest))
            }
            Knob(SlotMix(..)) => {
                let (m, k) = crate::plugins::fx_of(owner_key(s, owner)?)?;
                Knob(SlotMix(m, k))
            }
            Param(_, index) => Param(owner_key(s, owner)?, index),
            Target::Member(_, _, id, wet) => {
                let (m, k) = member(id)?;
                Target::Member(m, k, id, wet)
            }
            MemberParam(_, _, id, index) => {
                let (m, k) = member(id)?;
                MemberParam(m, k, id, index)
            }
            _ => return None,
        };
        Some(Link { target, ..self.link })
    }

    pub(crate) fn text(self) -> String {
        format!("{}|{}|{}", self.owners[0], self.owners[1], link_text(&self.link))
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (owner, text) = text.split_once('|')?;
        let (other, text) = text.split_once('|')?;
        Some(Self { link: parse_link(text)?, owners: [owner.parse().ok()?, other.parse().ok()?] })
    }
}

pub fn project_links(s: &Session) -> impl Iterator<Item = Link> + '_ {
    s.project_midi_links.iter().filter_map(|link| link.resolve(s))
}

pub fn project_link_of(s: &Session, target: Target) -> Option<Link> {
    project_links(s).find(|link| link.target == canonical(target))
}

pub fn put_project_link(s: &mut Session, target: Target, new: Option<ProjectLink>, conflicts: bool) {
    let target = canonical(target);
    let mut next = s.project_midi_links.clone();
    next.retain(|p| {
        !p.resolve(s).is_some_and(|old| old.target == target || (conflicts && new.is_some_and(|new| old.same_controller(&new.link))))
    });
    if let Some(new) = new {
        next.push(new);
    }
    if s.project_midi_links != next {
        let before = std::mem::replace(&mut s.project_midi_links, next);
        crate::history::record(s, "Project MIDI link", crate::history::Snap::MidiLinks(before));
        crate::history::done_with(s);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Scope {
    Toolbar,
    Rack,
    Mixer,
    Plugin(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlobalLink {
    pub scope: Scope,
    pub link: Link,
}

impl GlobalLink {
    pub fn new(s: &Session, mut link: Link) -> Option<Self> {
        use KnobId::*;
        use Target::*;
        link.target = canonical(link.target);
        let scope = match link.target {
            Tempo | Knob(MasterVol | MasterPitch | Swing) => Scope::Toolbar,
            Knob(ChanVol(_) | ChanPan(_)) | RackTrack(_) | RackLed(_) => Scope::Rack,
            Fader(_) | Knob(MixPan(_) | MixSep(_) | Eq(..) | Send(..) | SlotMix(..)) => Scope::Mixer,
            Param(key, index) => {
                let uid = s.plugins.descriptor(key)?.uid();
                link.target = Param(0, index);
                Scope::Plugin(uid)
            }
            MemberParam(m, k, id, index) => {
                let key = crate::edit::container::member_key(s, crate::container::place_key(m, k), id)?;
                let uid = s.plugins.descriptor(key)?.uid();
                link.target = Param(0, index);
                Scope::Plugin(uid)
            }
            _ => return None,
        };
        Some(Self { scope, link })
    }

    pub fn configured(self, link: Link) -> Self {
        Self { link: Link { target: self.link.target, ..link }, ..self }
    }

    pub fn same_target(&self, other: &Self) -> bool {
        self.scope == other.scope && self.link.target == other.link.target
    }
}

const GLOBAL_KEY: &str = "midi_global_mappings";

pub fn global_links(s: &Session) -> Vec<GlobalLink> {
    let Some(text) = s.settings.get(GLOBAL_KEY) else { return Vec::new() };
    serde_json::from_str::<Vec<(Scope, String)>>(&text).unwrap_or_default().into_iter()
        .filter_map(|(scope, text)| Some(GlobalLink { scope, link: parse_link(&text)? })).collect()
}

pub fn global_link_of(s: &Session, target: Target) -> Option<Link> {
    let key = GlobalLink::new(s, Link::new(0, 0, target))?;
    global_links(s).into_iter().find(|link| link.same_target(&key)).map(|g| Link { target, ..g.link })
}

pub fn put_global_link(s: &Session, key: GlobalLink, remove: bool, conflicts: bool) {
    let mut links = global_links(s);
    links.retain(|link| !(link.same_target(&key) || (conflicts && link.scope == key.scope && link.link.same_controller(&key.link))));
    if !remove {
        links.push(key);
    }
    if let Ok(text) = serde_json::to_string(&links.iter().map(|g| (&g.scope, link_text(&g.link))).collect::<Vec<_>>()) {
        s.settings.write(GLOBAL_KEY, &text);
    }
}
