// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_model::target;

/// Macro automation occupies the start of the otherwise unused parameter block before the first member.
pub const MACRO_COUNT: usize = 16;
pub const MAX_MACRO_LINKS: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct MacroControl {
    pub id: u8,
    pub name: String,
    pub value: f32,
    pub links: Vec<MacroLink>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MacroLink {
    pub member: u32,
    /// A plugin parameter index or the member's wet or dry control.
    pub item: u16,
    pub low: f32,
    pub high: f32,
    /// The target's value before connecting this cable.
    pub restore: f32,
}

impl MacroLink {
    pub(super) fn index(self) -> u16 {
        target::member_item(self.member, self.item).expect("validated macro target")
    }

    pub(super) fn value(self, position: f32) -> f64 {
        f64::from(self.low) + f64::from(position) * (f64::from(self.high) - f64::from(self.low))
    }
}

pub fn validate_macros(member_ids: &[u32], macros: &[MacroControl]) -> Result<(), &'static str> {
    if macros.len() > MACRO_COUNT || macros.iter().map(|m| m.links.len()).sum::<usize>() > MAX_MACRO_LINKS {
        return Err("This container has too many macro controls or connections");
    }
    let mut ids = [false; MACRO_COUNT];
    let mut destinations = Vec::new();
    let unit = |v: f32| (0.0..=1.0).contains(&v);
    for m in macros {
        let Some(used) = ids.get_mut(usize::from(m.id)) else { return Err("Invalid container macro ID") };
        if *used || !unit(m.value) || m.name.len() > 128 || m.name.trim().is_empty() || m.name.chars().any(char::is_control) {
            return Err("Invalid container macro name, value or ID");
        }
        *used = true;
        for link in &m.links {
            let key = (link.member, link.item);
            if !member_ids.contains(&link.member)
                || target::member_item(link.member, link.item).is_none()
                || ![link.low, link.high, link.restore].into_iter().all(unit)
            {
                return Err("Invalid container macro connection");
            }
            if destinations.contains(&key) {
                return Err("Each member parameter can have one macro connection");
            }
            destinations.push(key);
        }
    }
    Ok(())
}
