// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use crate::app::{App, State};
use crate::control::command::Command;
use crate::edit::automation::{slot_outputs, has_target, same_target, surface_slot, ControllerSource};
use crate::playlist::{Cmd, EditTarget, Mark, PItem, Popup};
use os_model::ClipSource;

pub const MAPPING_FIELD_WIDTH: f32 = 264.0;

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
    SurfaceOutput { owner: u32, output: u16, target: u32, connect: bool },
    EditMapping(u32),
    EditTempoRange(u32),
    CopyState(u32),
    PasteState(u32),
    Smoothing(u32, bool),
    ResetMapping(u32),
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

fn current_link(s: &State, target: u32) -> Option<&os_model::ControllerLink> {
    s.session.project.controller_links.iter().rev().find(|link| same_target(link.target(), target))
}

pub fn mapping_text(s: &State, target: u32) -> String {
    current_link(s, target).and_then(|link| link.formula.clone()).unwrap_or_else(|| "Input".into())
}

pub fn set_mapping(s: &mut State, target: u32, formula: Option<String>, smoothing: Option<bool>) -> Option<String> {
    let command = Command::SetControllerMapping { target, formula, smoothing };
    crate::control_ui::command(s, command.name(), None, vec![command]).err()
        .map(|error| error.trim_start_matches("command 0: ").to_owned())
}

