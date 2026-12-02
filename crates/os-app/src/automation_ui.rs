// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use crate::app::{App, State};
use crate::control::command::Command;
use crate::edit::automation::{controller_outputs, has_target, same_target, ControllerSource};
use crate::playlist::{Cmd, Mark, PItem, Popup};
use os_model::ClipSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipLink {
    Add,
    Remove,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmdLink {
    Clip { clip: u16, target: u32, edit: ClipLink },
    Controller { target: u32, source: Option<ControllerSource> },
}

/// Routes to edit from a control's context menu.
pub fn clip_items(s: &State, target: u32) -> Vec<PItem> {
    if !has_target(&s.session.project, target) {
        return Vec::new();
    }
    let mut clips = Vec::new();
    let mut moves = Vec::new();
    let p = &s.session.project;
    let mut linked = 0;
    for ch in &p.channels {
        let Some(a) = p.automation(ch.index) else { continue };
        let name = crate::edit::playlist::source_name(&s.session, ClipSource::Channel(ch.index));
        let on = a.targets.iter().any(|&t| same_target(t, target));
        let item = |edit| PItem::new(name.clone(), Cmd::Automation(CmdLink::Clip { clip: ch.index, target, edit }));
        let edit = if on { ClipLink::Remove } else { ClipLink::Add };
        clips.push(item(edit).mark(Mark::Check(on)));
        linked += usize::from(on);
        moves.push((on, item(ClipLink::Move)));
    }
    let mut items = Vec::new();
    if !clips.is_empty() {
        items.push(PItem::sub("Link automation clips", clips));
    }
    if linked > 0 {
        let choices: Vec<_> = moves.into_iter().filter_map(|(on, item)| (!on || linked > 1).then_some(item)).collect();
        if !choices.is_empty() {
            items.push(PItem::sub("Reassign automation to clip", choices));
        }
    }
    items
}

/// The built-in mixer-slot outputs that playback can route to a control.
pub fn controller_items(s: &State, target: u32) -> Vec<PItem> {
    let p = &s.session.project;
    let current = p.controller_links.iter().rev().find(|link| same_target(link.target(), target));
    let selected = current.and_then(ControllerSource::of);
    let mut items = Vec::new();
    if has_target(p, target) {
        for track in p.mixer.iter().filter(|track| track.index < 128) {
            for (slot, effect) in track.slots.iter().enumerate() {
                let Some(effect) = effect else { continue };
                let outputs = controller_outputs(effect);
                if outputs.is_empty() {
                    continue;
                }
                let name = crate::edit::mixer::slot_name(&s.session, track.index, slot as u8).unwrap_or_else(|| effect.name.clone());
                let track_name = crate::edit::mixer::name(&s.session, track.index);
                for (output, label) in outputs.iter().enumerate() {
                    let source = ControllerSource { track: track.index, slot: slot as u8, output: output as u16 };
                    let label = format!("{track_name} / Slot {} / {name} / {label}", slot + 1);
                    let item = PItem::new(label, Cmd::Automation(CmdLink::Controller { target, source: Some(source) }));
                    items.push(item.mark(Mark::Radio(selected == Some(source))));
                }
            }
        }
    }
    if items.is_empty() && current.is_none() {
        return Vec::new();
    }
    if current.is_some() {
        items.push(PItem::new("Remove internal controller link", Cmd::Automation(CmdLink::Controller { target, source: None })));
    }
    vec![PItem::sub("Link internal controller", items)]
}

/// The clip-side list offers one removal per destination, including imported targets.
pub fn target_items(s: &State, clip: u16) -> Vec<PItem> {
    let Some(a) = s.session.project.automation(clip) else { return Vec::new() };
    let mut shown = Vec::new();
    a.targets.iter().filter_map(|&target| {
        if shown.iter().any(|&t| same_target(t, target)) {
            return None;
        }
        shown.push(target);
        let name = crate::init_ui::name(s, target);
        Some(PItem::new(format!("Unlink {name}"), Cmd::Automation(CmdLink::Clip { clip, target, edit: ClipLink::Remove })))
    }).collect()
}

impl App {
    pub fn open_automation_targets(&mut self, clip: u16) {
        let mut items = vec![PItem::head("Automation targets")];
        items.extend(target_items(&self.state, clip));
        if let Some((target, name, _)) = self.state.tweaks.first().and_then(|t| self.tweak_automation(t)) {
            if has_target(&self.state.session.project, target)
                && self.state.session.project.automation(clip).is_some_and(|a| !a.targets.iter().any(|&t| same_target(t, target)))
            {
                items.push(PItem::new(format!("Link last tweaked · {name}"), Cmd::Automation(CmdLink::Clip { clip, target, edit: ClipLink::Add })));
            }
        }
        items.push(PItem::head("To link a control, use its Link automation clips menu"));
        let (x, y) = self.mouse;
        self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }
}

pub fn run(s: &mut State, cmd: CmdLink) -> Option<String> {
    match cmd {
        CmdLink::Clip { clip, target, edit } => {
            crate::control_ui::settle_ids(s);
            let p = &s.session.project;
            p.channel(clip)?;
            let selected = p.automation(clip)?;
            let name = crate::init_ui::name(s, target);
            let clip_name = crate::edit::playlist::source_name(&s.session, ClipSource::Channel(clip));
            let mut commands = Vec::new();
            for a in &p.automations {
                if a.channel != selected.channel && edit != ClipLink::Move {
                    continue;
                }
                let keep = a.channel == clip && edit != ClipLink::Remove;
                let mut targets = a.targets.clone();
                if keep {
                    if !targets.iter().any(|&t| same_target(t, target)) {
                        targets.push(target);
                    }
                } else {
                    targets.retain(|&t| !same_target(t, target));
                }
                if targets != a.targets {
                    if let Some(ch) = p.channel(a.channel) {
                        commands.push(Command::SetAutomationTargets { channel: ch.id.0, targets });
                    }
                }
            }
            if commands.is_empty() {
                return None;
            }
            let command_name = commands[0].name();
            let message = match edit {
                ClipLink::Add | ClipLink::Move => format!("Linked {name} to {clip_name}"),
                ClipLink::Remove => format!("Unlinked {name} from {clip_name}"),
            };
            Some(crate::control_ui::command(s, command_name, None, commands).map_or_else(|error| error, |_| message))
        }
        CmdLink::Controller { target, source } => {
            let name = crate::init_ui::name(s, target);
            let message = match source {
                Some(_) => format!("Linked internal controller to {name}"),
                None => format!("Removed internal controller link from {name}"),
            };
            let command = Command::SetControllerLink { target, source };
            Some(crate::control_ui::command(s, command.name(), None, vec![command]).map_or_else(|error| error, |_| message))
        }
    }
}
