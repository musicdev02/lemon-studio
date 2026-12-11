// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

// The snapshot settles the control ids by writing the project directly (`os_session::locked`).
#![allow(deprecated)]
use std::collections::BTreeMap;

use serde::Serialize;

use crate::{
    app::{App, State},
    control::command::Command,
    control_ui, mixer, rack,
};

const MAX_GRID_STEPS: usize = 64;

#[derive(Serialize)]
pub(super) struct Snapshot {
    selected: usize,
    channels: Vec<Channel>,
}

#[derive(Serialize)]
struct Channel {
    #[serde(skip)]
    id: u32,
    name: String,
    color: u32,
    volume: f64,
    pan: f64,
    muted: bool,
    solo: bool,
    selected: bool,
    target_track: u16,
    steps: Vec<bool>,
}

pub(super) enum Edit {
    Select { row: usize, value: i8 },
    Set {
        row: usize,
        name: Option<String>,
        volume: Option<f64>,
        pan: Option<f64>,
        muted: Option<bool>,
        target_track: Option<u16>,
    },
    Solo { row: usize },
    GridBit { row: usize, step: u32, on: bool },
}

impl Edit {
    pub(super) fn set(
        row: usize,
        name: Option<String>,
        volume: Option<f64>,
        pan: Option<f64>,
        muted: Option<bool>,
        target_track: Option<u16>,
    ) -> Result<Self, String> {
        if volume.is_some_and(|v| !(0.0..=1.0).contains(&v))
            || pan.is_some_and(|v| !(-1.0..=1.0).contains(&v))
        {
            return Err("Channel volume must be between 0 and 1, and pan between -1 and 1".into());
        }
        Ok(Self::Set { row, name, volume, pan, muted, target_track })
    }
}

impl Snapshot {
    pub(super) fn take(s: &mut State) -> Self {
        s.session.control.settle(s.session.project.get_mut());
        let project = &s.session.project;
        let ps = u32::from(project.ppq / 4).max(1);
        let pat_notes = project.pattern(s.pattern()).map_or(&[][..], |p| p.notes.as_slice());
        let enabled_count = project.channels.iter().filter(|c| c.enabled).count();
        let channels: Vec<Channel> = project
            .channels
            .iter()
            .enumerate()
            .map(|(row, c)| {
                let name = c.name.as_deref().unwrap_or("Channel").chars().take(256).collect();
                let color = c.color.map_or(0x0060_6870, |rgb| {
                    (u32::from(rgb.r) << 16) | (u32::from(rgb.g) << 8) | u32::from(rgb.b)
                });
                let steps = (0..MAX_GRID_STEPS)
                    .map(|k| rack::step_on(pat_notes, c.index, k as u32, ps))
                    .collect();
                Channel {
                    id: c.id.0,
                    name,
                    color,
                    volume: c.volume,
                    pan: c.pan,
                    muted: !c.enabled,
                    solo: c.enabled && enabled_count == 1 && project.channels.len() > 1,
                    selected: s.rack.sel.contains(&row),
                    target_track: c.mixer_track,
                    steps,
                }
            })
            .collect();
        let selected = s.selected_channel.min(channels.len().saturating_sub(1));
        Self { selected, channels }
    }

    pub(super) fn apply<'a>(&self, app: &mut App, edits: impl Iterator<Item = &'a Edit>) -> Result<(), String> {
        let s = &mut app.state;
        let max_track = mixer::inserts(&s.session);
        let mut commands: BTreeMap<usize, Command> = BTreeMap::new();
        let mut solos: Vec<usize> = Vec::new();
        let mut grid_bits: Vec<(usize, u32, bool)> = Vec::new();
        let mut selections: Vec<(usize, i8)> = Vec::new();

        for edit in edits {
            let row = match *edit {
                Edit::Select { row, .. }
                | Edit::Set { row, .. }
                | Edit::Solo { row }
                | Edit::GridBit { row, .. } => row,
            };
            let old = self
                .channels
                .get(row)
                .ok_or_else(|| format!("Channel {row} is outside the script snapshot"))?;
            let current = s
                .session
                .project
                .channels
                .get(row)
                .filter(|c| c.id.0 == old.id)
                .ok_or_else(|| format!("Channel {row} moved or disappeared while the script ran"))?;
            match edit {
                Edit::Select { row, value } => selections.push((*row, *value)),
                Edit::Solo { row } => solos.push(*row),
                Edit::GridBit { row, step, on } => {
                    if (*step as usize) >= MAX_GRID_STEPS {
                        return Err(format!("Step {step} is outside the supported 0..{MAX_GRID_STEPS} grid range"));
                    }
                    grid_bits.push((*row, *step, *on));
                }
                Edit::Set { row, name, volume, pan, muted, target_track } => {
                    if let Some(t) = *target_track
                        && t > max_track
                    {
                        return Err(format!("Mixer track {t} is outside the project's mixer inserts"));
                    }
                    let c = commands.entry(*row).or_insert_with(|| Command::set_channel(old.id));
                    let Command::SetChannel {
                        name: cn,
                        volume: cv,
                        pan: cp,
                        enabled: ce,
                        track: ct,
                        ..
                    } = c
                    else {
                        unreachable!()
                    };
                    if let Some(n) = name {
                        *cn = Some(n.clone());
                    }
                    if let Some(v) = *volume {
                        *cv = (v != current.volume).then_some(v);
                    }
                    if let Some(p) = *pan {
                        *cp = (p != current.pan).then_some(p);
                    }
                    if let Some(m) = *muted {
                        *ce = (m != !current.enabled).then_some(!m);
                    }
                    if let Some(t) = *target_track {
                        *ct = (t != current.mixer_track).then(|| mixer::track(&s.session, t).map(|m| m.id.0)).flatten();
                    }
                }
            }
        }

        let commands: Vec<Command> = commands
            .into_values()
            .filter(|c| {
                matches!(
                    c,
                    Command::SetChannel { name: Some(_), .. }
                        | Command::SetChannel { volume: Some(_), .. }
                        | Command::SetChannel { pan: Some(_), .. }
                        | Command::SetChannel { enabled: Some(_), .. }
                        | Command::SetChannel { track: Some(_), .. }
                )
            })
            .collect();
        if !commands.is_empty() {
            control_ui::command(s, "MIDI script channel edit", None, commands)?;
            app.invalidate();
        }
        for row in solos {
            if row < app.state.session.project.channels.len() {
                rack::solo(&mut app.state, row);
                app.invalidate();
            }
        }
        for (row, step, on) in grid_bits {
            if row < app.state.session.project.channels.len() {
                rack::set_step(&mut app.state, row, step, on);
                app.invalidate();
            }
        }
        for (row, value) in selections {
            if row >= app.state.session.project.channels.len() {
                continue;
            }
            match value {
                2 => {
                    app.state.selected_channel = row;
                    app.state.rack.select_only(row);
                }
                1 => {
                    app.state.selected_channel = row;
                    app.state.rack.sel.insert(row);
                }
                0 => {
                    app.state.rack.sel.remove(&row);
                }
                _ => {
                    if app.state.rack.sel.contains(&row) {
                        app.state.rack.sel.remove(&row);
                    } else {
                        app.state.selected_channel = row;
                        app.state.rack.sel.insert(row);
                    }
                }
            }
            app.invalidate();
        }
        Ok(())
    }
}