/// The built-in mixer-slot outputs that playback can route to a control.
pub fn controller_items(s: &State, target: u32) -> Vec<PItem> {
    let p = &s.session.project;
    let current = current_link(s, target);
    let selected = current.and_then(ControllerSource::of);
    let mut items = Vec::new();
    if has_target(p, target) {
        for track in p.mixer.iter().filter(|track| track.index <= os_model::MAX_MIXER_INSERTS) {
            for (slot, effect) in track.slots.iter().enumerate() {
                let Some(effect) = effect else { continue };
                let outputs = slot_outputs(effect);
                if outputs.is_empty() {
                    continue;
                }
                let name = crate::edit::mixer::slot_name(&s.session, track.index, slot as u8).unwrap_or_else(|| effect.name.clone());
                let track_name = crate::edit::mixer::name(&s.session, track.index);
                for (output, label) in outputs {
                    let source = ControllerSource { track: track.index, slot: slot as u8, output };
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
    if let Some(link) = current {
        let smooth = link.smoothing();
        let reset = PItem::new("Reset mapping", Cmd::Automation(CmdLink::ResetMapping(target)));
        let reset = if smooth || link.formula.is_some() { reset } else { reset.off() };
        items.splice(..0, [
            PItem::new("Edit mapping formula...", Cmd::Automation(CmdLink::EditMapping(target))),
            PItem::new("Smoothing", Cmd::Automation(CmdLink::Smoothing(target, !smooth))).mark(Mark::Check(smooth)),
            reset,
            PItem::sep(),
        ]);
        items.push(PItem::new("Remove internal controller link", Cmd::Automation(CmdLink::Controller { target, source: None })));
    }
    vec![PItem::sub("Link internal controller", items)]
}

fn surface_source(s: &State, owner: u32, output: u16) -> Option<ControllerSource> {
    let (track, slot) = surface_slot(&s.session.project, owner)?;
    Some(ControllerSource { track: s.session.project.mixer[track].index, slot: slot as u8, output })
}

/// Route from an authored output while retaining the destination's existing formula and smoothing on reassignment.
pub(crate) fn surface_output_items(s: &State, owner: u32, output: u16, last: Option<&(u32, String, f64)>) -> Vec<PItem> {
    let Some(source) = surface_source(s, owner, output) else { return Vec::new() };
    let command = |target, connect| Cmd::Automation(CmdLink::SurfaceOutput { owner, output, target, connect });
    let selected = |target| current_link(s, target).and_then(ControllerSource::of);
    let mut items = Vec::new();
    if let Some((target, name, _)) = last {
        let own_input = os_model::target::slot_param(source.track, source.slot, source.output);
        if !same_target(*target, own_input) && has_target(&s.session.project, *target) && selected(*target) != Some(source) {
            let verb = if current_link(s, *target).is_some() { "Reassign" } else { "Link" };
            items.push(PItem::new(format!("{verb} last tweaked · {name}"), command(*target, true)));
        }
    }
    for link in &s.session.project.controller_links {
        let target = link.target();
        if ControllerSource::of(link) == Some(source) && current_link(s, target).is_some_and(|current| std::ptr::eq(link, current)) {
            let name = crate::init_ui::name(s, target);
            items.push(PItem::new(format!("Disconnect {name}"), command(target, false)));
        }
    }
    if items.is_empty() {
        items.push(PItem::head("Tweak a control to make it available here"));
    }
    items
}

fn set_controller_link(s: &mut State, target: u32, source: Option<ControllerSource>) -> Option<String> {
    let name = crate::init_ui::name(s, target);
    let message = match source {
        Some(_) => format!("Linked internal controller to {name}"),
        None => format!("Removed internal controller link from {name}"),
    };
    let command = Command::SetControllerLink { target, source };
    Some(crate::control_ui::command(s, command.name(), None, vec![command]).map_or_else(|error| error, |_| message))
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

fn tempo_range(s: &State, owner: u32) -> Option<os_model::TempoRange> {
    let clip = clip_by_owner(s, owner)?;
    clip.targets.iter().any(|&target| same_target(target, os_model::target::TEMPO)).then_some(clip.tempo_range)
}

pub fn tempo_range_text(s: &State, owner: u32) -> String {
    tempo_range(s, owner).map(|range| {
        let (min, max) = range.bounds();
        format!("{}..{}", f64::from(min) / 1000.0, f64::from(max) / 1000.0)
    }).unwrap_or_default()
}

pub fn set_tempo_range(s: &mut State, owner: u32, text: &str) -> Result<(), String> {
    let old = tempo_range(s, owner).ok_or("This clip no longer has a Tempo target")?;
    let parse = |word: &str| {
        let value = word.trim().parse::<f64>().ok()? * 1000.0;
        let stored = value.round();
        if !(1.0..=f64::from(i32::MAX)).contains(&stored) || (value - stored).abs() > 0.000_001 {
            return None;
        }
        Some(stored as i32)
    };
    let range = text.split_once("..").and_then(|(min, max)| os_model::TempoRange::new(parse(min)?, parse(max)?));
    let range = range.ok_or("Enter two increasing positive BPM values, such as 10..600, with up to three decimal places")?;
    if range != old {
        let (min, max) = range.bounds();
        let command = Command::SetAutomationTempoRange { channel: owner, min, max };
        crate::control_ui::command(s, command.name(), None, vec![command])?;
    }
    Ok(())
}

/// Clipboard contents in source beats and normalized levels. The destination keeps its placement and links.
#[derive(Clone)]
pub(crate) struct ClipState {
    points: Vec<os_model::AutoPoint>,
    lfo: os_model::clip_lfo::ClipLfo,
}

fn clip_by_owner(s: &State, owner: u32) -> Option<&os_model::Automation> {
    let project = &s.session.project;
    let channel = project.channels.iter().find(|channel| channel.id.0 == owner)?;
    project.automation(channel.index)
}

fn paste_state(s: &mut State, owner: u32) -> Option<String> {
    use crate::control::command::Taken;

    let clip = clip_by_owner(s, owner)?;
    let mut state = s.automation_clipboard.clone()?;
    let mut commands = Vec::new();
    if clip.points != state.points {
        // Point IDs are local to the owner. The pasted curve needs its own IDs.
        for point in &mut state.points {
            point.id = os_model::Id::NONE;
        }
        commands.push(Command::Put(Box::new(Taken::Points(owner, state.points))));
    }
    if clip.lfo != state.lfo {
        commands.push(Command::Put(Box::new(Taken::Lfo(owner, Box::new(state.lfo)))));
    }
    if commands.is_empty() {
        return None;
    }
    match crate::control_ui::command(s, "Paste automation clip state", None, commands) {
        Ok(_) => {
            crate::control_ui::settle_ids(s);
            None
        }
        Err(error) => Some(error),
    }
}

impl App {
    pub fn open_automation_clip_options(&mut self, clip: u16) {
        crate::control_ui::settle_ids(&mut self.state);
        let project = &self.state.session.project;
        let Some(channel) = project.channel(clip).filter(|_| project.automation(clip).is_some()) else { return };
        let owner = channel.id.0;
        let copy = PItem::new("Copy state", Cmd::Automation(CmdLink::CopyState(owner)));
        let mut paste = PItem::new("Paste state", Cmd::Automation(CmdLink::PasteState(owner)));
        if self.state.automation_clipboard.is_none() {
            paste = paste.off();
        }
        let (x, y) = self.mouse;
        let items = vec![copy, paste];
        self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    pub fn open_automation_targets(&mut self, clip: u16) {
        crate::control_ui::settle_ids(&mut self.state);
        let mut items = vec![PItem::head("Automation targets")];
        items.extend(target_items(&self.state, clip));
        if let Some(channel) = self.state.session.project.channel(clip)
            && tempo_range(&self.state, channel.id.0).is_some()
        {
            items.push(PItem::new("Tempo range (BPM)...", Cmd::Automation(CmdLink::EditTempoRange(channel.id.0))));
        }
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

pub fn run(s: &mut State, cmd: CmdLink, at: (f32, f32)) -> Option<String> {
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
        CmdLink::EditMapping(target) => {
            current_link(s, target)?;
            let x = at.0.min((s.screen.0 - MAPPING_FIELD_WIDTH - 8.0).max(0.0));
            let y = at.1.min((s.screen.1 - 28.0).max(0.0));
            crate::playlist::start_edit(s, EditTarget::InternalMapping(target), (x, y));
            if let Some(edit) = &mut s.playlist.edit {
                edit.sel = true;
            }
            None
        }
        CmdLink::CopyState(owner) => {
            let clip = clip_by_owner(s, owner)?;
            s.automation_clipboard = Some(ClipState { points: clip.points.clone(), lfo: clip.lfo.clone() });
            Some("Copied the automation curve and LFO".into())
        }
        CmdLink::PasteState(owner) => paste_state(s, owner),
        CmdLink::EditTempoRange(owner) => {
            tempo_range(s, owner)?;
            let x = at.0.min((s.screen.0 - 158.0).max(0.0));
            let y = at.1.min((s.screen.1 - 28.0).max(0.0));
            crate::playlist::start_edit(s, EditTarget::AutomationTempoRange(owner), (x, y));
            if let Some(edit) = &mut s.playlist.edit {
                edit.sel = true;
            }
            None
        }
        CmdLink::Smoothing(target, enabled) => set_mapping(s, target, None, Some(enabled)),
        CmdLink::ResetMapping(target) => set_mapping(s, target, Some(String::new()), Some(false)),
        CmdLink::Controller { target, source } => set_controller_link(s, target, source),
        CmdLink::SurfaceOutput { owner, output, target, connect } => {
            let source = surface_source(s, owner, output)?;
            if !connect && current_link(s, target).and_then(ControllerSource::of) != Some(source) {
                return None;
            }
            set_controller_link(s, target, connect.then_some(source))
        }
    }
}
