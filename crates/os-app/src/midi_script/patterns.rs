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
    control_ui, patterns,
};

#[derive(Serialize)]
pub(super) struct Snapshot {
    current: u16,
    default_steps: u32,
    patterns: BTreeMap<u16, Pat>,
}

#[derive(Serialize)]
struct Pat {
    #[serde(skip)]
    id: u32,
    name: String,
    length: u32,
}

pub(super) enum Edit {
    Jump(u16),
    Rename { pattern: u16, name: String },
    FindEmpty { first: bool },
}

impl Snapshot {
    pub(super) fn take(s: &mut State) -> Self {
        s.session.control.settle(s.session.project.get_mut());
        let project = &s.session.project;
        let ps = u32::from(project.ppq / 4).max(1);
        let default_steps = (project.bar_ticks() / ps).max(1);
        let mut map = BTreeMap::new();
        for p in &project.patterns {
            let name = p.name.clone().unwrap_or_else(|| format!("Pattern {}", p.number));
            let ticks = p.length.unwrap_or_else(|| p.notes.iter().map(|n| n.position + n.length.max(ps)).max().unwrap_or(0).max(project.bar_ticks()));
            let length = (ticks / ps).max(1);
            map.insert(p.number, Pat { id: p.id.0, name, length });
        }
        Self { current: s.pattern(), default_steps, patterns: map }
    }

    pub(super) fn apply<'a>(&self, app: &mut App, edits: impl Iterator<Item = &'a Edit>) -> Result<(), String> {
        let mut commands = Vec::new();
        let mut jump = None;
        let mut find_empty = None;

        for edit in edits {
            match edit {
                Edit::Jump(n) => {
                    if *n == 0 || *n > 999 {
                        return Err(format!("Pattern number {n} must be between 1 and 999"));
                    }
                    jump = Some(*n);
                }
                Edit::Rename { pattern, name } => {
                    let old = self
                        .patterns
                        .get(pattern)
                        .ok_or_else(|| format!("Pattern {pattern} does not exist in the current project"))?;
                    commands.push(Command::SetPattern {
                        pattern: old.id,
                        name: Some(name.clone()),
                        color: None,
                        length: None,
                    });
                }
                Edit::FindEmpty { first } => {
                    find_empty = Some(*first);
                }
            }
        }

        if !commands.is_empty() {
            control_ui::command(&mut app.state, "MIDI script pattern edit", None, commands)?;
            app.invalidate();
        }
        if let Some(n) = jump {
            patterns::select(&mut app.state, n);
            app.invalidate();
        }
        if let Some(first) = find_empty {
            let cmd = if first { patterns::Cmd::FindFirst } else { patterns::Cmd::FindNextNoName };
            if let Some(msg) = patterns::run(&mut app.state, cmd, (0.0, 0.0)) {
                app.state.message = Some(msg);
            }
            app.invalidate();
        }
        Ok(())
    }
}
