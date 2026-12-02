// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Reusable Container graphs in the ordinary Lemon Studio preset envelope.

use std::path::Path;

use crate::{container, presets};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Effect,
    Rack,
}

impl Kind {
    fn id(self) -> &'static str {
        match self {
            Self::Effect => "lemon:effect-container",
            Self::Rack => "lemon:rack-container",
        }
    }

    fn of_header(header: &presets::Header) -> Option<Self> {
        if header.format != "native" {
            return None;
        }
        [Self::Effect, Self::Rack].into_iter().find(|kind| header.id == kind.id())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    Effect {
        track: u32,
        #[serde(default)]
        slot: Option<u8>,
    },
    Rack,
}

impl Target {
    pub fn kind(self) -> Kind {
        match self {
            Self::Effect { .. } => Kind::Effect,
            Self::Rack => Kind::Rack,
        }
    }
}

pub fn kind_of(path: &Path) -> Option<Kind> {
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(presets::EXT)) {
        return None;
    }
    let bytes = presets::read(path).ok()?;
    let (header, _) = presets::decode(&bytes)?;
    Kind::of_header(&header)
}

pub(crate) fn portable_state(kind: Kind, state: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, &'static str> {
    use std::borrow::Cow;
    let (members, mut wiring) = container::decode_routed(state).ok_or("Invalid Container graph")?;
    for (index, member) in members.iter().enumerate() {
        if !(1..=os_model::target::MEMBER_IDS).contains(&member.id)
            || members[..index].iter().any(|m| m.id == member.id)
            || !member.wet.is_finite() || !member.dry.is_finite()
        {
            return Err("Invalid Container member");
        }
    }
    if kind == Kind::Effect && (members.iter().any(|m| m.instrument) || wiring.notes.is_some()
        || !wiring.note_routes.is_empty() || !wiring.channel_outputs.is_empty())
    {
        return Err("An instrument Container belongs in the channel rack");
    }
    if wiring.channel_outputs.is_empty() && wiring.slot_inputs.is_empty() {
        return Ok(Cow::Borrowed(state));
    }
    wiring.channel_outputs.clear();
    wiring.slot_inputs.clear();
    Ok(Cow::Owned(container::encode_with_wiring(&members, &wiring)))
}

pub fn save(path: &Path, kind: Kind, state: &[u8]) -> Result<(), String> {
    let state = portable_state(kind, state)?;
    let header = presets::Header { plugin: container::CONTAINER.into(), id: kind.id().into(), format: "native".into(), body: String::new() };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    crate::replace_file::replace(path, &presets::encode(&header, &state)).map_err(|e| e.to_string())
}

pub fn read(path: &Path, kind: Kind) -> Result<Vec<u8>, String> {
    let bytes = presets::read(path)?;
    let (header, state) = presets::decode(&bytes).ok_or("Choose a Lemon Container preset")?;
    let actual = Kind::of_header(&header).ok_or("Choose a Lemon Container preset")?;
    if actual != kind {
        return Err(match actual {
            Kind::Rack => "Open this Container preset in the channel rack",
            Kind::Effect => "Open this Container preset in an empty mixer slot",
        }.into());
    }
    if !header.body.is_empty() {
        return Err("Invalid Container preset".into());
    }
    Ok(portable_state(kind, state)?.into_owned())
}
