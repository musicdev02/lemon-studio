// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::container` (step 9: the session's side stays there).

#![allow(unused_imports)]
use crate::knobs::KnobUi;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
pub use crate::edit::container::*;
use os_engine::chain::{self, Chain};
use os_model::target::{self, Target as Auto, MEMBER_IDS, MEMBER_WET};
use os_model::{Id, Project, SlotPlugin};
use crate::app::{App, State, Win};
use crate::knobs::KnobId;
use crate::playlist::{Cmd, PItem, Popup};
use crate::plugins::{fx_key, fx_of, Hosted, Plugins, FX_KEY, MEMBER_KEY};
#[allow(unused_imports)]
use crate::container::*;

/// Shows the window of the container at place (`t`, `slot`).
pub fn show(s: &mut State, t: u16, slot: u8) {
    if s.container.at != (t, slot) {
        s.container.live.clear();
        s.container.panel = Panel::Members;
        s.container.route_from = None;
        s.container.node_pos.clear();
    }
    s.container.at = (t, slot);
    s.raise(Win::Container);
}

pub(crate) fn shown_audio_routes(s: &State, t: u16, k: u8, list: &[Member]) -> Vec<AudioRoute> {
    audio_routes(&s.session, t, k).unwrap_or_else(|| chain::serial_audio_routes(list.iter().map(|m| m.id)))
}

fn audio_route_name(s: &State, t: u16, k: u8, endpoint: AudioEndpoint, list: &[Member]) -> String {
    let title = |id| list.iter().find(|m| m.id == id).map_or("Member", Member::shown);
    match endpoint {
        AudioEndpoint::Input => "Input".into(),
        AudioEndpoint::Output => "Output".into(),
        AudioEndpoint::InputAux(bus) | AudioEndpoint::OutputAux(bus) => format!("Auxiliary {}", usize::from(bus) + 1),
        AudioEndpoint::Member(id) => title(id).into(),
        AudioEndpoint::MemberAux(id, bus) => {
            let name = auxiliary_audio_ports(&s.session, t, k, id, true).get(usize::from(bus)).and_then(Option::as_deref);
            match name {
                Some(name) => format!("{} · {name}", title(id)),
                None => format!("{} · Auxiliary {}", title(id), usize::from(bus) + 1),
            }
        }
    }
}

pub(crate) fn patcher_sidechain_menu(s: &State, slot: u8) -> Option<PItem> {
    use crate::mixer::MCmd;

    let track = crate::mixer::track(&s.session, s.selected_mixer)?;
    let patcher = track.slots.get(usize::from(slot))?.as_ref()?;
    let label = patcher_sidechain_label(patcher)?;
    let mut choices = vec![PItem::head(format!("Imported input · {label}"))];
    choices.extend(crate::mixer::inputs(&s.session, track.index).into_iter().filter_map(|index| {
        let source = crate::mixer::track(&s.session, index)?;
        crate::effect_ports::valid_output(&s.session.project, index, track.index).then(|| {
            let name = crate::mixer::name(&s.session, index);
            PItem::new(format!("{index} · {name}"), Cmd::Mixer(MCmd::RepairPatcherSidechain { owner: patcher.id.0, source: source.id.0 }))
        })
    }));
    if choices.len() == 1 {
        choices.push(PItem::head("Route a mixer track here to use it as the key input"));
    }
    Some(PItem::sub("Reconnect Patcher sidechain", choices))
}

pub(crate) fn reconnect_patcher_sidechain(s: &mut State, owner: u32, source: u32) -> Option<String> {
    use crate::control::command::{Command, Taken};

    let (track, slot) = match repair_patcher_sidechain(&s.session, owner, source) {
        Ok(prepared) => prepared,
        Err(message) => return Some(message),
    };
    let t = track.index;
    let command = Command::Put(Box::new(Taken::Track(Box::new(track))));
    match crate::control_ui::command(s, "Reconnect Patcher sidechain", None, vec![command]) {
        Ok(_) => {
            show(s, t, slot);
            s.container.panel = Panel::Audio;
            None
        }
        Err(message) => Some(message),
    }
}

fn replace_audio_routes(s: &mut State, container: u32, routes: Option<Vec<AudioRoute>>) -> Option<String> {
    use crate::control::command::{Command, ContainerAudioRouteIn};
    let routes = routes.map(|routes| routes.into_iter().map(ContainerAudioRouteIn::from).collect());
    member_edit(s, "Container audio routing", None, false, Command::SetContainerAudioRoutes { container, routes })
}

pub(crate) fn edit_audio_route(
    s: &mut State, container: u32, from: AudioEndpoint, to: AudioEndpoint, percent: Option<u8>,
) -> Option<String> {
    let (t, k) = id_place(&s.session, container)?;
    let list = members(&s.session, t, k)?;
    let mut routes = shown_audio_routes(s, t, k, &list);
    let position = routes.iter().position(|route| (route.from, route.to) == (from, to));
    match (position, percent) {
        (Some(i), Some(percent)) if pct(routes[i].gain) == i32::from(percent) => return None,
        (Some(i), Some(percent)) => routes[i].gain = f32::from(percent) / 100.0,
        (Some(i), None) => { routes.remove(i); }
        (None, Some(percent)) => routes.push(AudioRoute { from, to, gain: f32::from(percent) / 100.0 }),
        (None, None) => return None,
    }
    replace_audio_routes(s, container, Some(routes))
}

pub(crate) fn edit_channel_output(s: &mut State, container: u32, bus: u8, track: Option<u32>) -> Option<String> {
    use crate::control::command::Command;
    member_edit(s, "Container output track", None, false, Command::SetContainerOutputTrack { container, bus, track })
}

pub(crate) fn edit_note_route(s: &mut State, container: u32, from: u32, to: u32, connected: bool, source_port: Option<u32>) -> Option<String> {
    use crate::control::command::Command;
    member_edit(s, "Container note routing", None, false, Command::SetContainerNoteRoute { container, from, to, connected, source_port })
}

/// What a member's level knob shows: the level the chain plays while the window shows its container, else the list's.
pub fn shown_level(s: &State, t: u16, k: u8, id: u32, wet: bool) -> f32 {
    let live = s.container.live.get(&id).filter(|_| s.container.at == (t, k)).map(|l| if wet { l.0 } else { l.1 });
    live.or_else(|| level(&s.session, t, k, id, wet)).unwrap_or(0.0)
}

/// A level knob turned (`State::set_knob`): the list takes the level, no undo step (a drag's is taken at its press), and
/// the knob shows it until the chain plays it.
pub fn put_level(s: &mut State, t: u16, k: u8, id: u32, wet: bool, v: f32) {
    crate::follow::around(s, |s| s.session.set_knob(KnobId::Member(t, k, id, wet), v));
}

/// The open list's level knob shows `v` until the chain plays it (`put_level`).
pub fn show_level(s: &mut State, t: u16, k: u8, id: u32, wet: bool, v: f32) {
    if s.container.at == (t, k) {
        if let Some(l) = s.container.live.get_mut(&id) {
            *(if wet { &mut l.0 } else { &mut l.1 }) = v;
        }
    }
}

/// The right-click menu of a member's level knob: Reset, then its level's parameter menu (`params::level_items`).
pub fn knob_menu(s: &State, id: KnobId, x: f32, y: f32) -> Option<Popup> {
    let KnobId::Member(t, k, m, wet) = id else { return None };
    let mut items = vec![PItem::new("Reset", Cmd::Reset(crate::knobs::Control::Knob(id)))];
    items.extend(crate::params_ui::level_items(s, level_automation(&s.session, t, k, m, wet), crate::typein::Target::Member(t, k, m, wet)));
    Some(Popup { x, y, items, sub: None, scroll: [0; 2] })
}

/// Whether slot `slot` of the current track can be wrapped: a hosted effect, or (for Wrap all) a container.
pub fn can_wrap(app: &App, slot: u8, all: bool) -> bool {
    let t = app.state.selected_mixer;
    app.state.session.plugins.hosted.contains_key(&fx_key(t, slot)) || (all && members(&app.state.session, t, slot).is_some())
}

/// Whether rack row `row`'s instrument can be wrapped: a plugin channel whose plugin is hosted (not a sampler, whose
/// sample is the channel's).
pub fn can_wrap_channel(s: &State, row: usize) -> bool {
    let ch = s.session.project.channels.get(row);
    ch.is_some_and(|c| c.kind == os_model::ChannelKind::Plugin && !is_container_channel(c)) && s.session.hosted_rows.contains(&row)
}

/// Sets the wet (`wet`) or dry level of member `id` of the container in slot `k` of track `t` to `v` (0..1): one undo
/// step. The chain takes the level on the next tick, keeping its instances (`App::sync_containers`).
pub fn set_level(s: &mut State, t: u16, k: u8, id: u32, wet: bool, v: f32) {
    if leveled(&s.session, t, k, id, wet, v).is_none() {
        return;
    }
    if let Some(c) = level_cmd(s, t, k, id, wet, v) {
        member_edit(s, LEVEL, None, false, c);
    }
}

/// The id of the slot or channel holding the container at place (`t`, `k`), for commands.
fn container_id(s: &mut State, t: u16, k: u8) -> Option<u32> {
    crate::mixer::track_ids(s);
    crate::edit::container::place_id(&s.session, t, k).map(|i| i.0)
}

/// `Command::SetMember` on member `member` of the container at place (`t`, `k`) setting nothing yet.
fn member_cmd(s: &mut State, t: u16, k: u8, member: u32) -> Option<crate::control::command::Command> {
    let container = container_id(s, t, k)?;
    Some(crate::control::command::Command::SetMember { container, member, wet: None, dry: None, name: None, color: None, icon: None, auto_bypass: None, threaded: None })
}

/// `member_cmd` setting the wet (`wet`) or dry level to `v`.
fn level_cmd(s: &mut State, t: u16, k: u8, id: u32, wet: bool, v: f32) -> Option<crate::control::command::Command> {
    let mut c = member_cmd(s, t, k, id)?;
    if let crate::control::command::Command::SetMember { wet: w, dry: d, .. } = &mut c {
        *(if wet { w } else { d }) = Some(f64::from(v));
    }
    Some(c)
}

/// A container edit: command `c` as one undo step `name` (`run`: a controller's run joins it; `knob`: none while Undo
/// knob tweaks is off). The chain follows on the next tick, keeping its instances (`App::sync_containers`).
fn member_edit(s: &mut State, name: &'static str, run: Option<crate::history::Run>, knob: bool, c: crate::control::command::Command) -> Option<String> {
    let r = if knob { crate::control_ui::knob_command(s, name, run, vec![c]) } else { crate::control_ui::command(s, name, run, vec![c]) };
    r.err()
}

pub(crate) fn apply_macro(s: &mut State, container: u32, edit: MacroEdit) -> Option<String> {
    use crate::control::command::Command;
    member_edit(s, edit.label(), None, false, Command::EditContainerMacros { container, edit })
}

pub(crate) fn macro_control(s: &State, owner: u32, id: u8) -> Option<MacroControl> {
    let (t, k) = id_place(&s.session, owner)?;
    macros(&s.session, t, k).into_iter().find(|m| m.id == id)
}

pub(crate) fn macro_automation(s: &State, t: u16, k: u8, id: u8) -> Option<(u32, String, f64)> {
    let control = macros(&s.session, t, k).into_iter().find(|m| m.id == id)?;
    let name = format!("{} - {}", place_name(&s.session, t, k), control.name);
    let target = item_target(&s.session, t, k, u16::from(id))?;
    Some((target, name, f64::from(s.knob(KnobId::Macro(t, k, id)))))
}

pub(crate) fn set_macro_range(s: &mut State, owner: u32, id: u8, member: u32, item: u16, text: &str) -> Option<String> {
    let percent = |text: &str| text.trim().trim_end_matches('%').trim().parse::<f32>().ok()
        .filter(|x| (0.0..=100.0).contains(x)).map(|x| x / 100.0);
    let Some((low, high)) = text.split_once("..").and_then(|(a, b)| Some((percent(a)?, percent(b)?))) else {
        return Some("Enter the lower and upper percentages, such as 20..80".into());
    };
    apply_macro(s, owner, MacroEdit::SetRange { id, member, item, low, high })
}

fn macro_parameter_items(s: &State, t: u16, k: u8, member: u32) -> Vec<(u16, String)> {
    let mut params = vec![(target::MEMBER_WET, "Wet level".into()), (target::MEMBER_DRY, "Dry level".into())];
    if let Some(p) = member_key(&s.session, place_key(t, k), member).and_then(|key| s.session.plugins.hosted.get(&key))
        && let Ok(p) = p.plugin.try_lock()
    {
        params.extend((0..p.param_count().min(usize::from(MEMBER_WET))).filter_map(|i| {
            let info = p.param_info(i).filter(|p| p.automatable && !p.read_only && !p.hidden)?;
            Some((i as u16, info.name))
        }));
    }
    params
}

fn macro_items(s: &State, owner: u32, t: u16, k: u8, id: u8, list: &[Member]) -> Option<Vec<PItem>> {
    use crate::{mixer::MCmd, playlist::EditTarget};
    let controls = macros(&s.session, t, k);
    let control = controls.iter().find(|m| m.id == id)?;
    let edit = |edit| Cmd::Mixer(MCmd::EditMacro(owner, edit));
    let text = |target| Cmd::Mixer(MCmd::MacroText(target));
    let knob = KnobId::Macro(t, k, id);
    let mut items = vec![PItem::new("Reset", Cmd::Reset(crate::knobs::Control::Knob(knob)))];
    items.extend(crate::params_ui::level_items(s, macro_automation(s, t, k, id), knob.target()));
    items.push(PItem::new("Rename...", text(EditTarget::MacroName(owner, id))));
    let mut available = Vec::new();
    let mut connected = Vec::new();
    for member in list {
        let params = macro_parameter_items(s, t, k, member.id);
        let free: Vec<_> = params.iter().filter(|(item, _)| !controls.iter().flat_map(|m| &m.links)
            .any(|l| (l.member, l.item) == (member.id, *item))).map(|(item, name)| {
            PItem::new(name.clone(), edit(MacroEdit::Connect { id, member: member.id, item: *item, low: 0.0, high: 1.0 }))
        }).collect();
        if !free.is_empty() {
            available.push(PItem::sub(member.shown().to_owned(), free));
        }
        for link in control.links.iter().filter(|l| l.member == member.id) {
            let param = params.iter().find(|(item, _)| *item == link.item).map(|p| p.1.as_str());
            let title = format!("{} · {}  {}–{}%", member.shown(), param.unwrap_or("Parameter"), pct(link.low), pct(link.high));
            connected.push(PItem::sub(title, vec![
                PItem::new("Edit range...", text(EditTarget::MacroRange(owner, id, member.id, link.item))),
                PItem::new("Disconnect", edit(MacroEdit::Disconnect { id, member: member.id, item: link.item })),
            ]));
        }
    }
    if !available.is_empty() {
        items.push(PItem::sub("Connect to", available));
    }
    if !connected.is_empty() {
        items.push(PItem::sub("Connections", connected));
    }
    items.push(PItem::sep());
    items.push(PItem::new("Delete macro", edit(MacroEdit::Delete { id })));
    Some(items)
}

/// `set_level` from a controller (a remote link): one undo step while the same level keeps moving, none while Undo
/// knob tweaks is off, as a knob's.
pub fn set_level_run(s: &mut State, t: u16, k: u8, id: u32, wet: bool, v: f32) {
    if leveled(&s.session, t, k, id, wet, v).is_none() {
        return;
    }
    let run = crate::history::Run::Member(t, k, id, wet);
    if let Some(c) = level_cmd(s, t, k, id, wet, v) {
        member_edit(s, LEVEL, Some(run), true, c);
    }
}

/// Member `id` of the container at place (`t`, `k`) as `f` changes its own settings (its CPU switches, name, colour or
/// icon; spec: plugins/patcher/README.md §4.5): one undo step `name`, none when nothing changed. Saved with the
/// container; the chain takes an Auto-bypass switch on the next tick, keeping its instances.
pub fn edit_own(s: &mut State, t: u16, k: u8, id: u32, name: &'static str, f: impl FnOnce(&mut Member)) {
    let Some(was) = members(&s.session, t, k).and_then(|l| l.into_iter().find(|m| m.id == id)) else { return };
    let mut m = was.clone();
    f(&mut m);
    let Some(mut c) = member_cmd(s, t, k, id) else { return };
    if let crate::control::command::Command::SetMember { name: n, color, icon, auto_bypass, threaded, .. } = &mut c {
        if m.label != was.label {
            *n = Some(m.label.clone().unwrap_or_default());
        }
        if m.color != was.color {
            *color = Some(crate::control::command::color_text(m.color).unwrap_or_default());
        }
        if m.icon != was.icon {
            *icon = Some(crate::icon::ICONS.iter().find(|(_, i)| Some(*i) == m.icon).map_or(String::new(), |(n, _)| n.to_string()));
        }
        if m.cpu.smart_disable != was.cpu.smart_disable {
            *auto_bypass = Some(m.cpu.smart_disable);
        }
        if m.cpu.threaded != was.cpu.threaded {
            *threaded = Some(m.cpu.threaded);
        }
    }
    if let Some(e) = member_edit(s, name, None, false, c) {
        s.message = Some(e);
    }
}

/// A name typed for member `id` (the inline box of Rename, color and icon...): an empty one, or its plugin's name,
/// clears it.
pub fn rename(s: &mut State, t: u16, k: u8, id: u32, text: &str) {
    let text = text.trim();
    edit_own(s, t, k, id, NAME, |m| m.label = (!text.is_empty() && text != m.name).then(|| text.to_string()));
}

/// The slot menu's Container ▸ for a container in slot `slot` of the current track: its members, "1. Lemon Limiter
/// (wet 100%, dry 0%)", each opening its window, then Edit list... (the container's window, `show`).
pub fn list_items(s: &State, slot: u8) -> Option<Vec<PItem>> {
    let m = members(&s.session, s.selected_mixer, slot)?;
    let mx = |i: usize, op: Op| Cmd::Mixer(crate::mixer::MCmd::Member(slot, i, op));
    let mut v: Vec<PItem> = m.iter().enumerate().map(|(i, m)| PItem::new(label(i, m), mx(i, Op::Open))).collect();
    if v.is_empty() {
        v.push(PItem::new("(empty)", Cmd::Nothing).off());
    }
    v.push(PItem::sep());
    v.push(PItem::new("Edit list...", Cmd::Mixer(crate::mixer::MCmd::ContainerList(slot))));
    Some(v)
}

/// Member `i`'s menu in the container's window, on the container in slot `slot` of track `t` (its Move and Remove act on
/// the selected track's: `on_track` for another): Open editor, Wet: …% ▸ and Dry: …% ▸ (the parameter menu:
/// automation, remote control, the value box), Move up, Move down, Remove.
fn member_ops(s: &State, t: u16, slot: u8, m: &[Member], i: usize) -> Vec<PItem> {
    let mx = |op: Op| Cmd::Mixer(crate::mixer::MCmd::Member(slot, i, op));
    let on = |it: PItem, yes: bool| if yes { it } else { it.off() };
    // A level's submenu: the parameter menu of a knob (automation, remote control, value), Enter value... in percents.
    let level = |id: u32, wet: bool, v: f32| {
        let label = format!("{}: {}%", if wet { "Wet" } else { "Dry" }, pct(v));
        let create = level_automation(&s.session, t, slot, id, wet);
        PItem::sub(label, crate::params_ui::level_items(s, create, crate::typein::Target::Member(t, slot, id, wet)))
    };
    let mem = &m[i];
    vec![
        PItem::new("Open editor", mx(Op::Open)),
        level(mem.id, true, mem.wet),
        level(mem.id, false, mem.dry),
        on(PItem::new("Move up", mx(Op::Up)), i > 0),
        on(PItem::new("Move down", mx(Op::Down)), i + 1 < m.len()),
        PItem::new("Remove", mx(Op::Remove)),
    ]
}

impl App {
    /// Wrap in container and Wrap all in container (`all`) on slot `slot` of the current track as one undo step, then
    /// the remote control links of what moved follow it, in the same step (`relink`).
    pub fn wrap_slot(&mut self, slot: u8, all: bool) -> Option<String> {
        use crate::control::command::Command;
        let name = if all { WRAP_ALL } else { WRAP };
        let s = &mut self.state;
        crate::mixer::track_ids(s);
        let track = crate::mixer::track(&s.session, s.selected_mixer)?.id.0;
        match crate::control_ui::command(s, name, None, vec![Command::WrapEffects { track, slot, all }]) {
            Ok(r) => r.first().and_then(|v| v["message"].as_str()).map(str::to_string),
            Err(e) => Some(e.trim_start_matches("command 0: ").to_string()),
        }
    }

    /// The container list's entries on member `i` of the container in slot `slot` of the current track: Open editor, or
    /// (inside the undo step, `mixer::run`) Move up, Move down, Remove. The chain follows on the next tick.
    pub fn edit_member(&mut self, slot: u8, i: usize, op: Op) -> Option<String> {
        let t = self.state.selected_mixer;
        let list = members(&self.state.session, t, slot)?;
        if i >= list.len() {
            return None;
        }
        use crate::control::command::Command;
        let member = list[i].id;
        let s = &mut self.state;
        let container = container_id(s, t, slot)?;
        let (name, c) = match op {
            Op::Open => return self.open_member(t, slot, member),
            Op::Up if i > 0 => (MOVE, Command::MoveMember { container, member, to: i - 1 }),
            Op::Down if i + 1 < list.len() => (MOVE, Command::MoveMember { container, member, to: i + 1 }),
            Op::Remove => (REMOVE, Command::RemoveMember { container, member }),
            _ => return None,
        };
        member_edit(s, name, None, false, c)
    }

    /// Add effect ▸ in the container's list: effect `index` (of `Plugins::effects`; an instrument of
    /// `Plugins::available` for `instrument`, a channel's container only) at the end of the container in slot `slot` of
    /// the current track (the row in the track's place for a channel's), from the plugin's defaults: an effect wet
    /// only, an instrument at [`INSTRUMENT_LEVELS`]. Inside the undo step (`mixer::run`).
    pub fn add_member(&mut self, slot: u8, index: usize, instrument: bool) -> Option<String> {
        let t = self.state.selected_mixer;
        members(&self.state.session, t, slot)?;
        if instrument && slot != CHANNEL {
            return None;
        }
        let plugin = if instrument { self.state.session.plugins.available.get(index)? } else { self.state.session.plugins.effects.get(index)? }.desc.uid();
        let s = &mut self.state;
        let container = container_id(s, t, slot)?;
        let name = if instrument { ADD_INSTRUMENT } else { ADD };
        member_edit(s, name, None, false, crate::control::command::Command::AddMember { container, plugin, instrument })
    }

    /// A member window's Replace ▸: effect `index` (of `Plugins::effects`; an instrument of `Plugins::available` for
    /// `instrument`) in place of member `i` of the container in slot `slot` of the current track, from the plugin's
    /// defaults; the member keeps its place, id and levels, so its level's clips and links stay on it (as a slot's do
    /// when its effect is replaced). Inside the undo step (`mixer::run`).
    pub fn replace_member(&mut self, slot: u8, i: usize, index: usize, instrument: bool) -> Option<String> {
        let t = self.state.selected_mixer;
        let list = members(&self.state.session, t, slot)?;
        let plugin = if instrument { self.state.session.plugins.available.get(index)? } else { self.state.session.plugins.effects.get(index)? }.desc.uid();
        let member = list.get(i)?.id;
        let s = &mut self.state;
        let container = container_id(s, t, slot)?;
        member_edit(s, REPLACE, None, false, crate::control::command::Command::ReplaceMember { container, member, plugin, instrument })
    }

    /// The channel menu's Wrap in container (the original's Patcherize on a channel; spec: plugins/patcher/
    /// README.md §3.3, §4.4): rack row `row`'s instrument becomes the first member of a container on the channel, at
    /// [`INSTRUMENT_LEVELS`], with its state; the channel keeps its name, colour, notes, steps, mixer track and settings,
    /// which act on the container's output. One undo step: the channel takes a new id, so the instrument kept under the
    /// old one (`Plugins::keep`) comes back with an undo, as Replace's does. The clips, recorded pattern events and links
    /// on the instrument's parameters follow it onto its member (spec §4.5); those on the channel's own settings stay.
    pub fn wrap_channel(&mut self, row: usize) -> Option<String> {
        use crate::control::command::Command;
        let s = &mut self.state;
        crate::mixer::track_ids(s);
        let channel = s.session.project.channels.get(row)?.id.0;
        match crate::control_ui::command(s, WRAP, None, vec![Command::WrapInstrument { channel }]) {
            Ok(r) => {
                if let Ok(t) = u16::try_from(row) {
                    show(s, t, CHANNEL);
                }
                r.first().and_then(|v| v["message"].as_str()).map(str::to_string)
            }
            Err(e) => Some(e.trim_start_matches("command 0: ").to_string()),
        }
    }

    /// The browser's container entry dropped on the mixer (spec: plugins/patcher/README.md §3.3 "Shift+drop", §2.8):
    /// with Shift on a filled slot `slot` of the current track, Wrap in container on it, the same one undo step as the
    /// slot menu's; else an empty container in that slot (replacing its plugin, as an effect dropped there does) or in
    /// the track's first free slot, one step "Add effect". Lemon Studio's own: a Shift+drop on an empty slot or beside
    /// the slots is a plain drop, as there is no plugin to wrap.
    pub fn drop_container_on_slot(&mut self, slot: Option<u8>, shift: bool) -> Option<String> {
        let t = self.state.selected_mixer;
        let filled = |k: u8| crate::mixer::track(&self.state.session, t).is_some_and(|m| m.slots[usize::from(k)].is_some());
        if let Some(k) = slot.filter(|&k| shift && filled(k)) {
            return crate::mixer::run(self, crate::mixer::MCmd::Wrap(k, false));
        }
        let free = || crate::mixer::track(&self.state.session, t).and_then(|m| m.slots.iter().position(Option::is_none)).map(|k| k as u8);
        match slot.or_else(free) {
            Some(k) => crate::mixer::run(self, crate::mixer::MCmd::AddContainer(k)),
            None => Some("Every slot of this track is in use".into()),
        }
    }

    /// The browser's container entry dropped on the channel rack (spec: plugins/patcher/README.md §3.3 "Shift+drop",
    /// §2.8): with Shift on rack row `row`, the channel menu's Wrap in container on it (one undo step; a channel whose
    /// plugin cannot be wrapped says so and stays as it is); else a new channel at the bottom of the rack holding an
    /// empty container, as a generator dropped on the rack adds one, one step "Add channel". Lemon Studio's own: a
    /// Shift+drop beside the rows is a plain drop.
    pub fn drop_container_on_rack(&mut self, row: Option<usize>, shift: bool) -> Option<String> {
        if let Some(r) = row.filter(|_| shift) {
            return self.wrap_channel(r);
        }
        let s = &mut self.state;
        crate::mixer::track_ids(s);
        let c = crate::control::command::Command::AddChannel { name: None, plugin: Some(CONTAINER.into()), sample: None, track: None, kind: None, color: None, target: None, points: Vec::new(), children: Vec::new() };
        let id = match crate::control_ui::command(s, crate::history::ADD_CHANNEL, None, vec![c]) {
            Ok(r) => r.first().and_then(|v| v["channel"].as_u64())? as u32,
            Err(e) => return Some(e),
        };
        let row = s.session.project.channels.iter().position(|c| c.id.0 == id)?;
        s.selected_channel = row;
        s.rack.select_only(row);
        crate::rack::autosize(s);
        show(s, row as u16, CHANNEL);
        None
    }

    /// Finish an audio connection made with the mouse.
    pub(crate) fn connect_container_audio(&mut self, from: AudioEndpoint, to: AudioEndpoint) {
        self.state.container.route_from = None;
        let (t, k) = self.state.container.at;
        let existing = members(&self.state.session, t, k).is_none_or(|members| {
            shown_audio_routes(&self.state, t, k, &members).iter().any(|r| (r.from, r.to) == (from, to))
        });
        if !existing && let Some(id) = container_id(&mut self.state, t, k) {
            self.state.message = edit_audio_route(&mut self.state, id, from, to, Some(100));
        }
        self.invalidate();
    }

    /// The container window's controls (`CAct`).
    pub fn container_act(&mut self, a: CAct) {
        let (t, k) = self.state.container.at;
        let Some(list) = members(&self.state.session, t, k) else { return };
        let (x, y) = self.mouse;
        let s = &self.state;
        let mut items = match a {
            CAct::Presets => return crate::container_presets::menu(self, t, k),
            CAct::Panel(panel) => {
                self.state.container.panel = panel;
                self.state.container.route_from = None;
                self.invalidate();
                return;
            }
            CAct::AudioSource(endpoint) => {
                let state = &mut self.state.container;
                state.route_from = (state.route_from != Some(endpoint)).then_some(endpoint);
                self.invalidate();
                return;
            }
            CAct::AudioDestination(to) => {
                if let Some(from) = self.state.container.route_from {
                    self.connect_container_audio(from, to);
                } else {
                    self.container_audio_menu(to);
                }
                return;
            }
            CAct::AuxiliaryAudioPorts(id, output) => return self.container_auxiliary_audio_menu(id, output),
            CAct::ContainerAudioInputs => return self.container_boundary_audio_menu(true),
            CAct::ContainerAudioOutputs => return self.container_boundary_audio_menu(false),
            CAct::ChannelOutputTracks => return self.container_output_tracks_menu(),
            CAct::RestoreSerial => {
                if audio_routes(&self.state.session, t, k).is_some()
                    && let Some(id) = container_id(&mut self.state, t, k)
                {
                    self.state.message = replace_audio_routes(&mut self.state, id, None);
                }
                self.state.container.route_from = None;
                self.invalidate();
                return;
            }
            CAct::AutoLayout => {
                self.state.container.node_pos.clear();
                self.invalidate();
                return;
            }
            CAct::GraphNode(endpoint) => {
                let now = crate::anim::now();
                let double = matches!(self.graph_click, Some((ep, at)) if ep == endpoint && now.duration_since(at).as_millis() < 400);
                self.graph_click = if double { None } else { Some((endpoint, now)) };
                if double
                    && let AudioEndpoint::Member(id) = endpoint
                    && let Some(i) = list.iter().position(|m| m.id == id)
                {
                    self.container_act(CAct::Open(i));
                    return;
                }
                let win = crate::views::container::rect(&self.state);
                let canvas = crate::views::container::graph_canvas(win);
                let routes = shown_audio_routes(&self.state, t, k, &list);
                let positions = crate::views::container::node_positions(&self.state, canvas, &list, &routes);
                if let Some(&(rx, ry)) = positions.get(&endpoint) {
                    let dx = self.mouse.0 - (canvas.x + rx);
                    let dy = self.mouse.1 - (canvas.y + ry);
                    self.drag = Some(crate::app::Drag::ContainerNode { endpoint, dx, dy });
                }
                return;
            }
            CAct::AddMacro => {
                let existing = macros(&s.session, t, k);
                let name = (1..=MACRO_COUNT + 1).map(|i| format!("Macro {i}"))
                    .find(|name| !existing.iter().any(|m| m.name == *name)).unwrap_or_else(|| "Macro".into());
                if let Some(owner) = container_id(&mut self.state, t, k) {
                    self.state.message = apply_macro(&mut self.state, owner, MacroEdit::Add { name });
                }
                self.invalidate();
                return;
            }
            CAct::MacroMenu(id) => {
                let Some(owner) = container_id(&mut self.state, t, k) else { return };
                if let Some(items) = macro_items(&self.state, owner, t, k, id, &list) {
                    self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
                }
                return;
            }
            CAct::NoteRouteMenu(from) if k == CHANNEL => return self.container_note_menu(from),
            CAct::NoteRouteMenu(_) => return,
            CAct::ToggleNoteInput(_) | CAct::RestoreNoteInputs if k == CHANNEL => {
                let members = match a {
                    CAct::ToggleNoteInput(member) => {
                        let mut inputs = note_inputs(&s.session, t).unwrap_or_else(|| {
                            list.iter().filter(|m| m.instrument).map(|m| m.id).collect()
                        });
                        if let Some(index) = inputs.iter().position(|&id| id == member) {
                            inputs.remove(index);
                        } else {
                            inputs.push(member);
                        }
                        Some(inputs)
                    }
                    _ => None,
                };
                if let Some(container) = container_id(&mut self.state, t, k) {
                    use crate::control::command::Command;
                    self.state.message = member_edit(&mut self.state, "Container note inputs", None, false,
                        Command::SetContainerNoteInputs { container, members });
                }
                self.invalidate();
                return;
            }
            CAct::ToggleNoteInput(_) | CAct::RestoreNoteInputs => return,
            CAct::Open(i) => {
                let Some(id) = list.get(i).map(|m| m.id) else { return };
                if let Some(msg) = self.open_member(t, k, id) {
                    self.state.message = Some(msg);
                }
                return;
            }
            CAct::Menu(i) if i < list.len() => member_ops(s, t, k, &list, i),
            CAct::Menu(_) => return,
            CAct::Add if list.len() >= MAX_MEMBERS => {
                self.state.message = Some(format!("A container holds at most {MEMBER_IDS} effects"));
                return;
            }
            // The plugin palette, its picks going to this container's track (spec: ui/plugin-menu.md §6).
            CAct::Add => return self.open_plugin_palette(crate::plugin_menu::Target::Container(k), (x, y), Some(t)),
        };
        on_track(t, &mut items);
        self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
    }

    /// A right click in the container's window: a member's name opens its menu, a level knob its parameter menu.
    /// Returns whether `a` was one.
    pub fn container_right(&mut self, a: &crate::app::Action) -> bool {
        use crate::app::Action;
        let (x, y) = self.mouse;
        match *a {
            Action::Container(CAct::Open(i) | CAct::Menu(i)) => self.container_act(CAct::Menu(i)),
            Action::Container(CAct::GraphNode(AudioEndpoint::Member(id))) => {
                let (t, k) = self.state.container.at;
                if let Some(i) = members(&self.state.session, t, k).and_then(|list| list.iter().position(|m| m.id == id)) {
                    self.container_act(CAct::Menu(i));
                }
            }
            Action::Container(CAct::AudioDestination(to)) => self.container_audio_menu(to),
            Action::Container(CAct::AuxiliaryAudioPorts(id, output)) => self.container_auxiliary_audio_menu(id, output),
            Action::Container(CAct::ContainerAudioInputs) => self.container_boundary_audio_menu(true),
            Action::Container(CAct::ContainerAudioOutputs) => self.container_boundary_audio_menu(false),
            Action::Container(CAct::NoteRouteMenu(from)) => self.container_note_menu(from),
            Action::Container(CAct::MacroMenu(id)) | Action::Knob(KnobId::Macro(_, _, id)) => self.container_act(CAct::MacroMenu(id)),
            Action::Knob(id @ KnobId::Member(..)) => self.state.playlist.popup = knob_menu(&self.state, id, x, y),
            _ => return false,
        }
        true
    }

    fn container_audio_menu(&mut self, to: AudioEndpoint) {
        use crate::mixer::MCmd;
        let (t, k) = self.state.container.at;
        let Some(container) = container_id(&mut self.state, t, k) else { return };
        let Some(list) = members(&self.state.session, t, k) else { return };
        let mut items = Vec::new();
        for route in shown_audio_routes(&self.state, t, k, &list).into_iter().filter(|route| route.to == to) {
            let change = |gain| Cmd::Mixer(MCmd::ContainerAudioRoute(container, route.from, to, gain));
            let gains = [0, 25, 50, 75, 100].into_iter().map(|gain| {
                let mark = crate::playlist::Mark::Radio(i32::from(gain) == pct(route.gain));
                PItem::new(format!("{gain}%"), change(Some(gain))).mark(mark)
            }).collect();
            let name = audio_route_name(&self.state, t, k, route.from, &list);
            items.push(PItem::sub(format!("{name}  {}%", pct(route.gain)), vec![
                PItem::sub("Gain", gains),
                PItem::new("Disconnect", change(None)),
            ]));
        }
        if items.is_empty() {
            items.push(PItem::head("No incoming audio cables"));
        }
        let (x, y) = self.mouse;
        self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    fn container_boundary_audio_menu(&mut self, input: bool) {
        use crate::{mixer::MCmd, playlist::Mark};
        let (t, k) = self.state.container.at;
        let s = &self.state;
        let Some(list) = members(&s.session, t, k) else { return };
        let routes = shown_audio_routes(s, t, k, &list);
        let mut items = vec![PItem::head(if input { "Container inputs" } else { "Container outputs" })];
        let mut unused = Vec::new();
        for bus in 0..os_engine::MAX_HOSTED_AUX_INPUTS as u8 {
            let port = if input { AudioEndpoint::InputAux(bus) } else { AudioEndpoint::OutputAux(bus) };
            let wired = routes.iter().any(|route| if input { route.from == port } else { route.to == port });
            let name = audio_route_name(s, t, k, port, &list);
            let item = PItem::new(name, Cmd::Mixer(MCmd::ChooseContainerAudioPort(port, input))).mark(Mark::Check(wired));
            if wired {
                items.push(item);
            } else if input || s.container.route_from.is_some() {
                unused.push(item);
            }
        }
        if !unused.is_empty() {
            items.push(unused.remove(0));
            if !unused.is_empty() {
                items.push(PItem::sub(if input { "More inputs" } else { "More outputs" }, unused));
            }
        }
        if items.len() == 1 {
            items.push(PItem::head("Select a source to connect an auxiliary output"));
        }
        let (x, y) = self.mouse;
        self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    fn container_output_tracks_menu(&mut self) {
        use crate::{mixer::MCmd, playlist::Mark};
        let (row, slot) = self.state.container.at;
        if slot != CHANNEL {
            return;
        }
        let Some(owner) = container_id(&mut self.state, row, slot) else { return };
        crate::mixer::track_ids(&mut self.state);
        let s = &self.state.session;
        let last = crate::edit::mixer::inserts(s);
        let tracks = s.project.mixer.iter().filter(|m| m.index <= last);
        let mut items = vec![PItem::head("Mixer outputs")];
        for port in channel_output_ports(s, row) {
            let command = |track| Cmd::Mixer(MCmd::ContainerOutputTrack(owner, port.bus, track));
            let mut picks = vec![PItem::new("None", command(None)).mark(Mark::Radio(port.track.is_none()))];
            if port.connected {
                picks.extend(tracks.clone().map(|m| {
                    let title = crate::edit::mixer::name(s, m.index);
                    let choice = Some(m.id.0);
                    PItem::new(title, command(choice)).mark(Mark::Radio(port.track == choice))
                }));
            }
            let endpoint = AudioEndpoint::OutputAux(port.bus);
            let title = audio_route_name(&self.state, row, slot, endpoint, &[]);
            items.push(PItem::sub(title, picks));
        }
        if items.len() == 1 {
            items.push(PItem::head("Connect audio to an auxiliary output first"));
        }
        let (x, y) = self.mouse;
        self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    fn container_auxiliary_audio_menu(&mut self, member: u32, output: bool) {
        let (t, k) = self.state.container.at;
        let s = &self.state;
        let Some(list) = members(&s.session, t, k) else { return };
        let named = auxiliary_audio_ports(&s.session, t, k, member, output);
        let mut ports: BTreeMap<u8, (String, bool)> = named.iter().enumerate()
            .filter_map(|(bus, name)| Some((u8::try_from(bus).ok()?, (name.as_ref()?.clone(), true)))).collect();
        for route in shown_audio_routes(s, t, k, &list) {
            let endpoint = if output { route.from } else { route.to };
            if let AudioEndpoint::MemberAux(id, bus) = endpoint
                && id == member
            {
                ports.entry(bus).or_insert_with(|| (format!("Auxiliary {} (unavailable)", usize::from(bus) + 1), false));
            }
        }
        let selected = s.container.route_from;
        let mut items = vec![PItem::head(if output { "Auxiliary outputs" } else { "Auxiliary inputs" })];
        for (bus, (name, available)) in ports {
            let port = AudioEndpoint::MemberAux(member, bus);
            let command = Cmd::Mixer(crate::mixer::MCmd::ChooseContainerAudioPort(port, output));
            let item = PItem::new(name, command).mark(crate::playlist::Mark::Check(output && selected == Some(port)));
            items.push(if available || (!output && selected.is_none()) { item } else { item.off() });
        }
        if items.len() == 1 {
            items.push(PItem::head("No auxiliary ports available"));
        }
        let (x, y) = self.mouse;
        self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    fn container_note_menu(&mut self, from: u32) {
        use crate::{mixer::MCmd, playlist::Mark};
        let (row, slot) = self.state.container.at;
        if slot != CHANNEL {
            return;
        }
        let Some(container) = container_id(&mut self.state, row, slot) else { return };
        let ses = &self.state.session;
        let Some(list) = members(ses, row, slot) else { return };
        let routes = note_routes(ses, row);
        let available = sends_notes(ses, row, from);
        let ports = note_output_ports(ses, row, from);
        let mut items = vec![PItem::head("Send events to")];
        for member in list.iter().filter(|m| m.instrument && m.id != from) {
            let route = routes.iter().find(|route| route.from == from && route.to == member.id);
            let command = |connected, source_port| Cmd::Mixer(MCmd::ContainerNoteRoute(container, from, member.id, connected, source_port));
            let label = member.shown().to_owned();
            if ports.len() > 1 || route.is_some_and(|route| route.source_port.is_some()) {
                let selected = route.map(|route| route.source_port);
                let mut choices = vec![PItem::new("Disconnected", command(false, None)).mark(Mark::Check(selected.is_none()))];
                let all = PItem::new("All outputs", command(true, None)).mark(Mark::Check(selected == Some(None)));
                choices.push(if available { all } else { all.off() });
                for port in ports {
                    choices.push(PItem::new(port.name.clone(), command(true, Some(port.id)))
                        .mark(Mark::Check(selected == Some(Some(port.id)))));
                }
                if let Some(Some(id)) = selected && !ports.iter().any(|port| port.id == id) {
                    choices.push(PItem::head("Saved output unavailable"));
                }
                items.push(PItem::sub(label, choices).mark(Mark::Check(route.is_some())));
            } else {
                let item = PItem::new(label, command(route.is_none(), None)).mark(Mark::Check(route.is_some()));
                items.push(if available || route.is_some() { item } else { item.off() });
            }
        }
        if items.len() == 1 {
            items.push(PItem::head("Add an instrument to receive events"));
        }
        let (x, y) = self.mouse;
        self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    /// Every tick while the container's window is shown: the levels its chain plays (an automated level moves its knob),
    /// repainted when they change. A container gone (an undo, a deleted slot) closes the window.
    fn mirror_levels(&mut self) {
        if !self.state.shown(Win::Container) {
            return;
        }
        let (t, k) = self.state.container.at;
        if members(&self.state.session, t, k).is_none() {
            self.state.hide(Win::Container);
            self.invalidate();
            return;
        }
        let Some(live) = self.state.session.plugins.containers.get(&place_key(t, k)) else { return };
        let Ok(c) = live.fx.try_lock() else { return };
        let now: BTreeMap<u32, (f32, f32)> = c.members.iter().map(|m| (m.id, (m.wet, m.dry))).collect();
        drop(c);
        if now != self.state.container.live {
            self.state.container.live = now;
            self.damage_win(Win::Container);
        }
    }

    /// Opens the window of member `id` of the container at place (`t`, `slot`).
    pub fn open_member(&mut self, t: u16, slot: u8, id: u32) -> Option<String> {
        let live = self.state.session.plugins.containers.get(&place_key(t, slot))?;
        let Some(key) = live.shape.iter().position(|s| s.0 == id).and_then(|at| live.keys[at]) else {
            return Some("This plugin is not loaded (it was not found)".into());
        };
        self.open_member_key(key)
    }

    /// Opens the window of the member hosted under `key`.
    pub fn open_member_key(&mut self, key: usize) -> Option<String> {
        #[cfg(not(plugin_windows))]
        {
            let _ = key;
            Some(crate::app::plugin_windows_off())
        }
        #[cfg(plugin_windows)]
        {
            let info = self.member_infos().remove(&key)?;
            match self.state.editor_host.open_window(&mut self.state.session.plugins, key, info) {
                Ok(()) => {
                    self.state.raise(crate::app::Win::Hosted(key));
                    None
                }
                Err(e) => Some(format!("Plugin: {e}")),
            }
        }
    }

    /// The plugin frame's title of every member hosted, by key: the member's name (the one typed for it, else its
    /// plugin's) over its container's slot's title, with the member's own icon.
    #[cfg(plugin_windows)]
    pub fn member_infos(&self) -> std::collections::HashMap<usize, crate::plugin_window::ChannelInfo> {
        let mut v = std::collections::HashMap::new();
        for (&slot_key, live) in &self.state.session.plugins.containers {
            let info = match fx_of(slot_key) {
                Some(_) => crate::mixer::fx_info(&self.state.session.project, slot_key),
                None => crate::app::channel_info(&self.state.session.project, slot_key),
            };
            let Some(info) = info else { continue };
            let list = key_place(slot_key).and_then(|(t, k)| members(&self.state.session, t, k)).unwrap_or_default();
            for ((id, _), key) in live.shape.iter().zip(&live.keys) {
                let Some(key) = key else { continue };
                let Some(h) = self.state.session.plugins.hosted.get(key) else { continue };
                let m = list.iter().find(|m| m.id == *id);
                let name = m.map_or(h.name.as_str(), Member::shown);
                v.insert(*key, crate::plugin_window::ChannelInfo { name: format!("{name} ({})", info.name), icon: m.and_then(|m| m.icon), ..info.clone() });
            }
        }
        v
    }

    /// Where member `key` plays, for the performance monitor: "Bus 2, slot 1, container", "Lemon Trio, container".
    pub fn member_place(&self, key: usize) -> Option<String> {
        let slot_key = self.state.session.plugins.containers.iter().find(|(_, l)| l.keys.contains(&Some(key)))?.0;
        Some(match key_place(*slot_key)? {
            (r, CHANNEL) => format!("{}, container", place_name(&self.state.session, r, CHANNEL)),
            (0, k) => format!("Master, slot {}, container", k + 1),
            (t, k) => format!("Bus {t}, slot {}, container", k + 1),
        })
    }

    /// Every tick: the containers played follow the project's container slots and channels (a wrap, an edit of the
    /// list, an undo, an opened project, a slot or channel moved). A container whose list changed is built again from
    /// it: a member still there (by its id and plugin) keeps its instance and window; a new one is an instance of its
    /// plugin started from its saved state, or left out of the chain when its plugin is not found (the list keeps it). A
    /// list whose levels or Auto-bypass switches alone changed sets them on the chain.
    pub fn sync_containers(&mut self) {
        if let Some(note) = self.host(sync_containers_in) {
            // After the hint of an opened project's Patcher slots (`open_patchers`), which it completes.
            self.state.message = Some(match self.state.message.take() {
                Some(m) if m.contains("Patcher: ") => format!("{m}. {note}"),
                _ => note,
            });
        }
        self.mirror_levels();
    }
}

/// The commands of the window's menus run with their container's track selected (as a slot window's do); a channel's
/// container's run with its row in the track's place, which is how they find it.
pub fn on_track(t: u16, items: &mut [PItem]) {
    for it in items.iter_mut() {
        if let Cmd::Mixer(_) = it.cmd {
            it.cmd = Cmd::SlotWin(t, Box::new(std::mem::replace(&mut it.cmd, Cmd::Nothing)));
        }
        on_track(t, &mut it.children);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mixer::{run, MCmd};
    use crate::app::Win;

    /// The links of a serial chain through `n` nodes of [`patcher_state`], each at `level`.
    fn chain_links(n: u32, level: f32) -> Vec<(u32, u32, f32)> {
        let (input, output) = (|k: u32| 1003 + 3 * k, |k: u32| 1004 + 3 * k);
        let mut l = vec![(if n == 0 { 1001 } else { input(0) }, 1000, level)];
        l.extend((1..n).map(|k| (input(k), output(k - 1), level)));
        if n > 0 {
            l.push((1001, output(n - 1), level));
        }
        l
    }

    /// The command of entry `label` of a menu's items.
    fn cmd_of(items: &[PItem], label: &str) -> Cmd {
        items.iter().find(|i| i.label == label).unwrap_or_else(|| panic!("no {label:?}")).cmd.clone()
    }

    /// The first leaf of `items` (and their submenus) labelled `label`.
    fn leaf(items: &[PItem], label: &str) -> Option<Cmd> {
        items.iter().find_map(|i| if i.children.is_empty() { (i.label == label).then(|| i.cmd.clone()) } else { leaf(&i.children, label) })
    }

    /// The original's Patcher state built by hand (spec: plugins/patcher/state.md §1 to §5): `nodes` as (plugin, the
    /// node's own name, its state), node k with id 1002 + 3k, its audio input 1003 + 3k and output 1004 + 3k; Audio
    /// input 1000 and Audio output 1001; then `links` as (to, from, level).
    fn patcher_state(nodes: &[(&str, &str, &[u8])], links: &[(u32, u32, f32)]) -> Vec<u8> {
        patcher_state_with_key(nodes, links, None)
    }

    fn patcher_state_with_key(
        nodes: &[(&str, &str, &[u8])], links: &[(u32, u32, f32)], key: Option<(usize, u32)>,
    ) -> Vec<u8> {
        patcher_fixture(nodes, links, key, false, &[])
    }

    fn patcher_fixture(
        nodes: &[(&str, &str, &[u8])], links: &[(u32, u32, f32)], key: Option<(usize, u32)>, instrument: bool,
        other_ports: &[(u32, &str)],
    ) -> Vec<u8> {
        let chunk = |id: u32, body: &[u8]| -> Vec<u8> { [&id.to_le_bytes()[..], &(body.len() as u64).to_le_bytes(), body].concat() };
        let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() };
        let words = |w: &[u32]| -> Vec<u8> { w.iter().flat_map(|x| x.to_le_bytes()).collect() };
        let mut b = 4u32.to_le_bytes().to_vec();
        b.extend(chunk(1000, &[0; 64]));
        for (k, &(plugin, name, state)) in nodes.iter().enumerate() {
            let id = 1002 + 3 * k as u32;
            let kind = if instrument { os_flp::patcher::INSTRUMENT_NODE } else { 2 };
            let input = if instrument { 11 } else { os_flp::patcher::AUDIO_IN };
            let mut g = chunk(5000, &words(&[kind, id, 0, 0, 1, 5, 0, 0, 0, 0]));
            g.extend(chunk(5004, &utf16(plugin)));
            g.extend(chunk(5008, &utf16(plugin)));
            g.extend(chunk(5010, &utf16(name)));
            g.extend(chunk(5005, state));
            g.extend(chunk(5009, &words(&[0, 0, id + 1, 0, input, 0, 0])));
            g.extend(chunk(5009, &words(&[0, 0, id + 2, 0, os_flp::patcher::AUDIO_OUT, 0, 0])));
            if let Some((_, port)) = key.filter(|&(i, _)| i == k) {
                g.extend(chunk(5009, &words(&[0, 2, port, 0, os_flp::patcher::SIDECHAIN_IN, 0, 0])));
            }
            g.extend(chunk(5001, &[]));
            b.extend(chunk(0, &g));
        }
        let source = if instrument { os_flp::patcher::FL_NOTES } else { os_flp::patcher::FL_AUDIO_IN };
        for (id, name) in [(1000, source), (1001, os_flp::patcher::FL_AUDIO_OUT)].into_iter().chain(other_ports.iter().copied()) {
            b.extend(chunk(0, &[chunk(1400, &words(&[id, 0, 0, 7, 2, 0, 0])), chunk(1402, &utf16(name)), chunk(1401, &[])].concat()));
        }
        for &(to, from, level) in links {
            let d = [words(&[to, 0, from, 0]), level.to_le_bytes().to_vec(), words(&[2, 0, 0])].concat();
            b.extend(chunk(0, &[chunk(1300, &d), chunk(1301, &[])].concat()));
        }
        b.extend(chunk(1001, &[]));
        b
    }

    /// A tick as the program runs it for the mixer: ids for new slots, the mixer's requests, instances following ids.
    fn tick(a: &mut App) {
        a.state.session.control.settle(a.state.session.project.get_mut());
        a.mixer_tick();
        a.follow_ids(false, true);
    }

    /// An app with Lemon Studio's effects, the limiter in slot 1 and the delay in slot 2 of track 2; the two names.
    fn two_effects() -> (App, String, String) {
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        a.reset_hosted();
        a.state.session.plugins.effects = crate::plugins::builtin_effects();
        a.state.plugdb.rebuild(&a.state.session.plugins);
        let find = |a: &App, n: &str| a.state.session.plugins.effects.iter().position(|e| e.desc.name.contains(n)).unwrap();
        let (lim, del) = (find(&a, "Limiter"), find(&a, "Delay"));
        let names = (a.state.session.plugins.effects[lim].desc.name.clone(), a.state.session.plugins.effects[del].desc.name.clone());
        crate::mixer::select(&mut a.state, 2, false);
        run(&mut a, MCmd::AddEffect(0, lim));
        run(&mut a, MCmd::AddEffect(1, del));
        tick(&mut a);
        (a, names.0, names.1)
    }

    fn names(a: &App, slot: u8) -> Vec<String> {
        members(&a.state.session, 2, slot).unwrap_or_default().into_iter().map(|m| m.name).collect()
    }

    #[cfg(all(feature = "stock-limiter", feature = "stock-delay"))]
    #[test]
    fn macro_panel_connects_two_members_preserves_audio_and_reopens() {
        use crate::{app::Action, playlist::EditTarget};
        use os_engine::HostedEffect;
        let (mut a, first, second) = two_effects();
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        for member in [1, 2] {
            set_level(&mut a.state, 2, 0, member, true, 0.0);
            set_level(&mut a.state, 2, 0, member, false, 1.0);
        }
        tick(&mut a);
        a.state.session.history.reset();
        show(&mut a.state, 2, 0);
        let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
        let click = |a: &mut App, canvas: &mut os_ui::Canvas, control| {
            a.paint(canvas, None);
            let hit = a.hits.iter().rev().find(|h| h.action == Action::Container(control)).unwrap().rect;
            a.mouse_move(hit.cx(), hit.cy());
            a.mouse_down();
            a.mouse_up();
        };
        click(&mut a, &mut canvas, CAct::Panel(Panel::Macros));
        click(&mut a, &mut canvas, CAct::AddMacro);
        let owner = container_id(&mut a.state, 2, 0).unwrap();
        let edit_menu = |a: &mut App| {
            a.container_act(CAct::MacroMenu(0));
            a.state.playlist.popup.take().unwrap().items
        };
        let mapping_item = |items: &[PItem], name: &str| {
            let connect = items.iter().find(|i| i.label == "Connect to").unwrap();
            let plugin = connect.children.iter().find(|i| i.label == name).unwrap();
            cmd_of(&plugin.children, "Dry level")
        };
        let cmd = mapping_item(&edit_menu(&mut a), &first);
        crate::playlist::run(&mut a, cmd);
        let cmd = mapping_item(&edit_menu(&mut a), &second);
        crate::playlist::run(&mut a, cmd);
        assert!(set_macro_range(&mut a.state, owner, 0, 2, target::MEMBER_DRY, "100..50").is_none());

        let knob = KnobId::Macro(2, 0, 0);
        a.paint(&mut canvas, None);
        assert!(a.hits.iter().any(|h| h.action == Action::Knob(knob)));
        crate::history::knob(&mut a.state.session, knob, false);
        a.state.set_knob(knob, 0.5);
        tick(&mut a);
        let audio = |a: &App| {
            let mut chain = a.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap();
            let mut pair = (0.0, 0.0);
            for _ in 0..12 {
                let (mut left, mut right) = ([0.25; 512], [0.5; 512]);
                chain.process_fx(48_000, &mut left, &mut right);
                pair = (left[511], right[511]);
            }
            pair
        };
        let heard = (0.09375, 0.1875);
        assert_eq!(audio(&a), heard);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Turn container macro"));
        tick(&mut a);
        assert_eq!(audio(&a), (0.0, 0.0));
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some("Turn container macro"));
        tick(&mut a);
        assert_eq!(audio(&a), heard);

        crate::playlist::start_edit(&mut a.state, EditTarget::MacroName(owner, 0), (20.0, 40.0));
        assert_eq!(a.state.playlist.edit.take().unwrap().text, "Macro 1");
        assert!(apply_macro(&mut a.state, owner, MacroEdit::Rename { id: 0, name: "Crossfade".into() }).is_none());
        tick(&mut a);
        assert_eq!(audio(&a), heard);
        let items = edit_menu(&mut a);
        let automation = cmd_of(&items, "Create automation clip");
        let macro_target = item_target(&a.state.session, 2, 0, 0).unwrap();
        assert!(matches!(&automation, Cmd::CreateAutomation(id, label, value)
            if *id == macro_target && label.ends_with("Crossfade") && *value == 0.5));
        crate::playlist::run(&mut a, automation);
        assert!(a.state.session.project.automations.iter().any(|clip| clip.targets.contains(&macro_target)));

        let path = std::env::temp_dir().join(format!("lemon-container-macro-{}.lemon", std::process::id()));
        a.save_to(path.clone());
        let saved = macros(&a.state.session, 2, 0);
        let mut reopened = App::new(None);
        reopened.state.session.plugins.effects = crate::plugins::builtin_effects();
        reopened.open(path.clone());
        tick(&mut reopened);
        assert_eq!(reopened.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(macros(&reopened.state.session, 2, 0), saved);
        assert!(reopened.state.session.plugins.containers[&fx_key(2, 0)].keys.iter().all(Option::is_some));
        assert_eq!(audio(&reopened), heard);
        let owner = container_id(&mut reopened.state, 2, 0).unwrap();
        assert!(apply_macro(&mut reopened.state, owner, MacroEdit::Delete { id: 0 }).is_none());
        tick(&mut reopened);
        assert!(reopened.state.session.project.automations.iter().all(|clip| !clip.targets.contains(&macro_target)));
        assert_eq!(audio(&reopened), (0.25, 0.5));
        assert_eq!(crate::history_ui::undo(&mut reopened.state).as_deref(), Some("Delete container macro"));
        tick(&mut reopened);
        assert!(reopened.state.session.project.automations.iter().any(|clip| clip.targets.contains(&macro_target)));
        assert_eq!(audio(&reopened), heard);
        let _ = std::fs::remove_file(path);
    }

    #[cfg(all(feature = "stock-stereo-shaper", feature = "stock-limiter"))]
    #[test]
    fn container_named_auxiliary_ports_preserve_audio_and_reopen() {
        use crate::app::Action;
        use os_engine::HostedEffect;
        use AudioEndpoint::{Input, MemberAux as Aux, Output};

        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        a.reset_hosted();
        a.state.session.plugins.effects = crate::plugins::builtin_effects();
        a.state.session.plugins.set_rate(48_000);
        let shaper = a.state.session.plugins.effect_index("Lemon Stereo Shaper").unwrap();
        let limiter = a.state.session.plugins.effect_index("Lemon Limiter").unwrap();
        crate::mixer::select(&mut a.state, 2, false);
        run(&mut a, MCmd::AddEffect(0, shaper));
        tick(&mut a);
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, false)));
        tick(&mut a);
        a.add_member(0, limiter, false);
        tick(&mut a);
        set_level(&mut a.state, 2, 0, 2, true, 0.0);
        set_level(&mut a.state, 2, 0, 2, false, 1.0);
        tick(&mut a);
        let key = member_key(&a.state.session, fx_key(2, 0), 1).unwrap();
        let left_id = a.state.session.plugins.param_infos(key).into_iter().find(|p| p.name == "Left").unwrap().id;
        assert!(a.state.session.plugins.hosted[&key].plugin.lock().unwrap().set_param(left_id, 0.5));
        let audio = |app: &App| {
            let mut chain = app.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap();
            let (mut l, mut r) = ([0.0; 512], [0.0; 512]);
            for _ in 0..12 {
                l.fill(0.3125);
                r.fill(-0.25);
                chain.process_fx(48_000, &mut l, &mut r);
            }
            (l, r)
        };
        assert_eq!(audio(&a), ([0.0; 512], [-0.25; 512]));

        let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
        let click = |app: &mut App, canvas: &mut os_ui::Canvas, action| {
            app.paint(canvas, None);
            let rect = app.hits.iter().rev().find(|h| h.action == Action::Container(action)).unwrap().rect;
            app.mouse_move(rect.cx(), rect.cy());
            app.mouse_down();
            app.mouse_up();
        };
        let choose = |app: &mut App, active: &str| {
            let items = app.state.playlist.popup.take().expect("the port chooser").items;
            let command = cmd_of(&items, active);
            assert!(crate::playlist::run(app, command).is_none());
        };
        a.state.session.history.reset();
        show(&mut a.state, 2, 0);
        click(&mut a, &mut canvas, CAct::Panel(Panel::Audio));
        click(&mut a, &mut canvas, CAct::AuxiliaryAudioPorts(1, true));
        choose(&mut a, "Difference");
        assert_eq!(a.state.container.route_from, Some(Aux(1, 0)));
        click(&mut a, &mut canvas, CAct::AudioDestination(Output));
        tick(&mut a);
        assert_eq!(audio(&a), ([0.3125; 512], [-0.25; 512]));
        assert_eq!(a.state.session.history.len(), 1);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Container audio routing"));
        tick(&mut a);
        assert_eq!(audio(&a), ([0.0; 512], [-0.25; 512]));
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some("Container audio routing"));
        tick(&mut a);

        let key_port = auxiliary_audio_ports(&a.state.session, 2, 0, 2, false)
            .first().and_then(Option::as_ref).expect("the Limiter's auxiliary input").clone();
        click(&mut a, &mut canvas, CAct::AudioSource(Input));
        click(&mut a, &mut canvas, CAct::AuxiliaryAudioPorts(2, false));
        choose(&mut a, &key_port);
        tick(&mut a);
        let routes = audio_routes(&a.state.session, 2, 0).unwrap();
        assert!(routes.contains(&AudioRoute { from: Aux(1, 0), to: Output, gain: 1.0 }));
        assert!(routes.contains(&AudioRoute { from: Input, to: Aux(2, 0), gain: 1.0 }));
        let bytes = state_in(&a.state.session.project, 2, 0).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 9);
        assert_eq!(audio(&a), ([0.3125; 512], [-0.25; 512]));

        let path = std::env::temp_dir().join(format!("lemon-container-aux-{}.lemon", std::process::id()));
        a.save_to(path.clone());
        let mut back = App::new(None);
        back.state.session.plugins.effects = crate::plugins::builtin_effects();
        back.state.session.plugins.set_rate(48_000);
        back.open(path.clone());
        tick(&mut back);
        assert_eq!(back.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(audio_routes(&back.state.session, 2, 0), Some(routes));
        assert_eq!(audio(&back), ([0.3125; 512], [-0.25; 512]));
        a.container_audio_menu(Output);
        let items = a.state.playlist.popup.take().unwrap().items;
        assert!(items.iter().any(|it| it.label.contains("Difference") && leaf(&it.children, "Disconnect").is_some()));
        let _ = std::fs::remove_file(path);
    }

    #[cfg(feature = "stock-stereo-shaper")]
    #[test]
    fn container_output_feeds_a_mixer_bus_after_undo_and_reopen() {
        use crate::app::Action;
        use AudioEndpoint::{MemberAux, OutputAux};
        use os_engine::{Engine, PlayMode, SampleLibrary};

        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-container-output-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("Source.wav");
        let samples: Vec<_> = (0..16_000).flat_map(|i| {
            let wave = (std::f32::consts::TAU * i as f32 / 96.0).sin();
            [wave * 0.25, wave * -0.125]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wav).unwrap(), RATE, &samples).unwrap();
        let mut project = crate::projects::test_project();
        project.channels[0].mixer_track = 2;
        project.channels[0].sample_path = Some(wav.to_string_lossy().into_owned());
        project.patterns[0].notes.push(os_model::Note { length: 96, ..os_model::Note::step(0, 0) });
        project.mixer[2].routes.push(3);
        project.mixer[2].send_levels.push((3, 0.0));
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(project);
        a.reset_hosted();
        a.state.session.plugins.effects = crate::plugins::builtin_effects();
        a.state.session.plugins.set_rate(RATE);
        let render = |app: &App| {
            let s = &app.state.session;
            let mut engine = Engine::new(&s.project, &mut SampleLibrary::new(None), RATE, PlayMode::Pattern(1));
            crate::effect_ports::attach_effects(&mut engine, &s.project, s.plugins.effects());
            engine.render_all(512)[8192..24_000].to_vec()
        };
        let reference = render(&a);
        let peak = reference.iter().step_by(2).fold(0.0_f32, |peak, v| peak.max(v.abs()));
        assert!(peak > 0.02, "the reference is audible, peak {peak}");
        let shaper = a.state.session.plugins.effect_index("Lemon Stereo Shaper").unwrap();
        crate::mixer::select(&mut a.state, 2, false);
        run(&mut a, MCmd::AddEffect(0, shaper));
        tick(&mut a);
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, false)));
        tick(&mut a);
        let key = member_key(&a.state.session, fx_key(2, 0), 1).unwrap();
        let left = a.state.session.plugins.param_infos(key).into_iter().find(|p| p.name == "Left").unwrap().id;
        assert!(a.state.session.plugins.hosted[&key].plugin.lock().unwrap().set_param(left, 0.5));
        let main_only = render(&a);
        for (main, input) in main_only.chunks_exact(2).zip(reference.chunks_exact(2)) {
            assert!(main[0].abs() < 1e-6 && (main[1] - input[1]).abs() < 1e-6);
        }

        let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
        let click = |app: &mut App, canvas: &mut os_ui::Canvas, control| {
            app.paint(canvas, None);
            let rect = app.hits.iter().rev().find(|h| h.action == Action::Container(control)).unwrap().rect;
            app.mouse_move(rect.cx(), rect.cy());
            app.mouse_down();
            app.mouse_up();
        };
        let choose = |app: &mut App, label: &str| {
            let popup = app.state.playlist.popup.take().unwrap();
            let command = leaf(&popup.items, label).expect("the requested Container port");
            assert!(crate::playlist::run(app, command).is_none());
        };
        show(&mut a.state, 2, 0);
        click(&mut a, &mut canvas, CAct::Panel(Panel::Audio));
        click(&mut a, &mut canvas, CAct::AuxiliaryAudioPorts(1, true));
        choose(&mut a, "Difference");
        click(&mut a, &mut canvas, CAct::ContainerAudioOutputs);
        choose(&mut a, "Auxiliary 3");
        tick(&mut a);
        assert!(audio_routes(&a.state.session, 2, 0).unwrap().contains(
            &AudioRoute { from: MemberAux(1, 0), to: OutputAux(2), gain: 1.0 }));
        assert_eq!(render(&a), main_only);
        let menu = crate::mixer::slot_menu(&a, 0, 0.0, 0.0);
        let output = menu.items.iter().find(|item| item.label == "Output (Auxiliary 3)").unwrap();
        let command = Cmd::Mixer(MCmd::SlotOutput(0, 2, Some(3)));
        assert!(output.children.iter().any(|item| item.cmd == command && item.enabled));
        assert!(crate::playlist::run(&mut a, command).is_none());
        tick(&mut a);
        let assert_restored = |app: &App| {
            let got = render(app);
            assert!(got.iter().zip(&reference).all(|(actual, original)| (actual - original).abs() < 1e-6));
        };
        assert_restored(&a);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Effect output"));
        tick(&mut a);
        assert_eq!(render(&a), main_only);
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some("Effect output"));
        tick(&mut a);
        assert_restored(&a);

        let path = dir.join("Auxiliary Container.lemon");
        a.save_to(path.clone());
        let mut back = App::new(None);
        back.state.session.plugins.effects = crate::plugins::builtin_effects();
        back.state.session.plugins.set_rate(RATE);
        back.open(path.clone());
        tick(&mut back);
        assert_eq!(back.state.session.path.as_deref(), Some(path.as_path()));
        let bytes = state_in(&back.state.session.project, 2, 0).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 10);
        assert_eq!(crate::effect_ports::slot_output(&back.state.session.project, 2, 0, 2), Some(3));
        assert_restored(&back);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn effect_container_inputs_follow_independent_mixer_cables() {
        use crate::{app::Action, control::command::Command};
        use AudioEndpoint::{InputAux, Output};
        use os_engine::{Engine, PlayMode, SampleLibrary};

        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-container-input-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut project = crate::projects::test_project();
        let inputs = [[0.125, 0.125], [0.0625, -0.125], [0.25, 0.0625]];
        for (i, sample) in inputs.into_iter().enumerate() {
            let wav = dir.join(format!("Input {i}.wav"));
            let samples = sample.repeat(16_000);
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wav).unwrap(), RATE, &samples).unwrap();
            project.channels[i].sample_path = Some(wav.to_string_lossy().into_owned());
            project.patterns[0].notes.push(os_model::Note { length: 96, ..os_model::Note::step(i as u16, 0) });
        }
        for m in &mut project.mixer[2..4] {
            m.routes = vec![1];
            m.send_levels = vec![(1, 0.0)];
        }
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(project);
        a.reset_hosted();
        a.state.session.plugins.set_rate(RATE);
        let render = |app: &App| {
            let s = &app.state.session;
            let mut engine = Engine::new(&s.project, &mut SampleLibrary::new(None), RATE, PlayMode::Pattern(1));
            crate::effect_ports::attach_effects(&mut engine, &s.project, s.plugins.effects());
            let out = engine.render_all(512);
            [out[12_000], out[12_001]]
        };
        let reference = render(&a);
        assert!(reference.iter().all(|v| *v > 0.02), "the main input is audible at {reference:?}");
        crate::mixer::select(&mut a.state, 1, false);
        run(&mut a, MCmd::AddContainer(0));
        tick(&mut a);
        show(&mut a.state, 1, 0);
        let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
        let click = |app: &mut App, canvas: &mut os_ui::Canvas, control| {
            app.paint(canvas, None);
            let hit = app.hits.iter().rev().find(|h| h.action == Action::Container(control)).unwrap().rect;
            app.mouse_move(hit.cx(), hit.cy());
            app.mouse_down();
            app.mouse_up();
        };
        click(&mut a, &mut canvas, CAct::Panel(Panel::Audio));
        for name in ["Auxiliary 1", "Auxiliary 3"] {
            click(&mut a, &mut canvas, CAct::ContainerAudioInputs);
            let popup = a.state.playlist.popup.take().unwrap();
            assert!(crate::playlist::run(&mut a, leaf(&popup.items, name).unwrap()).is_none());
            click(&mut a, &mut canvas, CAct::AudioDestination(Output));
        }
        tick(&mut a);
        let routes = audio_routes(&a.state.session, 1, 0).unwrap();
        assert!(routes.iter().any(|r| r.from == InputAux(0) && r.to == Output));
        assert!(routes.iter().any(|r| r.from == InputAux(2) && r.to == Output));
        assert_eq!(render(&a), reference, "unassigned explicit inputs are silent");

        let menu = crate::mixer::slot_menu(&a, 0, 0.0, 0.0);
        let choose = |menu: &Popup, title, command: Cmd| {
            let input = menu.items.iter().find(|item| item.label == title).unwrap();
            input.children.iter().find(|item| item.enabled && item.cmd == command).unwrap().cmd.clone()
        };
        let key = choose(&menu, "Sidechain input", Cmd::Mixer(MCmd::SlotSidechain(0, 1)));
        let room = choose(&menu, "Input (Auxiliary 3)", Cmd::Mixer(MCmd::SlotAuxInput(0, 3, 2)));
        assert!(crate::playlist::run(&mut a, key).is_none());
        tick(&mut a);
        let keyed = render(&a);
        assert!((keyed[0] - reference[0] * 1.5).abs() < 1e-6 && keyed[1].abs() < 1e-6);
        assert!(crate::playlist::run(&mut a, room).is_none());
        tick(&mut a);
        let expected = render(&a);
        assert!((expected[0] - reference[0] * 3.5).abs() < 1e-6 && (expected[1] - reference[1] * 0.5).abs() < 1e-6);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Effect input"));
        tick(&mut a);
        assert_eq!(render(&a), keyed);
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some("Effect input"));
        tick(&mut a);

        let track = a.state.session.project.mixer[2].id.0;
        let moved = Command::MoveTrack { track, to: 4 };
        crate::control_ui::command(&mut a.state, moved.name(), None, vec![moved]).unwrap();
        tick(&mut a);
        let ports = |app: &App| crate::effect_ports::slot_input_ports(&app.state.session.project, 1, 0);
        assert_eq!(ports(&a), (0, 2, vec![0, 1]));
        assert_eq!(render(&a), expected);
        let path = dir.join("Separate inputs.lemon");
        a.save_to(path.clone());
        let mut back = App::new(None);
        back.state.session.plugins.set_rate(RATE);
        back.open(path.clone());
        tick(&mut back);
        assert_eq!(back.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(audio_routes(&back.state.session, 1, 0), Some(routes));
        assert_eq!(ports(&back), ports(&a));
        assert_eq!(render(&back), expected);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn container_audio_ports_edit_route_gain_play_save_and_undo() {
        use crate::app::Action;
        use AudioEndpoint::{Input, Member as Port, Output};
        use os_engine::HostedEffect;

        let (mut a, _, second) = two_effects();
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        a.state.session.history.reset();
        show(&mut a.state, 2, 0);
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        let click = |app: &mut App, canvas: &mut os_ui::Canvas, control| {
            app.paint(canvas, None);
            let rect = app.hits.iter().rev().find(|h| h.action == Action::Container(control)).unwrap().rect;
            app.mouse_move(rect.cx(), rect.cy());
            app.mouse_down();
            app.mouse_up();
        };
        click(&mut a, &mut canvas, CAct::Panel(Panel::Audio));
        let before = a.state.session.plugins.containers[&fx_key(2, 0)].keys.clone();
        a.paint(&mut canvas, None);
        let hit = |a: &App, control| a.hits.iter().rev().find(|h| h.action == Action::Container(control)).unwrap().rect;
        let src = hit(&a, CAct::AudioSource(Input));
        let dst = hit(&a, CAct::AudioDestination(Output));
        a.mouse_move(src.cx(), src.cy());
        a.mouse_down();
        a.mouse_move(dst.cx(), dst.cy());
        a.mouse_up();
        tick(&mut a);
        assert_eq!(a.state.session.history.newest_done(), Some("Container audio routing"));
        assert_eq!(a.state.session.plugins.containers[&fx_key(2, 0)].keys, before);
        assert!(a.container_right(&Action::Container(CAct::AudioDestination(Output))));
        let incoming = a.state.playlist.popup.take().unwrap().items;
        let tail = incoming.iter().find(|i| i.label.starts_with(&second)).unwrap();
        crate::playlist::run(&mut a, cmd_of(&tail.children, "Disconnect"));
        let direct = incoming.iter().find(|i| i.label.starts_with("Input")).unwrap();
        let change = leaf(&direct.children, "25%").unwrap();
        crate::playlist::run(&mut a, change);
        tick(&mut a);

        let audio = |app: &App| {
            let mut left = [0.75; 32];
            let mut right = [0.5; 32];
            let live = &app.state.session.plugins.containers[&fx_key(2, 0)];
            live.fx.lock().unwrap().process_fx(48000, &mut left, &mut right);
            (left, right)
        };
        let expected = ([0.1875; 32], [0.125; 32]);
        assert_eq!(audio(&a), expected);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Container audio routing"));
        tick(&mut a);
        assert_eq!(audio(&a), ([0.75; 32], [0.5; 32]));
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some("Container audio routing"));
        tick(&mut a);
        assert_eq!(audio(&a), expected);

        let path = std::env::temp_dir().join(format!("lemon-routed-container-{}.lemon", std::process::id()));
        a.save_to(path.clone());
        let mut reopened = App::new(None);
        reopened.open(path.clone());
        tick(&mut reopened);
        assert_eq!(reopened.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(audio_routes(&reopened.state.session, 2, 0), audio_routes(&a.state.session, 2, 0));
        assert_eq!(audio(&reopened), expected);
        let _ = std::fs::remove_file(path);

        // Node 1 already feeds node 2. Connecting back would be feedback and must not change the undo history.
        let id = container_id(&mut a.state, 2, 0).unwrap();
        let done = a.state.session.history.done;
        assert!(edit_audio_route(&mut a.state, id, Port(2), Port(1), Some(100)).unwrap().contains("feedback"));
        assert_eq!(a.state.session.history.done, done);
        assert_eq!(audio(&a), expected);
    }

    /// The container's list: moving a member keeps its instance; removing one drops it; Add effect ▸ adds the effect
    /// at the end from its defaults; each is one undo step, and an undo of a removal brings the member back with the
    /// state its instance had.
    #[test]
    fn edit_the_containers_list() {
        let (mut a, first, second) = two_effects();
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        let keys = |a: &App| a.state.session.plugins.containers[&fx_key(2, 0)].keys.clone();
        let before = keys(&a);
        assert_eq!(label(1, &members(&a.state.session, 2, 0).unwrap()[1]), format!("2. {second} (wet 100%, dry 0%)"));
        let ops = &menu_of(&mut a, 1);
        assert_eq!(ops.iter().map(|i| i.label.as_ref()).collect::<Vec<_>>(), ["Open editor", "Wet: 100%", "Dry: 0%", "Move up", "Move down", "Remove"]);
        assert!(ops[3].enabled && !ops[4].enabled, "the last one moves up only");
        // Move up.
        crate::playlist::run(&mut a, ops[3].cmd.clone());
        tick(&mut a);
        assert_eq!(names(&a, 0), [second.clone(), first.clone()]);
        assert_eq!(keys(&a), vec![before[1], before[0]], "the instances are kept");
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(MOVE));
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some(MOVE));
        tick(&mut a);
        assert_eq!(keys(&a), vec![before[1], before[0]], "and kept through an undo and a redo");
        // A member's state, as its window would leave it, then Remove.
        let k = before[1].unwrap();
        let state = a.state.session.plugins.hosted[&k].plugin.lock().unwrap().save_state().unwrap();
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Member(0, 0, Op::Remove)));
        tick(&mut a);
        assert_eq!(names(&a, 0), [first.clone()]);
        assert!(!a.state.session.plugins.hosted.contains_key(&k), "its instance goes");
        assert_eq!(a.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap().members.len(), 1);
        crate::history_ui::undo(&mut a.state);
        tick(&mut a);
        assert_eq!(names(&a, 0), [second.clone(), first.clone()]);
        assert_eq!(members(&a.state.session, 2, 0).unwrap()[0].state, state);
        // Add effect: the plugin palette of an empty slot, adding at the end.
        a.container_act(CAct::Add);
        let lim = crate::plugin_palette::cmd_of(&a.state, &first).expect("the limiter in the palette");
        assert!(matches!(&lim, Cmd::SlotWin(2, c) if matches!(**c, Cmd::Mixer(MCmd::MemberAdd(0, _)))));
        crate::playlist::run(&mut a, lim);
        tick(&mut a);
        assert_eq!(names(&a, 0), [second, first.clone(), first]);
        assert_eq!(members(&a.state.session, 2, 0).unwrap()[2].id, 3);
        // The smallest free id: a removed member's comes back to the next one added.
        let with = |ids: &[u32]| -> Vec<Member> { ids.iter().map(|&id| Member { id, ..members(&a.state.session, 2, 0).unwrap()[0].clone() }).collect() };
        assert_eq!(free_id(&with(&[2, 3])), Some(1));
        assert_eq!(free_id(&with(&[1, 2, 4])), Some(3));
        assert_eq!(free_id(&with(&(1..=MEMBER_IDS).collect::<Vec<_>>())), None, "at most 15");
        assert_eq!(a.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap().members.len(), 3);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(ADD));
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some(ADD));
        tick(&mut a);
        // A save stores the members' states.
        let mut proj = a.state.session.project.clone();
        crate::project_plugins::store_hosted(&mut proj, &a.state.session.plugins);
        let saved = proj.mixer.iter().find(|m| m.index == 2).unwrap().slots[0].as_ref().map(|p| decode(&p.state).unwrap()).unwrap();
        assert!(saved.iter().all(|m| !m.state.is_empty()));
        // Every member window has a title.
        #[cfg(plugin_windows)]
        assert_eq!(a.member_infos().len(), 3);
    }

    /// The container window's menu of member `i`, the window showing the container in slot 1 of track 2.
    fn menu_of(a: &mut App, i: usize) -> Vec<PItem> {
        show(&mut a.state, 2, 0);
        a.container_act(CAct::Menu(i));
        a.state.playlist.popup.take().expect("the member's menu").items
    }

    /// The effects inside a container automate and link as a slot's effect does (spec: plugins/patcher/README.md §4.2):
    /// a member's parameter is a parameter of the container's slot naming the member and the index; the browser lists
    /// the member with its parameters, whose menu makes a clip on that target, links it by place and id and enters its
    /// value; the clip keeps naming the member when it moves; a controller drives it. Its levels have the parameter
    /// menu too, their clip named as the value box names them; a controller on one is one undo step while it moves.
    #[test]
    fn members_automate_and_link() {
        use crate::remote::{Link, RCmd};
        use crate::typein::Target as T;
        use crate::views::browser::{rows, Item};
        let (mut a, _, second) = two_effects();
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        a.params_tick();
        let key = a.state.session.plugins.containers[&fx_key(2, 0)].keys[1].unwrap();
        assert_eq!(a.state.session.plugin_members.get(&key), Some(&(2, 0, 2)));
        let tgt = target::slot_param(2, 0, target::member_item(2, 0).unwrap());
        assert_eq!(crate::params::target_of(&a.state.session, key, 0), Some(tgt));
        assert_eq!(crate::params::key_of(&a.state.session, target::decode(tgt)), Some((key, 0)));
        assert_eq!(crate::params::target_of(&a.state.session, key, usize::from(MEMBER_WET)), None, "past the parameters' room");
        let pname = crate::params_ui::param_name(&a.state, key, 0).unwrap();

        // Show all parameters: the member's node under Effects, after its container.
        assert_eq!(a.browse_params(key), None);
        let node = format!("1:Current project/Effects/{second} in {}", crate::params::effect_label(&a.state.session, 2, 0).unwrap());
        assert_eq!(a.state.browser_sel.as_deref(), Some(node.as_str()));
        let row = rows(&a.state).iter().position(|r| r.item == Item::Param(key, 0)).expect("the parameter row");
        assert!(a.params_browser_right(row, 0.0, 0.0));
        let menu = a.state.playlist.popup.take().unwrap();
        let Cmd::CreateAutomation(t, name, _) = cmd_of(&menu.items, "Create automation clip") else { panic!() };
        assert_eq!(t, tgt);
        assert_eq!(name, format!("{second} in {} - {} - {pname}", crate::plugins::slot_label(&crate::mixer::slot_name(&a.state.session, 2, 0).unwrap()), crate::mixer::name(&a.state.session, 2)));
        let link = T::MemberParam(2, 0, 2, 0);
        assert_eq!(cmd_of(&menu.items, "MIDI learn..."), Cmd::Remote(RCmd::Link(link)));
        assert_eq!(cmd_of(&menu.items, "Enter value..."), Cmd::TypeIn(link));
        assert_eq!(crate::typein_ui::get(&a.state, link), crate::params_ui::param_value(&a.state, key, 0));
        crate::playlist::run(&mut a, Cmd::CreateAutomation(t, name.clone(), 0.5));
        assert_eq!(crate::params::driving_clip(&a.state.session, tgt), Some(a.state.session.project.channels.last().unwrap().index));
        assert_eq!(crate::init_ui::name(&a.state, tgt), name, "the clip's name, from its target");
        // Moved to the front of the list: the same member, the same target.
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Member(0, 1, Op::Up)));
        tick(&mut a);
        assert_eq!(a.state.session.plugins.containers[&fx_key(2, 0)].keys[0], Some(key));
        assert_eq!(crate::params::key_of(&a.state.session, target::decode(tgt)), Some((key, 0)));
        assert_eq!(crate::params::target_of(&a.state.session, key, 0), Some(tgt));

        // A controller on the parameter, kept by place and id.
        crate::remote::set_links(&crate::settings_file::store(), &[]);
        crate::remote::add(&crate::settings_file::store(), Link::new(0, 20, link), true);
        assert_eq!(crate::remote::links(&crate::settings_file::store()).iter().map(|l| l.target).collect::<Vec<_>>(), [link]);
        assert!(a.remote_cc("Test", 0, 20, 127));
        a.state.session.plugins.hosted[&key].plugin.lock().unwrap().idle();
        assert!((crate::params_ui::param_value(&a.state, key, 0).unwrap() - 1.0).abs() < 1e-6);
        assert!(crate::remote_ui::label(&a.state, &crate::remote::links(&crate::settings_file::store())[0]).starts_with(&format!("{second} in ")));

        // The levels: the parameter menu, a clip named as the value box names them, a controller.
        let ops = menu_of(&mut a, 0);
        let wet = &ops[1];
        assert_eq!(wet.label, "Wet: 100%");
        let level = level_target(&a.state.session, 2, 0, 2, true).unwrap();
        let caption = level_name(&a.state.session, 2, 0, 2, true);
        assert_eq!(cmd_of(&wet.children, "Create automation clip"), Cmd::CreateAutomation(level, caption.clone(), 1.0));
        assert_eq!(cmd_of(&wet.children, "MIDI learn..."), Cmd::Remote(RCmd::Link(T::Member(2, 0, 2, true))));
        assert_eq!(crate::init_ui::name(&a.state, level), caption);
        assert_eq!(level_of(&a.state.session, target::decode(level)), Some((2, 0, 2, true)));
        assert_eq!(crate::params::key_of(&a.state.session, target::decode(level)), None, "not a parameter of the effect");
        crate::remote::add(&crate::settings_file::store(), Link::new(0, 21, T::Member(2, 0, 2, false)), true);
        a.state.session.history.reset();
        assert!(a.remote_cc("Test", 0, 21, 64));
        assert!(a.remote_cc("Test", 0, 21, 127));
        assert_eq!(members(&a.state.session, 2, 0).unwrap()[0].dry, 1.0);
        assert_eq!(a.state.session.history.len(), 1, "one step while it moves");
        crate::remote::set_links(&crate::settings_file::store(), &[]);
    }

    /// The container's window (spec plugins/patcher/README.md §4.3): opening the slot shows it; each member has wet and
    /// dry knobs, a drag on one is one undo step on the list's level and the chain follows; a level the chain plays
    /// (automation) turns its knob without touching the list; a right click on a knob gives Reset and its level's
    /// parameter menu, on a name the member's menu; the window closes when its container goes. Painted, its controls
    /// are there.
    #[test]
    fn the_containers_window() {
        use crate::app::Action;
        use crate::typein::Target as T;
        let (mut a, _, second) = two_effects();
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        crate::mixer::select(&mut a.state, 1, false);
        a.open_fx(2, 0);
        assert!(a.state.shown(Win::Container) && a.state.container.at == (2, 0));
        assert_eq!(member_count(&a.state.session, 2, 0), Some(2));
        tick(&mut a);
        assert_eq!(a.state.container.live.get(&2), Some(&(1.0, 0.0)), "the chain's levels");
        let (wet, dry) = (KnobId::Member(2, 0, 2, true), KnobId::Member(2, 0, 2, false));
        assert_eq!(a.state.knob_text(wet), format!("{second} wet: 100%"));
        assert_eq!((wet.target(), dry.default_value()), (T::Member(2, 0, 2, true), 0.0));

        // A drag: the list's level, one step; the chain plays it.
        a.state.session.history.reset();
        a.mouse = (500.0, 500.0);
        a.act(Action::Knob(wet));
        a.mouse_move(500.0, 600.0);
        a.mouse_move(500.0, 756.0);
        a.mouse_up();
        tick(&mut a);
        let want = 1.0 - 256.0 / 1024.0;
        assert!((members(&a.state.session, 2, 0).unwrap()[1].wet - want).abs() < 1e-5);
        assert_eq!(a.state.session.history.len(), 1, "one step for the drag");
        assert!((a.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap().members[1].wet - want).abs() < 1e-5);
        assert!((a.state.knob(wet) - want).abs() < 1e-5);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(LEVEL));
        tick(&mut a);
        assert_eq!(members(&a.state.session, 2, 0).unwrap()[1].wet, 1.0);
        assert_eq!(a.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap().members[1].wet, 1.0);

        // A level the chain plays (as automation sets it) turns the knob; the list keeps its own.
        a.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap().set_levels(1, 0.3, 0.7);
        tick(&mut a);
        assert!((a.state.knob(wet) - 0.3).abs() < 1e-6 && (a.state.knob(dry) - 0.7).abs() < 1e-6);
        assert_eq!(members(&a.state.session, 2, 0).unwrap()[1].wet, 1.0);

        // Right clicks: a knob's menu, a name's menu.
        assert!(a.container_right(&Action::Knob(dry)));
        let menu = a.state.playlist.popup.take().unwrap().items;
        assert_eq!(menu[0].label, "Reset");
        assert_eq!(cmd_of(&menu, "Enter value..."), Cmd::TypeIn(T::Member(2, 0, 2, false)));
        assert_eq!(cmd_of(&menu, "Create automation clip"), Cmd::CreateAutomation(level_target(&a.state.session, 2, 0, 2, false).unwrap(), level_name(&a.state.session, 2, 0, 2, false), 0.0));
        a.state.set_knob(dry, 0.4);
        a.state.session.history.reset();
        crate::playlist::run(&mut a, menu[0].cmd.clone());
        assert_eq!(members(&a.state.session, 2, 0).unwrap()[1].dry, 0.0, "Reset: back to dry 0");
        assert_eq!(a.state.session.history.newest_done(), Some(LEVEL));
        assert!(a.container_right(&Action::Container(CAct::Open(0))));
        let ops = a.state.playlist.popup.take().unwrap().items;
        assert_eq!(ops.iter().map(|i| i.label.as_ref()).collect::<Vec<_>>(), ["Open editor", "Wet: 100%", "Dry: 0%", "Move up", "Move down", "Remove"]);
        assert_eq!(ops[4].cmd, Cmd::SlotWin(2, Box::new(Cmd::Mixer(MCmd::Member(0, 0, Op::Down)))), "on the container's track");

        // Painted: the knobs, the menu buttons and Add effect are in the window.
        if let Ok(mut c) = os_ui::Canvas::new(1920, 1080, 1.0) {
            a.state.raise(Win::Container);
            a.paint(&mut c, None);
            let win = crate::views::container::rect(&a.state);
            for act in [Action::Knob(wet), Action::Knob(dry), Action::Container(CAct::Menu(1)), Action::Container(CAct::Open(0)), Action::Container(CAct::Add)] {
                let r = a.hits.iter().rev().find(|h| h.action == act).unwrap_or_else(|| panic!("no hit for {act:?}")).rect;
                assert!(win.contains(r.cx(), r.cy()), "{act:?} in the window");
            }
        }

        // The container gone, the window goes.
        crate::playlist::run(&mut a, Cmd::SlotWin(2, Box::new(Cmd::Mixer(MCmd::SlotDelete(0)))));
        tick(&mut a);
        assert!(!a.state.shown(Win::Container));
    }

    /// An app with Lemon Studio's instruments and effects, rack row 0 played by Lemon Trio; its ticks.
    fn trio_channel() -> App {
        let mut a = App::new(None);
        a.state.session.plugins = crate::plugins::Plugins::default();
        a.state.session.plugins.available = crate::plugins::builtin();
        a.state.session.plugins.effects = crate::plugins::builtin_effects();
        a.state.session.plugins.set_rate(48000);
        a.state.plugdb.rebuild(&a.state.session.plugins);
        a.plugin_tick();
        a.plugin_tick();
        let trio = a.state.session.plugins.index_of(crate::osc3::LEMON_TRIO).unwrap();
        crate::plugin_menu::replace_generator(&mut a, trio, 0);
        ticks(&mut a);
        a
    }

    fn ticks(a: &mut App) {
        (0..3).for_each(|_| a.plugin_tick());
    }

    #[test]
    fn instrument_container_output_follows_its_mixer_track_and_stays_portable() {
        use crate::{app::Action, control::command::Command};
        use AudioEndpoint::{Member, OutputAux};
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_session::container_preset::{self, Kind};

        let mut a = trio_channel();
        a.wrap_channel(0);
        ticks(&mut a);
        let channel = a.state.session.project.channels[0].index;
        a.state.session.project.get_mut().patterns[0].notes.push(
            os_model::Note { length: 96, ..os_model::Note::step(channel, 0) },
        );
        let source = usize::from(a.state.session.project.channels[0].mixer_track);
        assert!(source < 3);
        let measure = |app: &App| {
            let s = &app.state.session;
            let mut engine = Engine::new(&s.project, &mut SampleLibrary::new(None), 48_000, PlayMode::Pattern(1));
            for (row, plugin) in s.plugins.instruments() {
                plugin.lock().unwrap().reset();
                engine.set_instrument(row, plugin);
            }
            crate::effect_ports::attach_outputs(&mut engine, &s.project);
            let mut audio = [0.0; 1024];
            for _ in 0..20 {
                engine.process(&mut audio);
            }
            let mut peaks = Vec::new();
            engine.take_track_peaks(&mut peaks);
            peaks
        };

        show(&mut a.state, 0, CHANNEL);
        let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
        let click = |app: &mut App, canvas: &mut os_ui::Canvas, control| {
            app.paint(canvas, None);
            let hit = app.hits.iter().rev().find(|h| h.action == Action::Container(control)).unwrap().rect;
            app.mouse_move(hit.cx(), hit.cy());
            app.mouse_down();
            app.mouse_up();
        };
        click(&mut a, &mut canvas, CAct::Panel(Panel::Audio));
        click(&mut a, &mut canvas, CAct::AudioSource(Member(1)));
        click(&mut a, &mut canvas, CAct::ContainerAudioOutputs);
        let popup = a.state.playlist.popup.take().unwrap();
        assert!(crate::playlist::run(&mut a, leaf(&popup.items, "Auxiliary 2").unwrap()).is_none());
        ticks(&mut a);
        let dry = measure(&a);
        assert!(dry[source][0] > 0.05 && dry[3] == [0.0; 2]);

        click(&mut a, &mut canvas, CAct::ChannelOutputTracks);
        let track = a.state.session.project.mixer[3].id.0;
        let owner = place_id(&a.state.session, 0, CHANNEL).unwrap().0;
        let command = Cmd::Mixer(MCmd::ContainerOutputTrack(owner, 1, Some(track)));
        let popup = a.state.playlist.popup.take().unwrap();
        let output = popup.items.iter().find(|item| item.label == "Auxiliary 2").unwrap();
        assert!(output.children.iter().any(|item| item.cmd == command && item.enabled));
        assert!(crate::playlist::run(&mut a, command).is_none());
        ticks(&mut a);
        let peaks = measure(&a);
        assert_eq!(peaks[3], peaks[source]);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Container output track"));
        ticks(&mut a);
        assert_eq!(measure(&a)[3], [0.0; 2]);
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some("Container output track"));
        ticks(&mut a);

        let moved = Command::MoveTrack { track, to: 5 };
        crate::control_ui::command(&mut a.state, moved.name(), None, vec![moved]).unwrap();
        ticks(&mut a);
        let peaks = measure(&a);
        assert_eq!(peaks[3], [0.0; 2]);
        assert_eq!(peaks[5], peaks[source]);

        let dir = std::env::temp_dir().join(format!("lemon-container-channel-output-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Named outputs.lemon");
        a.save_to(path.clone());
        let mut back = App::new(None);
        back.state.session.plugins.available = crate::plugins::builtin();
        back.state.session.plugins.effects = crate::plugins::builtin_effects();
        back.state.session.plugins.set_rate(48_000);
        back.open(path.clone());
        ticks(&mut back);
        assert_eq!(back.state.session.path.as_deref(), Some(path.as_path()));
        let outs = channel_output_ports(&back.state.session, 0);
        assert_eq!(outs.len(), 1);
        assert_eq!((outs[0].bus, outs[0].track), (1, Some(track)));
        let restored = measure(&back);
        assert_eq!(restored[3], [0.0; 2]);
        assert!(restored[5][0] > 0.05);
        assert_eq!(restored[5], restored[source]);

        let preset = dir.join("Shared.patch");
        let state = snapshot_state(&back.state.session, 0, CHANNEL).unwrap();
        container_preset::save(&preset, Kind::Rack, &state).unwrap();
        let contents = container_preset::read(&preset, Kind::Rack).unwrap();
        let copy = Command::InsertContainerPreset {
            target: container_preset::Target::Rack, name: "Shared patch".into(), state: contents,
        };
        crate::control_ui::command(&mut back.state, copy.name(), None, vec![copy]).unwrap();
        let ports = channel_output_ports(&back.state.session, (back.state.session.project.channels.len() - 1) as u16);
        assert_eq!(ports.len(), 1);
        assert_eq!((ports[0].bus, ports[0].connected, ports[0].track), (1, true, None));
        assert!(audio_routes(&back.state.session, 0, CHANNEL).unwrap().iter().any(|r| r.to == OutputAux(1)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn route_channel_container_notes_through_the_window_and_reopen() {
        use crate::app::Action;
        use os_engine::Instrument;

        let mut a = trio_channel();
        a.wrap_channel(0);
        ticks(&mut a);
        a.state.selected_mixer = 0;
        let trio = a.state.session.plugins.index_of(crate::osc3::LEMON_TRIO).unwrap();
        a.add_member(CHANNEL, trio, true);
        ticks(&mut a);
        let routed = [
            AudioRoute { from: AudioEndpoint::Member(1), to: AudioEndpoint::Output, gain: 1.0 },
            AudioRoute { from: AudioEndpoint::Member(2), to: AudioEndpoint::Output, gain: 1.0 },
        ];
        set_audio_routes(&mut a.state.session, 0, CHANNEL, Some(&routed)).unwrap();
        ticks(&mut a);
        let chain = a.state.session.plugins.containers[&0].fx.clone();
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        let click = |a: &mut App, canvas: &mut os_ui::Canvas, action| {
            a.paint(canvas, None);
            let r = a.hits.iter().rev().find(|h| h.action == Action::Container(action)).unwrap().rect;
            a.mouse_move(r.cx(), r.cy());
            a.mouse_down();
            a.mouse_up();
            ticks(a);
        };
        let peak = |a: &App| {
            let mut c = a.state.session.plugins.containers[&0].fx.lock().unwrap();
            Instrument::reset(&mut *c);
            c.note_on(0, 69, 0.8);
            let (mut l, mut r) = ([0.0; 512], [0.0; 512]);
            let mut peak = 0.0f32;
            for _ in 0..4 {
                Instrument::process(&mut *c, 48_000, &mut l, &mut r);
                peak = l.iter().chain(&r).fold(peak, |p, v| p.max(v.abs()));
            }
            Instrument::reset(&mut *c);
            peak
        };

        a.state.session.history.reset();
        show(&mut a.state, 0, CHANNEL);
        click(&mut a, &mut canvas, CAct::Panel(Panel::Notes));
        click(&mut a, &mut canvas, CAct::ToggleNoteInput(1));
        assert_eq!(note_inputs(&a.state.session, 0), Some(vec![2]));
        assert!(Arc::ptr_eq(&chain, &a.state.session.plugins.containers[&0].fx));
        assert!(peak(&a) > 0.01);
        click(&mut a, &mut canvas, CAct::ToggleNoteInput(2));
        assert_eq!(note_inputs(&a.state.session, 0), Some(Vec::new()));
        assert_eq!(peak(&a), 0.0);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Container note inputs"));
        ticks(&mut a);
        assert_eq!(note_inputs(&a.state.session, 0), Some(vec![2]));
        assert_eq!(audio_routes(&a.state.session, 0, CHANNEL), Some(routed.to_vec()));
        assert!(peak(&a) > 0.01);

        let d = std::env::temp_dir().join(format!("lemon-container-notes-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("Note inputs.lemon");
        a.save_to(path.clone());
        let mut back = App::new(None);
        back.state.session.plugins.available = crate::plugins::builtin();
        back.open(path);
        ticks(&mut back);
        assert_eq!(note_inputs(&back.state.session, 0), Some(vec![2]));
        assert_eq!(audio_routes(&back.state.session, 0, CHANNEL), Some(routed.to_vec()));
        assert!(peak(&back) > 0.01);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[cfg(feature = "stock-trio")]
    #[test]
    #[ignore = "requires the installed NIH MIDI Inverter in each enabled format"]
    fn route_generated_notes_to_a_synth_and_restore_the_playing_patch() {
        use crate::{app::Action, playlist::Mark};
        use os_engine::{Instrument, NoteLevels};
        use os_host::Format;
        use os_session::plugin_db::{Cache, FileScan, Status};

        let files = std::path::PathBuf::from(std::env::var_os("OS_MIDI_INVERTER_FIXTURES").expect("set OS_MIDI_INVERTER_FIXTURES"));
        let d = std::env::temp_dir().join(format!("lemon-routed-notes-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for format in [Format::Clap, #[cfg(feature = "vst3")] Format::Vst3] {
            let fixture = files.join(format!("MIDI Inverter.{}", format.as_str()));
            let scan = os_session::plugin_scan::scan_here(&fixture, format);
            assert_eq!(scan.status, Status::Ok, "{}", scan.error);
            let uid = format!("{}:{}", format.as_str(), scan.plugins[0].id);
            let cache = Cache { version: 1, files: vec![FileScan {
                path: fixture.to_string_lossy().into_owned(), format: format.as_str().into(), size: 0, modified: 0,
                status: scan.status, error: scan.error, plugins: scan.plugins,
            }] };

            let mut a = trio_channel();
            a.state.session.plugins.merge(&cache);
            a.wrap_channel(0);
            ticks(&mut a);
            a.state.selected_mixer = 0;
            let source = a.state.session.plugins.index_of_uid(&uid).expect("available note processor");
            a.add_member(CHANNEL, source, true);
            ticks(&mut a);
            assert!(sends_notes(&a.state.session, 0, 2));
            assert!(audio_routes(&a.state.session, 0, CHANNEL).is_none());

            let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
            let click = |app: &mut App, canvas: &mut os_ui::Canvas, action| {
                app.paint(canvas, None);
                let hit = app.hits.iter().rev().find(|h| h.action == Action::Container(action)).unwrap().rect;
                app.mouse_move(hit.cx(), hit.cy());
                app.mouse_down();
                app.mouse_up();
                ticks(app);
            };
            show(&mut a.state, 0, CHANNEL);
            click(&mut a, &mut canvas, CAct::Panel(Panel::Notes));
            click(&mut a, &mut canvas, CAct::ToggleNoteInput(1));
            assert_eq!(note_inputs(&a.state.session, 0), Some(vec![2]));
            let peak = |app: &App, row: usize| {
                let mut chain = app.state.session.plugins.containers[&row].fx.lock().unwrap();
                chain.reset();
                chain.scheduled_note_start(11, 60, 0.25, 0.0, NoteLevels::default(), 7);
                let (mut l, mut r) = ([0.0; 512], [0.0; 512]);
                chain.process(48_000, &mut l, &mut r);
                assert!(l[..11].iter().chain(&r[..11]).all(|&v| v == 0.0));
                let mut peak = l.iter().chain(&r).fold(0.0f32, |p, v| p.max(v.abs()));
                for _ in 0..3 {
                    chain.process(48_000, &mut l, &mut r);
                    peak = l.iter().chain(&r).fold(peak, |p, v| p.max(v.abs()));
                }
                chain.reset();
                peak
            };
            assert_eq!(peak(&a, 0), 0.0);
            a.state.session.history.reset();
            let toggle = |app: &mut App, canvas: &mut os_ui::Canvas, was_connected| {
                click(app, canvas, CAct::NoteRouteMenu(2));
                let popup = app.state.playlist.popup.take().expect("the note output menu");
                let item = popup.items.iter().find(|it| it.label == crate::osc3::LEMON_TRIO).unwrap();
                assert!(item.enabled);
                assert_eq!(item.mark, Mark::Check(was_connected));
                assert!(crate::playlist::run(app, item.cmd.clone()).is_none());
                ticks(app);
            };
            let cables = [NoteRoute { from: 2, to: 1, source_port: None }];
            toggle(&mut a, &mut canvas, false);
            assert_eq!(a.state.session.history.len(), 1);
            assert_eq!(note_routes(&a.state.session, 0), cables);
            assert_eq!(audio_routes(&a.state.session, 0, CHANNEL), Some(chain::serial_audio_routes([1])));
            assert!(peak(&a, 0) > 0.01, "{format:?} now drives audible Trio voices");

            toggle(&mut a, &mut canvas, true);
            assert_eq!(a.state.session.history.len(), 2);
            assert_eq!(peak(&a, 0), 0.0);
            assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Container note routing"));
            ticks(&mut a);
            assert!(peak(&a, 0) > 0.01);
            let owner = container_id(&mut a.state, 0, CHANNEL).unwrap();
            assert!(apply_macro(&mut a.state, owner, MacroEdit::Add { name: "Tone blend".into() }).is_none());
            assert!(apply_macro(&mut a.state, owner, MacroEdit::Connect { id: 0, member: 1, item: target::MEMBER_DRY, low: 0.25, high: 1.0 }).is_none());
            ticks(&mut a);
            let control = macros(&a.state.session, 0, CHANNEL);
            assert_eq!(control[0].links.len(), 1);
            let preset = d.join(format!("Routed {}.{}", format.as_str(), os_session::presets::EXT));
            assert!(crate::container_presets::save(&a.state, owner, preset.clone()).starts_with("Saved preset"));
            let path = d.join(format!("Routed {}.lemon", format.as_str()));
            a.save_to(path.clone());

            let mut back = App::new(None);
            back.state.session.plugins.available = crate::plugins::builtin();
            back.state.session.plugins.merge(&cache);
            back.state.session.plugins.set_rate(48_000);
            back.open(path.clone());
            ticks(&mut back);
            assert_eq!(back.state.session.path.as_deref(), Some(path.as_path()));
            assert_eq!(note_routes(&back.state.session, 0), cables);
            assert_eq!(macros(&back.state.session, 0, CHANNEL), control);
            assert!(peak(&back, 0) > 0.01, "{format:?} after reopening");
            assert!(crate::container_presets::insert(&mut back, os_session::container_preset::Target::Rack, &preset).starts_with("Preset:"));
            ticks(&mut back);
            let row = back.state.selected_channel;
            assert_ne!(row, 0);
            assert_eq!(note_routes(&back.state.session, row as u16), cables);
            assert_eq!(macros(&back.state.session, row as u16, CHANNEL), control);
            assert!(peak(&back, row) > 0.01, "{format:?} from inserted preset");

            let mut late = App::new(None);
            late.state.session.plugins.available = crate::plugins::builtin();
            late.state.session.plugins.set_rate(48_000);
            late.open(path);
            ticks(&mut late);
            let before = &late.state.session.plugins.containers[&0];
            let synth = before.keys[0].expect("the stock member opens on its own");
            assert_eq!(before.keys[1], None);
            let chain = before.fx.clone();
            let saved = state_in(&late.state.session.project, 0, CHANNEL).unwrap().to_vec();
            assert_eq!(peak(&late, 0), 0.0);
            late.state.session.plugins.merge(&Cache::default());
            ticks(&mut late);
            assert!(Arc::ptr_eq(&chain, &late.state.session.plugins.containers[&0].fx), "an unrelated scan does not rebuild the patch");
            late.state.session.plugins.merge(&cache);
            ticks(&mut late);
            let resolved = &late.state.session.plugins.containers[&0];
            assert_eq!(resolved.keys[0], Some(synth), "the existing member keeps its instance");
            assert!(resolved.keys[1].is_some());
            assert!(sends_notes(&late.state.session, 0, 2));
            assert_eq!(state_in(&late.state.session.project, 0, CHANNEL), Some(saved.as_slice()));
            assert!(!late.unsaved(), "plugin discovery leaves the saved project intact");
            assert!(peak(&late, 0) > 0.01, "{format:?} after late discovery");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    /// The channel menu's Wrap in container (spec plugins/patcher/README.md §4.4): the channel's instrument goes into a
    /// container on the channel, with its state, at wet and dry 100 %; the channel stays (its name, notes, mixer track),
    /// the container's chain plays it and its window opens; one undo step brings the instrument back, a redo the
    /// container. Add ▸ in its window offers instruments and effects; an instrument added layers over the first, an
    /// effect works on both. A member's parameters and levels are the channel's parameters naming it; its undo steps
    /// go by the channel's id. Saved to a .lemon file and opened again, the container comes back.
    #[test]
    fn wrap_a_channels_instrument() {
        use crate::typein::Target as T;
        use os_engine::Instrument;
        let mut a = App::new(None);
        a.state.session.plugins = crate::plugins::Plugins::default();
        a.state.session.plugins.available = crate::plugins::builtin();
        a.plugin_tick();
        let item = |a: &App| crate::rack::channel_menu(&a.state, 0, 0.0, 0.0).items.into_iter().find(|i| i.label == WRAP).expect("Wrap in container");
        assert!(!item(&a).enabled, "a sampler channel's sample is the channel's");
        let mut a = trio_channel();
        let before = a.state.session.project.channels[0].clone();
        let wrap = item(&a);
        assert!(wrap.enabled);
        crate::playlist::run(&mut a, wrap.cmd);
        ticks(&mut a);
        assert_eq!(a.state.session.history.newest_done(), Some(WRAP));
        let ch = &a.state.session.project.channels[0];
        assert!(is_container_channel(ch));
        assert_eq!((&ch.name, ch.mixer_track, ch.volume), (&before.name, before.mixer_track, before.volume), "the channel stays");
        let list = members(&a.state.session, 0, CHANNEL).unwrap();
        assert_eq!(list.len(), 1);
        let m = &list[0];
        assert_eq!((m.id, m.instrument, m.name.as_str(), m.wet, m.dry), (1, true, crate::osc3::LEMON_TRIO, 1.0, 1.0));
        assert!(!m.state.is_empty(), "with its state");
        assert!(!a.state.session.hosted_rows.contains(&0) && !a.state.session.plugins.hosted.contains_key(&0), "no instance under the row");
        assert!(a.state.shown(Win::Container) && a.state.container.at == (0, CHANNEL));
        assert_eq!(title(&a.state.session, 0, CHANNEL), Some(format!("Container ({})", place_name(&a.state.session, 0, CHANNEL))));
        assert!(!crate::rack::channel_menu(&a.state, 0, 0.0, 0.0).items.iter().any(|i| i.label == WRAP && i.enabled), "not twice");
        // The chain plays the channel's notes.
        let live = &a.state.session.plugins.containers[&0];
        assert!(live.channel && live.keys[0].is_some_and(|k| k >= MEMBER_KEY));
        assert!(a.state.session.plugins.instruments().iter().any(|(r, i)| *r == 0 && Arc::ptr_eq(i, &(live.fx.clone() as os_engine::SharedInstrument))));
        assert!(a.state.session.plugins.effects().is_empty(), "not a slot's");
        {
            let mut c = live.fx.lock().unwrap();
            c.note_on(0, 69, 0.8);
            let mut peak = 0.0f32;
            for _ in 0..8 {
                let (mut l, mut r) = (vec![0.0; 256], vec![0.0; 256]);
                Instrument::process(&mut *c, 48000, &mut l, &mut r);
                peak = l.iter().chain(&r).fold(peak, |p, x| p.max(x.abs()));
            }
            assert!(peak > 0.01, "the instrument sounds through the chain: {peak}");
            Instrument::reset(&mut *c);
        }

        // Undone: the channel and its instrument come back; redone, the container.
        let wrapped = a.state.session.project.channels[0].clone();
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(WRAP));
        ticks(&mut a);
        assert_eq!(a.state.session.project.channels[0], before);
        assert!(a.state.session.plugins.containers.is_empty() && a.state.session.hosted_rows.contains(&0));
        assert_eq!(a.state.session.plugins.descriptor(0).map(|d| d.name), Some(crate::osc3::LEMON_TRIO.to_string()));
        assert!(!a.state.shown(Win::Container), "the window goes with its container");
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some(WRAP));
        ticks(&mut a);
        assert_eq!(a.state.session.project.channels[0], wrapped);
        assert!(a.state.session.plugins.containers.contains_key(&0) && !a.state.session.plugins.hosted.contains_key(&0));

        // Add ▸: instruments and effects; an instrument at wet and dry 100 % (a layer), an effect wet only.
        a.open_channel_window(0);
        assert!(a.state.shown(Win::Container) && a.state.container.at == (0, CHANNEL));
        a.container_act(CAct::Add);
        let heads = crate::plugin_palette::rows(&a.state);
        let head = |label: &str| heads.contains(&crate::plugin_palette::Row::Head { label: label.into(), major: true });
        assert!(head("Instruments") && head("Effects"));
        let lim = a.state.session.plugins.effects.iter().find(|e| e.desc.name.contains("Limiter")).unwrap().desc.name.clone();
        let inst = crate::plugin_palette::cmd_of(&a.state, crate::osc3::LEMON_TRIO).expect("the instruments to pick");
        assert!(matches!(&inst, Cmd::SlotWin(0, c) if matches!(**c, Cmd::Mixer(MCmd::MemberAddInst(CHANNEL, _)))));
        let fx = crate::plugin_palette::cmd_of(&a.state, &lim).expect("the effects to pick");
        assert!(matches!(&fx, Cmd::SlotWin(0, c) if matches!(**c, Cmd::Mixer(MCmd::MemberAdd(CHANNEL, _)))));
        crate::playlist::run(&mut a, inst);
        assert_eq!(a.state.session.history.newest_done(), Some(ADD_INSTRUMENT));
        crate::playlist::run(&mut a, fx);
        ticks(&mut a);
        let list = members(&a.state.session, 0, CHANNEL).unwrap();
        assert_eq!(list.iter().map(|m| (m.id, m.instrument, m.wet, m.dry)).collect::<Vec<_>>(), [(1, true, 1.0, 1.0), (2, true, 1.0, 1.0), (3, false, 1.0, 0.0)]);
        let live = &a.state.session.plugins.containers[&0];
        assert_eq!(live.fx.lock().unwrap().members.len(), 3);
        assert!(matches!(live.fx.lock().unwrap().members[1].node, chain::Node::Inst(_)));

        // Parameters and levels: the channel's parameters naming the member.
        a.params_tick();
        let key = a.state.session.plugins.containers[&0].keys[0].unwrap();
        let index = a.state.session.project.channels[0].index;
        assert_eq!(a.state.session.plugin_members.get(&key), Some(&(0, CHANNEL, 1)));
        let tgt = target::channel_param(index, target::member_item(1, 0).unwrap());
        assert_eq!(crate::params::target_of(&a.state.session, key, 0), Some(tgt));
        assert_eq!(crate::params::key_of(&a.state.session, target::decode(tgt)), Some((key, 0)));
        let level = level_target(&a.state.session, 0, CHANNEL, 2, false).unwrap();
        assert_eq!(level, target::channel_param(index, target::member_item(2, target::MEMBER_DRY).unwrap()));
        assert_eq!(level_of(&a.state.session, target::decode(level)), Some((0, CHANNEL, 2, false)));
        assert_eq!(crate::typein_ui::text(&a.state, T::Member(0, CHANNEL, 2, false), false), "100%");
        assert!(crate::init_ui::name(&a.state, level).starts_with(&place_name(&a.state.session, 0, CHANNEL)));
        crate::typein_ui::accept(&mut a.state, T::Member(0, CHANNEL, 2, false), false, "25");
        assert_eq!(a.state.session.history.newest_done(), Some(LEVEL));
        ticks(&mut a);
        assert_eq!(a.state.session.plugins.containers[&0].fx.lock().unwrap().members[1].dry, 0.25, "the chain plays the level");
        // Undo steps of its own edits go by the channel's id.
        let owner = crate::control::command::member_owner(a.state.session.project.channels[0].id.0, 1).unwrap();
        assert_eq!(crate::control::command::key_owner(&a.state.session, key), Some(owner));
        assert_eq!(crate::control::command::owner_key(&a.state.session, owner), Some(key));
        assert_eq!(a.state.session.plugins.hosted[&key].owner.0, owner);
        // A member window's Replace ▸ lists instruments for an instrument.
        let mut m = crate::playlist::plugin_window_menu(key, false, 0.0, 0.0);
        crate::playlist::fill_plugin_window_menu(&a.state, key, &mut m);
        let replace = m.items.iter().find(|i| i.label == "Replace").unwrap();
        let pick = leaf(&replace.children, crate::osc3::LEMON_TRIO).expect("instruments");
        assert!(matches!(&pick, Cmd::SlotWin(0, c) if matches!(**c, Cmd::Mixer(MCmd::MemberReplaceInst(CHANNEL, 0, _)))));

        // Saved and opened again.
        let d = std::env::temp_dir().join(format!("lemon-container-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("Channel.lemon");
        a.save_to(path.clone());
        let saved = members(&a.state.session, 0, CHANNEL).unwrap();
        let mut back = App::new(None);
        back.state.session.plugins = crate::plugins::Plugins::default();
        back.state.session.plugins.available = crate::plugins::builtin();
        back.state.session.plugins.effects = crate::plugins::builtin_effects();
        back.open(path);
        ticks(&mut back);
        assert_eq!(members(&back.state.session, 0, CHANNEL), Some(saved));
        assert_eq!(back.state.session.plugins.containers[&0].fx.lock().unwrap().members.len(), 3);
        assert!(back.state.session.plugins.containers[&0].keys.iter().all(Option::is_some));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Wrapping moves the wrapped effects' automation and links onto their members (spec §4.5): an automation clip, a
    /// recorded pattern event, an internal controller link, an initial value and the remote control links on a slot's
    /// effect's parameters name its member's afterwards and keep driving the same parameter; a parameter past a
    /// member's room and the slot's own mix stay as they were. One undo puts all of them back, a redo moves them again.
    /// A container wrapped again by Wrap all brings its members' clips and links, renumbered.
    #[test]
    fn wrapping_moves_automation_and_links() {
        use crate::remote::Link;
        use crate::typein::Target as T;
        let (mut a, _, _) = two_effects();
        a.params_tick();
        let (lim, del) = (fx_key(2, 0), fx_key(2, 1));
        // The delay's parameter 0 automated by a clip, its parameter 3 by pattern events; the limiter's parameter 1 by
        // a controller, its parameter 2 by an initial value; the delay's parameter 2046 (no member room); slot 2's mix.
        let clip = target::slot_param(2, 1, 0);
        crate::playlist::run(&mut a, Cmd::CreateAutomation(clip, "Delay".into(), 0.5));
        let ch = a.state.session.project.channels.last().unwrap().index;
        let mix = target::slot(2, 1, target::SLOT_MIX);
        crate::playlist::run(&mut a, Cmd::CreateAutomation(mix, "Mix".into(), 0.5));
        let p = a.state.session.project.get_mut();
        p.patterns[0].controls.push(os_model::ControlPoint { id: os_model::Id::NONE, position: 0, kind: target::slot_param(2, 1, 3), value: 9 });
        p.controller_links.push(os_model::ControllerLink::new(0x7000 + 3 * 64, 0, target::slot_param(2, 0, 1)));
        p.init_controls.push(os_model::InitControl { head: 0, target: target::slot_param(2, 0, 2), value: 7 });
        p.init_controls.push(os_model::InitControl { head: 0, target: target::slot_param(2, 1, 2046), value: 1 });
        let links = [Link::new(0, 20, T::Param(del, 0)), Link::new(0, 21, T::Param(lim, 5)), Link::new(0, 22, T::Knob(KnobId::SlotMix(2, 1)))];
        crate::remote::set_links(&crate::settings_file::store(), &links);
        let before = a.state.session.project.clone();
        let targets = |a: &App| {
            let p = &a.state.session.project;
            (
                p.automations.iter().flat_map(|x| x.targets.clone()).collect::<Vec<_>>(),
                p.patterns[0].controls.iter().map(|c| c.kind).collect::<Vec<_>>(),
                p.controller_links.iter().map(|l| l.target()).collect::<Vec<_>>(),
                p.init_controls.iter().map(|c| c.target).collect::<Vec<_>>(),
                crate::remote::links(&crate::settings_file::store()).iter().map(|l| l.target).collect::<Vec<_>>(),
            )
        };
        let was = targets(&a);

        // Wrap all on slot 1: the limiter is member 1, the delay member 2.
        let msg = crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        assert!(msg.as_deref().is_some_and(|m| m.ends_with("1 automation target past parameter 2046 left as it was")), "{msg:?}");
        tick(&mut a);
        a.params_tick();
        let item = |id: u32, i: u16| target::slot_param(2, 0, target::member_item(id, i).unwrap());
        let moved = (
            vec![item(2, 0), mix],
            vec![item(2, 3)],
            vec![item(1, 1)],
            // (Creating the mix's clip gave the mix an initial value, which stays.)
            was.3.iter().map(|&t| if t == target::slot_param(2, 0, 2) { item(1, 2) } else { t }).collect::<Vec<_>>(),
            vec![T::MemberParam(2, 0, 2, 0), T::MemberParam(2, 0, 1, 5), T::Knob(KnobId::SlotMix(2, 1))],
        );
        assert_eq!(targets(&a), moved);
        assert_eq!(a.state.session.history.newest_done(), Some(WRAP_ALL), "one step");
        // The clip still drives the delay's parameter 0: its member's, found by its target.
        let key = a.state.session.plugins.containers[&fx_key(2, 0)].keys[1].unwrap();
        assert_eq!(crate::params::key_of(&a.state.session, target::decode(item(2, 0))), Some((key, 0)));
        assert_eq!(crate::params::driving_clip(&a.state.session, item(2, 0)), Some(ch));
        // And the remote link drives it.
        assert!(a.remote_cc("Test", 0, 20, 127));
        a.state.session.plugins.hosted[&key].plugin.lock().unwrap().idle();
        assert!((crate::params_ui::param_value(&a.state, key, 0).unwrap() - 1.0).abs() < 1e-6);

        // Undone: everything back on the slots; redone: on the members again.
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(WRAP_ALL));
        tick(&mut a);
        assert_eq!(targets(&a), was);
        assert_eq!((&a.state.session.project.automations, &a.state.session.project.patterns), (&before.automations, &before.patterns));
        assert_eq!(crate::history_ui::redo(&mut a.state).as_deref(), Some(WRAP_ALL));
        tick(&mut a);
        assert_eq!(targets(&a), moved);
        crate::history_ui::undo(&mut a.state);
        tick(&mut a);

        // The delay wrapped alone (member 1 of slot 2's container), then Wrap all on slot 1: its clip and link follow
        // it to member 2 of slot 1's container.
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(1, false)));
        tick(&mut a);
        let alone = target::slot_param(2, 1, target::member_item(1, 0).unwrap());
        assert_eq!(targets(&a).0, vec![alone, mix], "the slot's own mix stays the slot's");
        assert_eq!(targets(&a).4[0], T::MemberParam(2, 1, 1, 0));
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        assert_eq!(targets(&a).0, vec![item(2, 0), mix]);
        assert_eq!(targets(&a).4[0], T::MemberParam(2, 0, 2, 0));
        crate::remote::set_links(&crate::settings_file::store(), &[]);
    }

    /// The channel's Wrap in container moves the instrument's clips and links onto member 1 (spec §4.5); the channel's
    /// own volume clip stays the channel's; one undo puts them back.
    #[test]
    fn wrapping_a_channel_moves_its_automation() {
        use crate::remote::Link;
        use crate::typein::Target as T;
        let mut a = trio_channel();
        a.params_tick();
        let index = a.state.session.project.channels[0].index;
        let param = target::channel_param(index, 3);
        let volume = target::channel(index, target::CHANNEL_VOLUME);
        crate::playlist::run(&mut a, Cmd::CreateAutomation(param, "Param".into(), 0.5));
        crate::playlist::run(&mut a, Cmd::CreateAutomation(volume, "Volume".into(), 0.5));
        crate::remote::set_links(&crate::settings_file::store(), &[Link::new(0, 30, T::Param(0, 3)), Link::new(0, 31, T::Knob(KnobId::ChanVol(0)))]);
        let clips = |a: &App| a.state.session.project.automations.iter().flat_map(|x| x.targets.clone()).collect::<Vec<_>>();
        let links = || crate::remote::links(&crate::settings_file::store()).iter().map(|l| l.target).collect::<Vec<_>>();
        let wrap = crate::rack::channel_menu(&a.state, 0, 0.0, 0.0).items.into_iter().find(|i| i.label == WRAP).unwrap().cmd;
        crate::playlist::run(&mut a, wrap);
        ticks(&mut a);
        a.params_tick();
        assert_eq!(a.state.session.project.channels[0].index, index);
        let moved = target::channel_param(index, target::member_item(1, 3).unwrap());
        assert_eq!(clips(&a), vec![moved, volume]);
        assert_eq!(links(), vec![T::MemberParam(0, CHANNEL, 1, 3), T::Knob(KnobId::ChanVol(0))]);
        let key = a.state.session.plugins.containers[&0].keys[0].unwrap();
        assert_eq!(crate::params::key_of(&a.state.session, target::decode(moved)), Some((key, 3)));
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(WRAP));
        ticks(&mut a);
        assert_eq!(clips(&a), vec![param, volume]);
        assert_eq!(links(), vec![T::Param(0, 3), T::Knob(KnobId::ChanVol(0))]);
        crate::remote::set_links(&crate::settings_file::store(), &[]);
    }

    /// A member's own name, colour, icon and CPU switches (spec §4.5): the member window's entries set them, one undo
    /// step each; the name shows in the container's list, the window's title and clip names; Auto-bypass when silent
    /// reaches the chain without rebuilding it; Wrap all gives an emptied slot's name, colour, icon and switches to its
    /// member; all of it is saved with the container (state version 4) and opened again from a .lemon file. A version 3
    /// state opens with the defaults.
    #[test]
    fn a_members_own_name_colour_icon_and_cpu() {
        use crate::playlist::{fill_plugin_window_menu, plugin_window_menu};
        let (mut a, first, second) = two_effects();
        let red = os_model::Rgb::new(0xc8, 0x50, 0x4a);
        crate::mixer::set_slot_label(&mut a.state.session, 2, 0, Some("Glue".into()));
        crate::mixer::set_slot_color(&mut a.state.session, 2, 0, Some(red));
        if let Some(m) = crate::mixer::track_mut(&mut a.state.session, 2) {
            m.slot_cpu[0].smart_disable = true;
        }
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(1, true)));
        tick(&mut a);
        let list = members(&a.state.session, 2, 1).unwrap();
        assert_eq!((list[0].label.as_deref(), list[0].color, list[0].cpu.smart_disable), (Some("Glue"), Some(red), true), "the emptied slot's go with its effect");
        assert_eq!((list[1].label.as_deref(), list[1].cpu.smart_disable), (None, false));
        assert_eq!((list[0].shown(), list[1].shown()), ("Glue", second.as_str()));
        assert!(a.state.session.plugins.containers[&fx_key(2, 1)].fx.lock().unwrap().members[0].smart, "the chain plays the switch");
        let key = a.state.session.plugins.containers[&fx_key(2, 1)].keys[1].unwrap();
        crate::mixer::select(&mut a.state, 1, false);
        let menu = |a: &App| {
            let mut m = plugin_window_menu(key, false, 0.0, 0.0);
            fill_plugin_window_menu(&a.state, key, &mut m);
            m.items
        };
        let entry = |items: &[PItem], label: &str| items.iter().find(|i| i.label == label && !i.head).unwrap_or_else(|| panic!("{label}")).clone();
        let items = menu(&a);
        for label in ["Rename, color and icon...", "Change color...", "Random color", "Change icon...", "Allow threaded processing", "Auto-bypass when silent"] {
            assert!(entry(&items, label).enabled, "{label} works");
        }

        // Rename: the inline box, one step; shown in the list and the window's title, and in clip names.
        let rename = entry(&items, "Rename, color and icon...").cmd;
        assert_eq!(rename, Cmd::SlotWin(2, Box::new(Cmd::Mixer(MCmd::MemberRename(1, 1)))));
        crate::playlist::run(&mut a, rename);
        let e = a.state.playlist.edit.as_ref().unwrap();
        assert_eq!((e.target, e.text.as_str()), (crate::playlist::EditTarget::MemberName(2, 1, 2), second.as_str()));
        a.state.playlist.edit.as_mut().unwrap().text = "Echo".into();
        crate::playlist::commit_edit(&mut a.state);
        assert_eq!(a.state.session.history.newest_done(), Some(NAME));
        assert_eq!(label(1, &members(&a.state.session, 2, 1).unwrap()[1]), "2. Echo (wet 100%, dry 0%)");
        assert!(crate::params::owner_name(&a.state.session, key).starts_with("Echo in "));
        #[cfg(plugin_windows)]
        assert!(a.member_infos()[&key].name.starts_with("Echo ("));
        crate::history_ui::undo(&mut a.state);
        assert_eq!(members(&a.state.session, 2, 1).unwrap()[1].label, None);
        crate::history_ui::redo(&mut a.state);

        // Change color... ▸ and Random color, Change icon... ▸: one step each.
        let colors = entry(&menu(&a), "Change color...");
        crate::playlist::run(&mut a, colors.children[1].cmd.clone());
        assert_eq!((members(&a.state.session, 2, 1).unwrap()[1].color, a.state.session.history.newest_done()), (Some(red), Some(COLOR)));
        let random = entry(&menu(&a), "Random color").cmd;
        crate::playlist::run(&mut a, random);
        assert!(members(&a.state.session, 2, 1).unwrap()[1].color.is_some());
        let icons = entry(&menu(&a), "Change icon...");
        let (name, icon) = crate::playlist::ICONS[2];
        let pick = icons.children.iter().find(|i| i.label == name).unwrap().cmd.clone();
        crate::playlist::run(&mut a, pick);
        assert_eq!((members(&a.state.session, 2, 1).unwrap()[1].icon, a.state.session.history.newest_done()), (Some(icon), Some(ICON)));
        assert_eq!(entry(&menu(&a), "Change icon...").children.iter().find(|i| i.label == name).unwrap().mark, crate::playlist::Mark::Check(true));
        crate::history_ui::undo(&mut a.state);
        assert_eq!(members(&a.state.session, 2, 1).unwrap()[1].icon, None);
        crate::history_ui::redo(&mut a.state);

        // The CPU switches: one step each; Auto-bypass reaches the chain, keeping its instances.
        let keys = a.state.session.plugins.containers[&fx_key(2, 1)].keys.clone();
        let smart = entry(&menu(&a), "Auto-bypass when silent");
        assert_eq!((smart.cmd.clone(), smart.mark), (Cmd::PluginCpu(key, true), crate::playlist::Mark::Check(false)));
        crate::playlist::run(&mut a, smart.cmd);
        crate::playlist::run(&mut a, Cmd::PluginCpu(key, false));
        tick(&mut a);
        assert_eq!(members(&a.state.session, 2, 1).unwrap()[1].cpu, os_model::PluginCpu { threaded: false, smart_disable: true });
        assert!(a.state.session.plugins.containers[&fx_key(2, 1)].fx.lock().unwrap().members[1].smart);
        assert_eq!(a.state.session.plugins.containers[&fx_key(2, 1)].keys, keys);
        assert_eq!(entry(&menu(&a), "Allow threaded processing").mark, crate::playlist::Mark::Check(false));
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Threaded processing"));
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Auto-bypass when silent"));
        tick(&mut a);
        assert!(!a.state.session.plugins.containers[&fx_key(2, 1)].fx.lock().unwrap().members[1].smart);
        crate::history_ui::redo(&mut a.state);
        crate::history_ui::redo(&mut a.state);
        tick(&mut a);
        // Switch auto-bypass for all plugins switches the members' too (all on, then all off), one step.
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::AutoBypassAll));
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::AutoBypassAll));
        assert!(members(&a.state.session, 2, 1).unwrap().iter().all(|m| !m.cpu.smart_disable));
        crate::history_ui::undo(&mut a.state);
        assert!(members(&a.state.session, 2, 1).unwrap().iter().all(|m| m.cpu.smart_disable));
        tick(&mut a);

        // Replace ▸ starts the new effect afresh: no name, colour or icon, a new plugin's switches.
        let saved = members(&a.state.session, 2, 1).unwrap();
        let lim = a.state.session.plugins.effects.iter().position(|e| e.desc.name == first).unwrap();
        crate::playlist::run(&mut a, Cmd::SlotWin(2, Box::new(Cmd::Mixer(MCmd::MemberReplace(1, 0, lim)))));
        let m = &members(&a.state.session, 2, 1).unwrap()[0];
        assert_eq!((m.label.as_ref(), m.color, m.icon, m.cpu), (None, None, None, os_model::PluginCpu::default()));
        crate::history_ui::undo(&mut a.state);
        tick(&mut a);
        assert_eq!(members(&a.state.session, 2, 1).unwrap(), saved);

        // Saved in a .lemon file and opened again.
        let d = std::env::temp_dir().join(format!("lemon-container-own-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("Own.lemon");
        a.save_to(path.clone());
        let saved = members(&a.state.session, 2, 1).unwrap();
        let mut back = App::new(None);
        back.state.session.plugins = crate::plugins::Plugins::default();
        back.state.session.plugins.effects = crate::plugins::builtin_effects();
        back.open(path);
        tick(&mut back);
        let opened = members(&back.state.session, 2, 1).unwrap();
        assert_eq!(opened, saved);
        assert_eq!((opened[1].label.as_deref(), opened[1].icon, opened[1].cpu.smart_disable), (Some("Echo"), Some(icon), true));
        let _ = std::fs::remove_dir_all(&d);

        // A version 3 state: the members' defaults.
        let mut v3 = encode(&[Member { id: 1, uid: "clap:a".into(), name: "A".into(), wet: 1.0, ..Member::default() }]);
        v3[4..8].copy_from_slice(&3u32.to_le_bytes());
        v3.truncate(v3.len() - 16);
        let m = &decode(&v3).unwrap()[0];
        assert_eq!((m.cpu, m.label.as_ref(), m.color, m.icon), (os_model::PluginCpu::default(), None, None, None));
    }

    /// An opened project's Patcher slot whose patch is a plain serial chain becomes a container in chain order: an FL
    /// effect Lemon Studio recreates is that effect with its reader's state, a wrapped plugin the plugin found with its
    /// own state, anything else kept with its stream and passed by. The hint identifies an unsupported link level
    /// and an instrument channel with no patch data.
    #[test]
    fn the_originals_serial_patches_open_as_containers() {
        crate::project_plugins::NATIVE_FIRST.with(|n| n.set(Some(false)));
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        a.reset_hosted();
        a.state.session.plugins.effects = crate::plugins::builtin_effects();
        let effect = |a: &App, n: &str| a.state.session.plugins.effects.iter().position(|e| e.desc.name == n).unwrap_or_else(|| panic!("{n}"));
        let (lim, delay) = (effect(&a, "Lemon Limiter"), effect(&a, "Lemon Delay"));
        let wrapped = os_flp::wrapper::encode(None, &crate::project_plugins::plugin_ref(&a.state.session.plugins.effects[delay].desc, vec![9, 9]));
        let fl_lim = [7u8; 169];
        let nodes: [(&str, &str, &[u8]); 3] = [("Fruity Limiter", "Compressor", &fl_lim), ("Fruity Squeeze", "Fruity Squeeze", &[5, 5]), (os_flp::wrapper::WRAPPER, "Echo", &wrapped)];
        let serial = patcher_state(&nodes, &chain_links(3, 1.0));
        let unsupported = patcher_state(&nodes[..1], &chain_links(1, 1.5));
        let patcher = |state: &[u8]| Some(SlotPlugin { id: Id::NONE, name: os_flp::patcher::PATCHER.into(), state: state.to_vec() });
        let t = crate::mixer::track_mut(&mut a.state.session, 2).unwrap();
        (t.slots[0], t.slots[1]) = (patcher(&serial), patcher(&unsupported));
        a.state.session.project.get_mut().channels[0].plugin = Some(os_flp::patcher::PATCHER.into());
        a.state.session.project.get_mut().channels[0].name = Some("Keys".into());
        let effects = a.state.session.plugins.effects.clone();
        let msg = open_patchers(&mut a.state.session, &effects).expect("a hint");
        let bus = crate::mixer::name(&a.state.session, 2);
        assert_eq!(msg, format!("Patcher: {bus}, slot 1 opened as a container; left as they were: {bus}, slot 2 (unsupported link levels), Keys (an instrument patch)"));
        let list = members(&a.state.session, 2, 0).expect("a container");
        let uid = |i: usize| a.state.session.plugins.effects[i].desc.uid();
        let shown: Vec<_> = list.iter().map(|m| (m.id, m.uid.clone(), m.wet, m.dry, m.label.clone())).collect();
        assert_eq!(
            shown,
            [(1, uid(lim), 1.0, 0.0, Some("Compressor".into())), (2, "native:Fruity Squeeze".into(), 1.0, 0.0, None), (3, uid(delay), 1.0, 0.0, Some("Echo".into()))]
        );
        assert_eq!(list[0].state, crate::plugins::recreation_state_from_fl("Lemon Limiter", &fl_lim).unwrap(), "the recreation's reader");
        assert_eq!((list[1].name.as_str(), list[1].state.as_slice()), ("Fruity Squeeze", &[5, 5][..]), "kept");
        assert_eq!(list[2].state, [9, 9], "the wrapped plugin's own state");
        let t = crate::mixer::track(&a.state.session, 2).unwrap();
        assert_eq!(t.slots[1], patcher(&unsupported), "preserved original state");
        assert_eq!(a.state.session.project.channels[0].plugin.as_deref(), Some(os_flp::patcher::PATCHER));
        // The chain plays the two plugins found and passes the other by; the hint says so after the opening's.
        a.state.message = Some(msg);
        a.sync_containers();
        let live = &a.state.session.plugins.containers[&fx_key(2, 0)];
        assert_eq!(live.keys.iter().map(Option::is_some).collect::<Vec<_>>(), [true, false, true]);
        let hint = a.state.message.clone().unwrap();
        assert!(hint.starts_with("Patcher: ") && hint.ends_with("Container: not found, left out of the chain: Fruity Squeeze"), "{hint}");

        // Audio input straight to Audio output (an unlinked surface beside it) is an empty container; 16 effects are
        // more than a container holds.
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        let empty = patcher_state(&[("Control Surface", "Surface", &[])], &[(1001, 1000, 1.0)]);
        let many: Vec<(&str, &str, &[u8])> = vec![("Fruity Limiter", "Fruity Limiter", &[][..]); MAX_MEMBERS + 1];
        let many = patcher_state(&many, &chain_links(MAX_MEMBERS as u32 + 1, 1.0));
        let t = crate::mixer::track_mut(&mut a.state.session, 2).unwrap();
        (t.slots[0], t.slots[1]) = (patcher(&empty), patcher(&many));
        let msg = open_patchers(&mut a.state.session, &[]).unwrap();
        assert!(msg.ends_with(&format!("slot 2 (more than {MAX_MEMBERS} effects)")), "{msg}");
        assert_eq!(members(&a.state.session, 2, 0), Some(vec![]));
        crate::project_plugins::NATIVE_FIRST.with(|n| n.set(None));
    }

    #[test]
    fn imported_parallel_patcher_plays_and_serializes_stereo_routes() {
        use AudioEndpoint::{Input, Member as Port, Output};
        use os_engine::HostedEffect;

        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        let nodes: [(&str, &str, &[u8]); 2] = [("First Effect", "A", &[15]), ("Second Effect", "B", &[27])];
        let state = patcher_state(&nodes, &[
            (1003, 1000, 1.0), (1006, 1000, 0.5),
            (1001, 1004, 0.25), (1001, 1007, 0.5), (1001, 1000, 0.125),
        ]);
        let track = crate::mixer::track_mut(&mut a.state.session, 2).unwrap();
        track.slots[0] = Some(SlotPlugin { id: Id::NONE, name: os_flp::patcher::PATCHER.into(), state });
        track.slot_mix[0] = 0.75;
        assert!(open_patchers(&mut a.state.session, &[]).unwrap().contains("opened as a container"));
        assert_eq!(crate::mixer::track(&a.state.session, 2).unwrap().slot_mix[0], 0.75);
        let routes = audio_routes(&a.state.session, 2, 0).unwrap();
        assert_eq!(routes, [
            AudioRoute { from: Input, to: Port(1), gain: 1.0 },
            AudioRoute { from: Input, to: Port(2), gain: 0.5 },
            AudioRoute { from: Port(1), to: Output, gain: 0.25 },
            AudioRoute { from: Port(2), to: Output, gain: 0.5 },
            AudioRoute { from: Input, to: Output, gain: 0.125 },
        ]);
        let list = members(&a.state.session, 2, 0).unwrap();
        assert_eq!((list[0].state.as_slice(), list[1].state.as_slice()), (&[15][..], &[27][..]));
        a.sync_containers();
        let mut left = [0.5, -1.0];
        let mut right = [0.25, 0.0];
        a.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap().process_fx(48_000, &mut left, &mut right);
        assert_eq!(left, [0.3125, -0.625]);
        assert_eq!(right, [0.15625, 0.0]);
    }

    #[test]
    #[ignore = "requires OS_MIDI_INVERTER_FIXTURES with the installed CLAP MIDI Inverter"]
    fn an_event_cable_routes_clap_channel_messages_at_their_sample_offsets_after_reopen() {
        use os_engine::{Instrument, MidiOutput};
        use os_host::Format;
        use os_model::ChannelKind;
        use os_session::plugin_db::{Cache, FileScan, Status};

        let fixtures = std::env::var_os("OS_MIDI_INVERTER_FIXTURES").expect("set OS_MIDI_INVERTER_FIXTURES");
        let file = std::path::PathBuf::from(fixtures).join("MIDI Inverter.clap");
        let scan = os_session::plugin_scan::scan_here(&file, Format::Clap);
        assert_eq!(scan.status, Status::Ok, "{}", scan.error);
        let uid = format!("clap:{}", scan.plugins[0].id);
        let cache = Cache { version: 1, files: vec![FileScan {
            path: file.to_string_lossy().into_owned(), format: "clap".into(), size: 0, modified: 0,
            status: scan.status, error: scan.error, plugins: scan.plugins,
        }] };
        let setup = |app: &mut App| {
            app.state.session.plugins.merge(&cache);
            app.state.session.plugins.set_rate(48_000);
        };
        let mut app = App::new(None);
        setup(&mut app);
        let mut project = crate::projects::test_project();
        let members = [(1, "Source"), (2, "Receiver")].map(|(id, label)| Member {
            id, uid: uid.clone(), name: "MIDI Inverter".into(), label: Some(label.into()),
            instrument: true, wet: 1.0, dry: 0.0, ..Member::default()
        });
        project.channels[0].kind = ChannelKind::Plugin;
        project.channels[0].plugin = Some(CONTAINER.into());
        project.channels[0].plugin_state = Some(encode(&members));
        app.state.session.project = crate::locked::Locked::new(project);
        ticks(&mut app);
        assert!(sends_notes(&app.state.session, 0, 1));
        show(&mut app.state, 0, CHANNEL);
        app.container_act(CAct::ToggleNoteInput(2));
        ticks(&mut app);
        assert_eq!(note_inputs(&app.state.session, 0), Some(vec![1]));

        let expected = [
            MidiOutput { port: 0, offset: 3, bytes: [0xb3, 17, 0] },
            MidiOutput { port: 0, offset: 3, bytes: [0xb7, 64, 127] },
            MidiOutput { port: 0, offset: 31, bytes: [0xe4, 0, 0] },
        ];
        let hear = |app: &App| {
            let plugins = &app.state.session.plugins;
            let container = &plugins.containers[&0];
            let receiver = &plugins.hosted[&container.keys[1].unwrap()].plugin;
            let mut graph = container.fx.lock().unwrap();
            graph.reset();
            assert!(receiver.lock().unwrap().capture_note_output(true));
            // Only the source is connected to the channel input.
            for event in expected {
                graph.midi(event.offset, event.bytes);
            }
            let (mut left, mut right) = ([0.0; 64], [0.0; 64]);
            graph.process(48_000, &mut left, &mut right);
            let mut observed = Vec::new();
            receiver.lock().unwrap().drain_midi_output(&mut observed);
            observed
        };
        assert!(hear(&app).is_empty());
        show(&mut app.state, 0, CHANNEL);
        app.container_act(CAct::NoteRouteMenu(1));
        let item = app.state.playlist.popup.as_ref().unwrap().items.iter().position(|item| item.label == "Receiver").unwrap();
        app.act(crate::app::Action::PlPopup(item));
        ticks(&mut app);
        assert_eq!(note_routes(&app.state.session, 0), [NoteRoute { from: 1, to: 2, source_port: None }]);
        assert_eq!(hear(&app), expected, "two hosted processors invert the original channel/value twice");
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Container note routing"));
        ticks(&mut app);
        assert!(hear(&app).is_empty());
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Container note routing"));

        let path = std::env::temp_dir().join(format!("lemon-clap-event-cable-{}.lemon", std::process::id()));
        assert!(app.save_to_result(path.clone()));
        let mut reopened = App::new(None);
        setup(&mut reopened);
        reopened.open(path.clone());
        ticks(&mut reopened);
        assert_eq!(note_routes(&reopened.state.session, 0), [NoteRoute { from: 1, to: 2, source_port: None }]);
        assert_eq!(hear(&reopened), expected);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "requires the compiled OS_CLAP_EVENT_PORT_FIXTURE from os-clap/tests/fixtures/event_ports.rs"]
    fn named_event_outputs_route_only_their_midi_and_held_notes_with_undo_and_reopen() {
        use crate::control::command::Command;
        use crate::playlist::Mark;
        use os_engine::{Instrument, MidiOutput};
        use os_host::Format;
        use os_model::ChannelKind;
        use os_session::plugin_db::{Cache, FileScan, Status};

        let setup = |app: &mut App, path: std::ffi::OsString| {
            let path = std::path::PathBuf::from(path);
            let scan = os_session::plugin_scan::scan_here(&path, Format::Clap);
            assert_eq!(scan.status, Status::Ok, "{}", scan.error);
            let uid = format!("clap:{}", scan.plugins[0].id);
            let cache = Cache { version: 1, files: vec![FileScan {
                path: path.to_string_lossy().into_owned(), format: "clap".into(), size: 0, modified: 0,
                status: scan.status, error: scan.error, plugins: scan.plugins,
            }] };
            app.state.session.plugins.merge(&cache);
            app.state.session.plugins.set_rate(48_000);
            uid
        };
        let fixture = std::env::var_os("OS_CLAP_EVENT_PORT_FIXTURE").unwrap();
        let (mut app, mut project) = (App::new(None), crate::projects::test_project());
        let uid = setup(&mut app, fixture.clone());
        let members = [(1, "Router"), (2, "Speaker")].map(|(id, label)| Member {
            id, uid: uid.clone(), name: "Event Output Fixture".into(), label: Some(label.into()),
            instrument: true, wet: 1.0, dry: 0.0, ..Member::default()
        });
        project.channels[0].kind = ChannelKind::Plugin;
        project.channels[0].plugin = Some(CONTAINER.into());
        let layout = [AudioRoute { from: AudioEndpoint::Member(2), to: AudioEndpoint::Output, gain: 1.0 }];
        project.channels[0].plugin_state = Some(encode(&members));
        app.state.session.project = crate::locked::Locked::new(project);
        ticks(&mut app);
        let container = container_id(&mut app.state, 0, CHANNEL).unwrap();
        let run = |app: &mut App, command: Command| {
            crate::control_ui::command(&mut app.state, command.name(), None, vec![command]).unwrap();
            ticks(app);
        };
        let routes = layout.into_iter().map(Into::into).collect();
        run(&mut app, Command::SetContainerAudioRoutes { container, routes: Some(routes) });
        run(&mut app, Command::SetContainerNoteInputs { container, members: Some(vec![1]) });
        run(&mut app, Command::SetContainerNoteRoute { container, from: 1, to: 2, connected: true, source_port: None });

        let select = |app: &mut App, name| {
            show(&mut app.state, 0, CHANNEL);
            app.container_act(CAct::NoteRouteMenu(1));
            let popup = app.state.playlist.popup.as_ref().unwrap();
            let parent = popup.items.iter().position(|item| item.label == "Speaker").unwrap();
            let item = popup.items[parent].children.iter().position(|item| item.label == name).unwrap();
            app.act(crate::app::Action::PlPopup(parent));
            app.act(crate::app::Action::PlPopupSub(item));
            ticks(app);
        };
        let heard = |app: &App, notes| {
            let plugins = &app.state.session.plugins;
            let rack = &plugins.containers[&0];
            let receiver = &plugins.hosted[&rack.keys[1].unwrap()].plugin;
            let mut graph = rack.fx.lock().unwrap();
            let mut observed = Vec::new();
            if notes {
                assert!(receiver.lock().unwrap().capture_note_output(true));
                graph.midi(3, [0xb2, 17, 32]);
                graph.midi(5, [0xb2, 23, 1]);
                graph.midi(11, [0xb3, 17, 64]);
                graph.midi(13, [0xb3, 23, 2]);
            }
            let (mut left, mut right) = ([0.; 32], [0.; 32]);
            graph.process(48_000, &mut left, &mut right);
            receiver.lock().unwrap().drain_midi_output(&mut observed);
            assert_eq!(left, right);
            (left, observed)
        };
        let even = MidiOutput { offset: 5, port: 0, bytes: [0xb2, 23, 1] };
        let odd = MidiOutput { offset: 13, port: 1, bytes: [0xb3, 23, 2] };
        let expected = |early, late| std::array::from_fn(|frame|
            if frame < 3 { 0.0 } else if frame < 11 { early } else { late });
        assert_eq!(heard(&app, true), (expected(0.25, 0.75), vec![even, odd]), "old all-port state plays both streams");
        select(&mut app, "Odd channels");
        assert_eq!(note_routes(&app.state.session, 0), [NoteRoute { from: 1, to: 2, source_port: Some(41) }]);
        assert_eq!(heard(&app, false), ([0.; 32], vec![]), "changing the selector releases all voices on the previous cable");
        assert_eq!(heard(&app, true), (expected(0., 0.5), vec![odd]));
        select(&mut app, "Even channels");
        assert_eq!(heard(&app, false), ([0.; 32], vec![]));
        assert_eq!(heard(&app, true), (expected(0.25, 0.25), vec![even]));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Container note routing"));
        ticks(&mut app);
        assert_eq!(heard(&app, false), ([0.; 32], vec![]));
        assert_eq!(heard(&app, true), (expected(0., 0.5), vec![odd]));
        select(&mut app, "Disconnected");
        assert_eq!(heard(&app, false), ([0.; 32], vec![]), "disconnect releases the selected port's held voice");
        assert_eq!(heard(&app, true), ([0.; 32], vec![]));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Container note routing"));

        let file = std::env::temp_dir().join(format!("lemon-named-event-output-{}.lemon", std::process::id()));
        assert!(app.save_to_result(file.clone()));
        let mut reopened = App::new(None);
        assert_eq!(setup(&mut reopened, fixture), uid);
        reopened.open(file.clone());
        ticks(&mut reopened);
        assert_eq!(note_routes(&reopened.state.session, 0), [NoteRoute { from: 1, to: 2, source_port: Some(41) }]);
        assert_eq!(heard(&reopened, true), (expected(0., 0.5), vec![odd]));
        if let (Some(reordered), Some(replaced)) = (std::env::var_os("OS_CLAP_EVENT_PORT_REORDERED"),
            std::env::var_os("OS_CLAP_EVENT_PORT_REPLACED"))
        {
            let reopen = |plugin_path| {
                let mut app = App::new(None);
                assert_eq!(setup(&mut app, plugin_path), uid);
                app.open(file.clone());
                ticks(&mut app);
                app
            };
            let mut moved = reopen(reordered);
            assert_eq!(note_output_ports(&moved.state.session, 0, 1)[0].id, 41);
            assert_eq!(note_routes(&moved.state.session, 0), [NoteRoute { from: 1, to: 2, source_port: Some(41) }]);
            assert_eq!(heard(&moved, true), (expected(0., 0.5), vec![MidiOutput { port: 0, ..odd }]));
            show(&mut moved.state, 0, CHANNEL);
            moved.container_act(CAct::NoteRouteMenu(1));
            let items = &moved.state.playlist.popup.as_ref().unwrap().items;
            let choices = &items.iter().find(|item| item.label == "Speaker").unwrap().children;
            assert_eq!(choices.iter().find(|item| item.label == "Odd channels").unwrap().mark, Mark::Check(true));

            let mut missing = reopen(replaced);
            assert_eq!(note_routes(&missing.state.session, 0), [NoteRoute { from: 1, to: 2, source_port: Some(41) }]);
            assert_eq!(heard(&missing, true), ([0.; 32], vec![]), "a recycled port name does not rebind the stored ID");
            show(&mut missing.state, 0, CHANNEL);
            missing.container_act(CAct::NoteRouteMenu(1));
            let items = &missing.state.playlist.popup.as_ref().unwrap().items;
            let choices = &items.iter().find(|item| item.label == "Speaker").unwrap().children;
            assert!(choices.iter().any(|item| item.label == "Saved output unavailable"));
            assert_eq!(choices.iter().find(|item| item.label == "Odd channels").unwrap().mark, Mark::Check(false));

            select(&mut missing, "Odd channels");
            assert_eq!(note_routes(&missing.state.session, 0), [NoteRoute { from: 1, to: 2, source_port: Some(97) }]);
            assert_eq!(heard(&missing, true), (expected(0., 0.5), vec![odd]));
            assert_eq!(crate::history_ui::undo(&mut missing.state).as_deref(), Some("Container note routing"));
            ticks(&mut missing);
            assert_eq!(heard(&missing, true), ([0.; 32], vec![]));
            assert_eq!(note_routes(&missing.state.session, 0), [NoteRoute { from: 1, to: 2, source_port: Some(41) }]);
        }
        std::fs::remove_file(file).unwrap();
    }

    #[cfg(feature = "stock-balance")]
    #[test]
    fn imported_patcher_keeps_unwired_effects_and_the_existing_dry_path() {
        use AudioEndpoint::{Input, Member as Port, Output};
        use os_engine::{HostedEffect, effects::balance};

        let dir = std::env::temp_dir().join(format!("lemon-patcher-unwired-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let flp = dir.join("Disconnected effects.flp");
        let state = balance::Settings { v: [0, 0] }.to_state();
        let opaque = [0xf1, 0x25, 0x81, 0xff];
        let raw = patcher_state(&[
            ("Fruity Balance", "Spare mute", &state),
            ("Future Audio Effect", "Unopened insert", &opaque),
        ], &[(1001, 1000, 1.0)]);
        let mut seed = App::new(None);
        seed.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        seed.state.session.project.get_mut().mixer[2].slots[0] = Some(SlotPlugin {
            id: Id::NONE, name: os_flp::patcher::PATCHER.into(), state: raw,
        });
        assert!(seed.save_to_result(flp.clone()));

        let open = |path| {
            let mut app = App::new(None);
            app.state.session.plugins.effects = crate::plugins::builtin_effects();
            app.state.session.plugins.set_rate(48_000);
            app.open(path);
            tick(&mut app);
            app
        };
        let mut app = open(flp);
        let dry = AudioRoute { from: Input, to: Output, gain: 1.0 };
        let routes = |app: &App| audio_routes(&app.state.session, 2, 0).unwrap_or_default();
        let list = members(&app.state.session, 2, 0).unwrap();
        assert_eq!(list.iter().map(Member::shown).collect::<Vec<_>>(), ["Spare mute", "Unopened insert"]);
        assert_eq!(list[0].state, crate::plugins::recreation_state_from_fl("Lemon Balance", &state).unwrap());
        assert_eq!(list[1].state, opaque);
        assert_eq!(routes(&app), [dry]);

        let render = |app: &App| {
            let mut effect = app.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap();
            effect.reset_fx();
            let mut block = ([0.5; 512], [0.25; 512]);
            effect.process_fx(48_000, &mut block.0, &mut block.1);
            block
        };
        assert_eq!(render(&app), ([0.5; 512], [0.25; 512]), "the detached nodes do not alter playback");

        let owner = container_id(&mut app.state, 2, 0).unwrap();
        let spare = Port(list[0].id);
        assert!(edit_audio_route(&mut app.state, owner, Input, spare, Some(100)).is_none());
        assert!(edit_audio_route(&mut app.state, owner, spare, Output, Some(100)).is_none());
        assert!(edit_audio_route(&mut app.state, owner, Input, Output, None).is_none());
        tick(&mut app);
        assert_eq!(render(&app), ([0.0; 512], [0.0; 512]), "connecting the retained mute makes it audible as silence");
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Container audio routing"));
        tick(&mut app);
        assert_eq!(render(&app), ([0.5; 512], [0.25; 512]));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Container audio routing"));
        tick(&mut app);

        let native = dir.join("Rewired.lemon");
        assert!(app.save_to_result(native.clone()));
        let reopened = open(native);
        assert_eq!(routes(&reopened), routes(&app));
        let saved = members(&reopened.state.session, 2, 0).unwrap();
        assert_eq!((saved[0].id, saved[1].id, saved[1].state.as_slice()), (list[0].id, list[1].id, &opaque[..]));
        assert_eq!(render(&reopened), ([0.0; 512], [0.0; 512]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(feature = "stock-limiter")]
    #[test]
    fn a_preserved_patcher_sidechain_uses_the_chosen_mixer_track_after_repair_and_reopen() {
        use AudioEndpoint::{InputAux, MemberAux};
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_engine::effects::dynamics::{COMP_REL, COMP_RATIO, COMP_THRES, LIM_ATT};

        let dir = std::env::temp_dir().join(format!("lemon-patcher-external-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut project = crate::projects::test_project();
        for (i, (name, level)) in [("Main signal", 0.25), ("Key generator", 0.95), ("Quiet key", 0.0)].into_iter().enumerate() {
            project.mixer[i + 1].name = Some(name.into());
            let path = dir.join(format!("{name}.wav"));
            let audio = (0..24_000).flat_map(|frame| {
                let sample = level * (std::f32::consts::TAU * frame as f32 / 96.0).sin();
                [sample, sample]
            }).collect::<Vec<_>>();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), 48_000, &audio).unwrap();
            project.channels[i].sample_path = Some(path.to_string_lossy().into_owned());
            project.patterns[0].notes.push(os_model::Note { length: 96, ..os_model::Note::step(i as u16, 0) });
            if i > 0 {
                project.mixer[i + 1].routes = vec![1];
                project.mixer[i + 1].send_levels = vec![(1, 0.0)];
            }
        }
        let mut state = lemon_limiter::params::default_state();
        for (param, value) in [(COMP_THRES, 170), (COMP_RATIO, 1000), (COMP_REL, 2500), (LIM_ATT, 0)] {
            lemon_limiter::params::set_field(&mut state, param + 1, value);
        }
        state[lemon_limiter::params::SIDECHAIN_BYTE] = 1;
        let raw = patcher_fixture(
            &[("Fruity Limiter", "Keyed limiter", &state)],
            &[(1003, 1000, 0.125), (1012, 1018, 1.0), (1001, 1004, 1.0)],
            Some((0, 1012)), false, &[(1018, "7 Sidechain")],
        );
        project.mixer[1].slots[0] = Some(SlotPlugin {
            id: Id::NONE, name: os_flp::patcher::PATCHER.into(), state: raw.clone(),
        });
        let flp = dir.join("External key.flp");
        let mut seed = App::new(None);
        seed.state.session.project = crate::locked::Locked::new(project);
        assert!(seed.save_to_result(flp.clone()));
        let open = |path| {
            let mut app = App::new(None);
            app.state.session.plugins.effects = crate::plugins::builtin_effects();
            app.state.session.plugins.set_rate(48_000);
            app.open(path);
            tick(&mut app);
            app
        };
        let mut app = open(flp);
        let original = app.state.session.project.mixer[1].slots[0].clone().unwrap();
        assert_eq!((&original.name[..], original.state.as_slice()), (os_flp::patcher::PATCHER, raw.as_slice()));
        assert!(app.state.message.as_deref().is_some_and(|message| message.contains("Reconnect Patcher sidechain")));
        let unresolved = dir.join("Unresolved.lemon");
        assert!(app.save_to_result(unresolved.clone()));
        app = open(unresolved);
        assert_eq!(app.state.session.project.mixer[1].slots[0], Some(original.clone()));
        crate::mixer::select(&mut app.state, 1, false);
        let popup = crate::mixer::slot_menu(&app, 0, 0.0, 0.0);
        let repair = popup.items.iter().find(|item| item.label == "Reconnect Patcher sidechain").unwrap();
        assert!(repair.children.iter().any(|item| item.label == "Imported input · 7 Sidechain"));
        assert!(repair.children.iter().any(|item| item.label == "3 · Quiet key" && item.enabled));
        let choose = repair.children.iter().find(|item| item.label == "2 · Key generator" && item.enabled).unwrap().cmd.clone();
        assert!(crate::playlist::run(&mut app, choose).is_none());
        tick(&mut app);
        assert_eq!(app.state.container.panel, Panel::Audio);
        let connected = AudioRoute { from: InputAux(0), to: MemberAux(1, 0), gain: 1.0 };
        let routes = audio_routes(&app.state.session, 1, 0).unwrap();
        assert!(routes.contains(&connected));
        assert_eq!(crate::effect_ports::slot_input_ports(&app.state.session.project, 1, 0), (0, 1, Vec::new()));

        let render = |app: &App| {
            let session = &app.state.session;
            let effects = session.plugins.effects();
            for (_, _, effect) in &effects {
                effect.lock().unwrap().reset_fx();
            }
            let mut engine = Engine::new(&session.project, &mut SampleLibrary::default(), 48_000, PlayMode::Pattern(1));
            crate::effect_ports::attach_effects(&mut engine, &session.project, effects);
            engine.render_all(512)[8192..16_384].to_vec()
        };
        let ducked = render(&app);
        let peak = |samples: &[f32]| samples.iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        assert!(crate::playlist::run(&mut app, Cmd::Mixer(MCmd::SlotSidechain(0, 2))).is_none());
        tick(&mut app);
        let quiet = render(&app);
        eprintln!("Repaired Patcher speaker peak {} with active key, {} with quiet key", peak(&ducked), peak(&quiet));
        assert!(peak(&ducked) > 1e-4 && peak(&ducked) < 0.5 * peak(&quiet), "selected key {} vs quiet key {}", peak(&ducked), peak(&quiet));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Sidechain input"));
        tick(&mut app);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Reconnect Patcher sidechain"));
        tick(&mut app);
        assert_eq!(app.state.session.project.mixer[1].slots[0], Some(original));
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Reconnect Patcher sidechain"));
        tick(&mut app);
        assert_eq!(render(&app), ducked);

        let source = app.state.session.project.mixer[2].id.0;
        let move_track = crate::control::command::Command::MoveTrack { track: source, to: 4 };
        crate::control_ui::command(&mut app.state, move_track.name(), None, vec![move_track]).unwrap();
        tick(&mut app);
        assert_eq!(crate::effect_ports::slot_input_ports(&app.state.session.project, 1, 0), (0, 2, Vec::new()));
        assert_eq!(render(&app), ducked);
        let native = dir.join("Repaired.lemon");
        assert!(app.save_to_result(native.clone()));
        let reopened = open(native);
        assert_eq!(audio_routes(&reopened.state.session, 1, 0), Some(routes));
        assert_eq!(crate::effect_ports::slot_input_ports(&reopened.state.session.project, 1, 0), (0, 2, Vec::new()));
        assert_eq!(render(&reopened), ducked);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(feature = "stock-limiter")]
    #[test]
    fn imported_patcher_sidechain_ducks_and_survives_project_reopen() {
        use AudioEndpoint::{Input, MemberAux};
        use os_engine::{HostedEffect, effects::dynamics::{COMP_REL, COMP_RATIO, COMP_THRES, LIM_ATT}};

        let mut state = lemon_limiter::params::default_state();
        for (param, value) in [(COMP_THRES, 170), (COMP_RATIO, 1000), (COMP_REL, 2500), (LIM_ATT, 0)] {
            lemon_limiter::params::set_field(&mut state, param + 1, value);
        }
        state[lemon_limiter::params::SIDECHAIN_BYTE] = 1;
        let patch = patcher_state_with_key(
            &[("Fruity Limiter", "Keyed limiter", &state)],
            &[(1003, 1000, 0.125), (1012, 1000, 1.0), (1001, 1004, 1.0)],
            Some((0, 1012)),
        );
        let dir = std::env::temp_dir().join(format!("lemon-patcher-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let flp = dir.join("Extra input.flp");
        let mut seed = App::new(None);
        seed.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        let slot = &mut seed.state.session.project.get_mut().mixer[2].slots[0];
        *slot = Some(SlotPlugin { id: Id::NONE, name: os_flp::patcher::PATCHER.into(), state: patch });
        seed.save_to(flp.clone());
        let open = |path| {
            let mut app = App::new(None);
            app.state.session.plugins.effects = crate::plugins::builtin_effects();
            app.state.session.plugins.set_rate(48_000);
            app.open(path);
            tick(&mut app);
            app
        };
        let mut a = open(flp.clone());
        assert_eq!(a.state.session.path.as_deref(), Some(flp.as_path()));
        let port = MemberAux(1, 0);
        let cable = AudioRoute { from: Input, to: port, gain: 1.0 };
        let routes = audio_routes(&a.state.session, 2, 0).expect("imported Patcher audio graph");
        assert!(routes.contains(&cable));
        let rms = |app: &App| {
            let mut chain = app.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap();
            chain.reset_fx();
            let (mut left, mut right) = ([0.0_f32; 512], [0.0_f32; 512]);
            for block in 0..32 {
                for (i, (l, r)) in left.iter_mut().zip(&mut right).enumerate() {
                    *l = 0.9 * (std::f32::consts::TAU * (block * 512 + i) as f32 / 96.0).sin();
                    *r = *l;
                }
                chain.process_fx(48_000, &mut left, &mut right);
            }
            (left.iter().map(|v| v * v).sum::<f32>() / left.len() as f32).sqrt()
        };
        let ducked = rms(&a);
        let owner = container_id(&mut a.state, 2, 0).unwrap();
        assert!(edit_audio_route(&mut a.state, owner, Input, port, None).is_none());
        tick(&mut a);
        let unkeyed = rms(&a);
        eprintln!("Imported Patcher Limiter RMS with and without key audio {ducked}, {unkeyed}");
        assert!(ducked > 1e-4 && unkeyed > 2.0 * ducked, "ducked {ducked}, unkeyed {unkeyed}");
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Container audio routing"));
        tick(&mut a);
        assert!((rms(&a) - ducked).abs() < 1e-6);
        let path = dir.join("Keyed limiter.lemon");
        a.save_to(path.clone());
        let back = open(path.clone());
        assert_eq!(back.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(audio_routes(&back.state.session, 2, 0), Some(routes));
        assert!((rms(&back) - ducked).abs() < 1e-6);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(feature = "stock-trio")]
    #[test]
    fn an_imported_patcher_instrument_plays_its_note_cables_after_reopen() {
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::{ChannelKind, Note};

        let raw = lemon_3x_osc::params::default_state();
        let nodes = [("3x Osc", "Played oscillator", raw.as_slice()), ("3x Osc", "Idle oscillator", raw.as_slice())];
        let patch = patcher_fixture(&nodes, &[(1003, 1000, 1.0), (1001, 1004, 0.5), (1001, 1007, 0.5)], None, true, &[]);
        let dir = std::env::temp_dir().join(format!("lemon-patcher-instrument-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let flp = dir.join("Instrument patch.flp");
        let mut seed = App::new(None);
        let mut project = crate::projects::test_project();
        project.channels[0].kind = ChannelKind::Plugin;
        project.channels[0].plugin = Some(os_flp::patcher::PATCHER.into());
        project.channels[0].name = Some("Parallel oscillators".into());
        project.channels[0].plugin_state = Some(patch);
        project.patterns[0].notes.push(Note { length: 96, key: 69, ..Note::step(0, 0) });
        seed.state.session.project = crate::locked::Locked::new(project);
        seed.save_to(flp.clone());
        let open = |path| {
            let mut app = App::new(None);
            app.state.session.plugins.available = crate::plugins::builtin();
            app.state.session.plugins.set_rate(48_000);
            app.open(path);
            ticks(&mut app);
            app
        };
        let mut a = open(flp.clone());
        assert_eq!(a.state.session.path.as_deref(), Some(flp.as_path()));
        assert_eq!(a.state.session.project.channels[0].name.as_deref(), Some("Parallel oscillators"));
        let list = members(&a.state.session, 0, CHANNEL).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|m| m.instrument && m.name == crate::osc3::LEMON_TRIO));
        assert_eq!(note_inputs(&a.state.session, 0), Some(vec![1]));
        let render = |app: &App| {
            let s = &app.state.session;
            let instruments = s.plugins.instruments();
            for (_, plugin) in &instruments {
                plugin.lock().unwrap().reset();
            }
            let mut library = SampleLibrary::new(None);
            let mut engine = Engine::with_instruments(&s.project, &mut library, 48_000, PlayMode::Pattern(1), &instruments);
            engine.render_all(512)
        };
        let before = render(&a);
        assert!(before.iter().any(|v| v.abs() > 0.05));
        show(&mut a.state, 0, CHANNEL);
        a.container_act(CAct::ToggleNoteInput(1));
        ticks(&mut a);
        assert!(render(&a).iter().all(|&v| v == 0.0));
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Container note inputs"));
        ticks(&mut a);
        assert_eq!(render(&a), before);
        let lemon = dir.join("Instrument patch.lemon");
        a.save_to(lemon.clone());
        let back = open(lemon.clone());
        assert_eq!(back.state.session.path.as_deref(), Some(lemon.as_path()));
        assert_eq!(note_inputs(&back.state.session, 0), Some(vec![1]));
        assert_eq!(render(&back), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // spec: plugins/patcher/README.md "3.3 Patcherize (slot menu, channel menu)" (Shift+drop), "2.8 Presets and Patcherize"

    /// Wrap all in container: the track's two hosted effects become one container in the slot the command was used on,
    /// with their levels; the other slot is emptied; the chain plays the slot; one undo puts both slots and their
    /// instances back. Wrap in container on one slot does the same for that slot only.
    #[test]
    fn wrap_the_tracks_effects_in_a_container() {
        let (mut a, first, second) = two_effects();
        if let Some(m) = crate::mixer::track_mut(&mut a.state.session, 2) {
            m.slot_mix[1] = 0.5;
        }
        // The slot's name and colour go with the container; the emptied slot's go.
        crate::mixer::set_slot_label(&mut a.state.session, 2, 1, Some("Echo".into()));
        crate::mixer::set_slot_color(&mut a.state.session, 2, 0, Some(os_model::Rgb { r: 1, g: 2, b: 3 }));
        let menu = crate::mixer::slot_menu(&a, 1, 0.0, 0.0);
        let item = |label: &str| menu.items.iter().find(|i| i.label == label).unwrap().clone();
        assert!(item(WRAP).enabled && item(WRAP_ALL).enabled);
        assert_eq!(item(WRAP_ALL).cmd, Cmd::Mixer(MCmd::Wrap(1, true)));
        crate::playlist::run(&mut a, item(WRAP_ALL).cmd);
        tick(&mut a);
        let t = crate::mixer::track(&a.state.session, 2).unwrap();
        assert!(t.slots[0].is_none(), "the other slot is emptied");
        assert_eq!(t.slots[1].as_ref().map(|p| p.name.as_str()), Some(CONTAINER));
        assert_eq!((t.slot_mix[1], t.slot_on[1]), (1.0, true));
        assert_eq!(crate::mixer::slot_names_of(&a.state.session.project).get(&(2, 1)).map(String::as_str), Some("Echo"));
        assert!(crate::mixer::slot_colors_of(&a.state.session.project).is_empty());
        let list = members(&a.state.session, 2, 1).unwrap();
        assert_eq!(names(&a, 1), [first.clone(), second.clone()]);
        assert_eq!((list[0].id, list[1].id), (1, 2));
        assert_eq!((list[0].wet, list[0].dry), (1.0, 0.0));
        assert!((list[1].wet - 0.5).abs() < 1e-6 && (list[1].dry - 0.5).abs() < 1e-6);
        assert!(!a.state.session.plugins.hosted.contains_key(&fx_key(2, 0)) && !a.state.session.plugins.hosted.contains_key(&fx_key(2, 1)));
        let live = &a.state.session.plugins.containers[&fx_key(2, 1)];
        assert_eq!(live.fx.lock().unwrap().members.len(), 2);
        assert!(live.keys.iter().all(|k| k.is_some_and(|k| k >= MEMBER_KEY && a.state.session.plugins.hosted.contains_key(&k))), "members hosted under their own keys");
        assert_eq!(a.state.session.plugins.effects().iter().filter(|e| (e.0, e.1) == (2, 1)).count(), 1, "the chain plays the slot");
        assert_eq!(a.state.session.plugins.effects().len(), 1, "the members are not slots");
        // The slot menu lists the members.
        let menu = crate::mixer::slot_menu(&a, 1, 0.0, 0.0);
        let list = menu.items.iter().find(|i| i.label == "Container").expect("the list");
        assert_eq!(list.children[1].label, format!("2. {second} (wet 50%, dry 50%)"));

        // Undo: both slots and their instances come back; the members go.
        crate::history_ui::undo(&mut a.state);
        tick(&mut a);
        let t = crate::mixer::track(&a.state.session, 2).unwrap();
        assert!(t.slots[0].is_some() && t.slots[1].as_ref().is_some_and(|p| p.name != CONTAINER));
        assert_eq!(t.slot_mix[1], 0.5);
        assert!(a.state.session.plugins.containers.is_empty());
        assert!(a.state.session.plugins.hosted.contains_key(&fx_key(2, 0)) && a.state.session.plugins.hosted.contains_key(&fx_key(2, 1)));
        assert!(a.state.session.plugins.hosted.range(MEMBER_KEY..).next().is_none());

        // Wrap in container: that slot only.
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, false)));
        tick(&mut a);
        let t = crate::mixer::track(&a.state.session, 2).unwrap();
        assert_eq!(t.slots[0].as_ref().map(|p| p.name.as_str()), Some(CONTAINER));
        assert!(t.slots[1].as_ref().is_some_and(|p| p.name != CONTAINER));
        assert_eq!(members(&a.state.session, 2, 0).map(|m| m.len()), Some(1));
        assert!(a.state.session.plugins.hosted.contains_key(&fx_key(2, 1)) && a.state.session.plugins.containers.contains_key(&fx_key(2, 0)));
        // Wrap all then takes the container's member and the other effect.
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        assert_eq!(names(&a, 0), [first, second]);
        assert!(crate::mixer::track(&a.state.session, 2).unwrap().slots[1].is_none());
    }

    /// A member's wet and dry: the list's Wet: …% ▸ and Dry: …% ▸ Enter value... open the value box in percent; each
    /// typed value is one undo step; the chain takes the levels and keeps its instances.
    #[test]
    fn a_members_wet_and_dry() {
        use crate::typein::Target;
        use crate::typein_ui::accept;
        use crate::typein_ui::text;
        let (mut a, _, second) = two_effects();
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        let keys = a.state.session.plugins.containers[&fx_key(2, 0)].keys.clone();
        let ops = &menu_of(&mut a, 1);
        let (wet, dry) = (Target::Member(2, 0, 2, true), Target::Member(2, 0, 2, false));
        assert_eq!((ops[1].label.as_ref(), cmd_of(&ops[1].children, "Enter value...")), ("Wet: 100%", Cmd::TypeIn(wet)));
        assert_eq!((ops[2].label.as_ref(), cmd_of(&ops[2].children, "Enter value...")), ("Dry: 0%", Cmd::TypeIn(dry)));
        assert_eq!(text(&a.state, wet, false), "100%");
        assert_eq!(crate::typein_ui::caption(&a.state, dry), format!("Value for {} - {second} dry", crate::mixer::name(&a.state.session, 2)));
        accept(&mut a.state, wet, false, "60");
        accept(&mut a.state, dry, false, "40%");
        tick(&mut a);
        let m = &members(&a.state.session, 2, 0).unwrap()[1];
        assert!((m.wet - 0.6).abs() < 1e-6 && (m.dry - 0.4).abs() < 1e-6);
        let live = &a.state.session.plugins.containers[&fx_key(2, 0)];
        assert_eq!(live.keys, keys, "the instances are kept");
        let c = live.fx.lock().unwrap();
        assert!((c.members[1].wet - 0.6).abs() < 1e-6 && (c.members[1].dry - 0.4).abs() < 1e-6, "the chain plays the levels");
        drop(c);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(LEVEL));
        tick(&mut a);
        assert_eq!(members(&a.state.session, 2, 0).unwrap()[1].dry, 0.0);
        assert_eq!(a.state.session.plugins.containers[&fx_key(2, 0)].fx.lock().unwrap().members[1].dry, 0.0);
        assert_eq!(a.state.session.plugins.containers[&fx_key(2, 0)].keys, keys);
    }

    /// A member window's menu has a slot effect's entries (no Piano roll, no channel column): Replace ▸ puts another
    /// effect in the member's place, keeping its id and levels (one undo step); Delete... removes it from the container.
    #[test]
    fn a_member_windows_menu() {
        let (mut a, first, second) = two_effects();
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        a.state.set_knob(KnobId::Member(2, 0, 2, false), 0.25);
        tick(&mut a);
        crate::mixer::select(&mut a.state, 1, false);
        let key = a.state.session.plugins.containers[&fx_key(2, 0)].keys[1].unwrap();
        let mut m = crate::playlist::plugin_window_menu(key, false, 0.0, 0.0);
        crate::playlist::fill_plugin_window_menu(&a.state, key, &mut m);
        assert!(!m.items.iter().any(|i| i.col || i.label == "Piano roll" || i.label == "Route to free mixer track"), "a slot's set");
        let replace = m.items.iter().find(|i| i.label == "Replace").unwrap();
        let lim = replace.children.iter().find(|i| i.label == first).expect("the effects to pick").cmd.clone();
        assert!(matches!(&lim, Cmd::SlotWin(2, c) if matches!(**c, Cmd::Mixer(MCmd::MemberReplace(0, 1, _)))));
        crate::playlist::run(&mut a, lim);
        tick(&mut a);
        assert_eq!(names(&a, 0), [first.clone(), first.clone()]);
        let m2 = members(&a.state.session, 2, 0).unwrap()[1].clone();
        assert_eq!((m2.id, m2.wet, m2.dry), (2, 1.0, 0.25), "its id and levels stay");
        assert_ne!(a.state.session.plugins.containers[&fx_key(2, 0)].keys[1], Some(key), "a new instance");
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(REPLACE));
        tick(&mut a);
        assert_eq!(names(&a, 0), [first.clone(), second]);
        // Delete...: out of the container.
        let key = a.state.session.plugins.containers[&fx_key(2, 0)].keys[1].unwrap();
        let mut m = crate::playlist::plugin_window_menu(key, false, 0.0, 0.0);
        crate::playlist::fill_plugin_window_menu(&a.state, key, &mut m);
        let del = m.items.iter().find(|i| i.label == "Delete...").unwrap().clone();
        assert_eq!(del.cmd, Cmd::SlotWin(2, Box::new(Cmd::Mixer(MCmd::Member(0, 1, Op::Remove)))));
        crate::playlist::run(&mut a, del.cmd);
        tick(&mut a);
        assert_eq!(names(&a, 0), [first]);
    }

    /// A member's window edits and presets are undo steps (spec §4.3): its instance's owner is the id made of its
    /// container's slot's and its own, which finds it again after the list is reordered; a parameter's undo and a
    /// state's undo reach it by that id.
    #[test]
    fn member_edits_and_presets_undo() {
        use crate::control::command::{key_owner, member_owner, owner_key, PluginSide, PLUGIN_PARAMETER, PLUGIN_PRESET};
        let (mut a, _, _) = two_effects();
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, true)));
        tick(&mut a);
        a.params_tick();
        let key = a.state.session.plugins.containers[&fx_key(2, 0)].keys[1].unwrap();
        let slot = crate::mixer::track(&a.state.session, 2).unwrap().slots[0].as_ref().unwrap().id.0;
        let owner = member_owner(slot, 2).unwrap();
        assert_eq!(a.state.session.plugins.hosted[&key].owner.0, owner, "hosted under its owner id");
        assert_eq!((owner_key(&a.state.session, owner), key_owner(&a.state.session, key)), (Some(key), Some(owner)));
        assert_eq!(member_owner(slot, 16), None);
        // Moved to the front: the same owner finds it.
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Member(0, 1, Op::Up)));
        tick(&mut a);
        assert_eq!(owner_key(&a.state.session, owner), Some(key));

        // A value typed in (or a window's gesture: the same step by owner): one step, undone on the instance.
        let id = a.state.session.plugins.param_infos(key)[0].id;
        let before = a.state.session.plugins.param_value(key, id).unwrap();
        let to = if before > 0.5 { 0.1 } else { 0.9 };
        assert!(a.state.session.plugins.hosted[&key].plugin.lock().unwrap().set_param(id, to));
        a.state.session.history.reset();
        crate::control_ui::param_set(&mut a.state, key, 0, Some(before), to);
        assert_eq!(a.state.session.history.newest_done(), Some(PLUGIN_PARAMETER));
        crate::history_ui::undo(&mut a.state);
        a.host_commands();
        assert!((a.state.session.plugins.param_value(key, id).unwrap() - before).abs() < 1e-6, "undone on the member");
        crate::history_ui::redo(&mut a.state);
        a.host_commands();
        assert!((a.state.session.plugins.param_value(key, id).unwrap() - to).abs() < 1e-6);

        // A preset: the state and the preset shown before it come back on the member (its window's Presets box names
        // the preset); no name is touched.
        let shown = std::path::PathBuf::from("C:/x/Before.fst");
        let side = PluginSide { state: a.state.session.plugins.state(key).unwrap(), preset: Some(shown.clone()), name: None, fill: 0 };
        let names = crate::mixer::slot_names_of(&a.state.session.project).clone();
        crate::control::state_edit(&mut a.state.session, key, PLUGIN_PRESET, side);
        assert_eq!(a.state.session.history.newest_done(), Some(PLUGIN_PRESET));
        assert_eq!(a.state.session.plugins.presets.get(&key), None);
        crate::history_ui::undo(&mut a.state);
        a.host_commands();
        assert_eq!(a.state.session.plugins.presets.get(&key), Some(&shown), "the state went back into the member");
        crate::history_ui::redo(&mut a.state);
        a.host_commands();
        assert_eq!(a.state.session.plugins.presets.get(&key), None, "and the redo takes the preset away again");
        assert_eq!(crate::mixer::slot_names_of(&a.state.session.project), names);
    }

    /// Wrap in container on a slot whose own mix a clip drives keeps the slot's switch and mix (the clip goes on
    /// blending the effect), the effect starting at wet 100 %, dry 0 %; without one, the mix moves into the member.
    #[test]
    fn a_driven_slot_mix_stays_on_the_slot() {
        let (mut a, _, _) = two_effects();
        if let Some(m) = crate::mixer::track_mut(&mut a.state.session, 2) {
            (m.slot_mix[0], m.slot_mix[1]) = (0.5, 0.5);
        }
        crate::playlist::run(&mut a, Cmd::CreateAutomation(target::slot(2, 1, target::SLOT_MIX), "Mix".into(), 0.5));
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(1, false)));
        crate::playlist::run(&mut a, Cmd::Mixer(MCmd::Wrap(0, false)));
        tick(&mut a);
        let t = crate::mixer::track(&a.state.session, 2).unwrap();
        assert_eq!((t.slot_mix[1], t.slot_mix[0]), (0.5, 1.0));
        assert_eq!(members(&a.state.session, 2, 1).map(|l| (l[0].wet, l[0].dry)), Some((1.0, 0.0)));
        assert!(members(&a.state.session, 2, 0).is_some_and(|l| (l[0].wet - 0.5).abs() < 1e-6 && (l[0].dry - 0.5).abs() < 1e-6));
    }

    /// The container dropped on a slot with Shift wraps its effect, the same one undo step as the slot menu's Wrap in
    /// container; dropped without Shift (or with Shift on an empty slot) it is an empty container in that slot, else in
    /// the first free one, one step "Add effect".
    #[test]
    fn a_shift_drop_on_a_slot_wraps_its_effect() {
        let (mut a, first, second) = two_effects();
        assert_eq!(a.drop_container_on_slot(Some(0), true).as_deref(), Some("1 effect in a container"));
        tick(&mut a);
        assert_eq!(a.state.session.history.newest_done(), Some(WRAP));
        assert_eq!(names(&a, 0), [first.clone()]);
        assert_eq!(crate::mixer::slot_name(&a.state.session, 2, 1).as_deref(), Some(second.as_str()), "the next slot stays as it is");
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(WRAP));
        tick(&mut a);
        assert!(members(&a.state.session, 2, 0).is_none());
        assert_eq!(crate::mixer::slot_name(&a.state.session, 2, 0).as_deref(), Some(first.as_str()));

        // Without Shift: an empty container in place of the delay.
        a.drop_container_on_slot(Some(1), false);
        tick(&mut a);
        assert_eq!(a.state.session.history.newest_done(), Some("Add effect"));
        assert_eq!(members(&a.state.session, 2, 1), Some(vec![]));
        assert!(a.state.session.plugins.containers.contains_key(&fx_key(2, 1)) && !a.state.session.plugins.hosted.contains_key(&fx_key(2, 1)));
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some("Add effect"));
        tick(&mut a);
        assert_eq!(crate::mixer::slot_name(&a.state.session, 2, 1).as_deref(), Some(second.as_str()));
        // Beside the slots, and with Shift on an empty slot: the first free slot, the slot itself.
        a.drop_container_on_slot(None, true);
        a.drop_container_on_slot(Some(5), true);
        assert!(members(&a.state.session, 2, 2).is_some() && members(&a.state.session, 2, 5).is_some());
    }

    /// The container dropped on a channel with Shift wraps its instrument as the channel menu's Wrap in container; a
    /// plain drop on the rack adds a channel holding an empty container.
    #[test]
    fn a_shift_drop_on_a_channel_wraps_its_instrument() {
        let mut a = trio_channel();
        let rows = a.state.session.project.channels.len();
        a.drop_container_on_rack(Some(0), true);
        ticks(&mut a);
        assert_eq!(a.state.session.history.newest_done(), Some(WRAP));
        assert!(is_container_channel(&a.state.session.project.channels[0]));
        assert_eq!(members(&a.state.session, 0, CHANNEL).unwrap()[0].name, crate::osc3::LEMON_TRIO);
        assert_eq!(a.state.session.project.channels.len(), rows);
        a.drop_container_on_rack(Some(0), false);
        ticks(&mut a);
        assert_eq!(a.state.session.history.newest_done(), Some(crate::history::ADD_CHANNEL));
        assert_eq!(a.state.session.project.channels.len(), rows + 1);
        assert!(is_container_channel(&a.state.session.project.channels[rows]) && members(&a.state.session, rows as u16, CHANNEL) == Some(vec![]));
        assert_eq!(a.state.selected_channel, rows);
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(crate::history::ADD_CHANNEL));
        assert_eq!(a.state.session.project.channels.len(), rows);
    }
}

#[cfg(test)]
mod tests_moved {
    use crate::playlist::{Cmd, PItem};
    use super::*;

    /// The state round-trips; version 1 (no ids) numbers the members; other bytes are not a container.
    #[test]
    fn the_list_is_kept() {
        let m = vec![
            Member { id: 3, instrument: true, uid: "clap:a".into(), name: "A".into(), wet: 1.0, dry: 0.0, state: vec![1, 2, 3],
                cpu: os_model::PluginCpu { threaded: false, smart_disable: true },
                label: Some("Lead".into()),
                color: Some(os_model::Rgb::new(1, 2, 3)),
                icon: Some(crate::icon::ICONS[0].1),
            },
            Member { id: 1, instrument: false, uid: "vst3:b".into(), name: "B".into(), wet: 0.25, dry: 0.75, state: vec![], ..Member::default() },
        ];
        assert_eq!(decode(&encode(&m)), Some(m.clone()));
        assert_eq!(decode(&encode(&[])), Some(vec![]));
        let mut v1 = b"LCNT".to_vec();
        v1.extend(1u32.to_le_bytes());
        v1.extend(1u32.to_le_bytes());
        for f in [&b"clap:a"[..], b"A"] {
            v1.extend((f.len() as u32).to_le_bytes());
            v1.extend(f);
        }
        v1.extend(0.5f32.to_le_bytes());
        v1.extend(0.5f32.to_le_bytes());
        v1.extend(0u32.to_le_bytes());
        assert_eq!(decode(&v1), Some(vec![Member { id: 1, instrument: false, uid: "clap:a".into(), name: "A".into(), wet: 0.5, dry: 0.5, state: vec![], ..Member::default() }]));
        assert_eq!(decode(b"LCNT"), None);
        assert_eq!(decode(&[0; 16]), None);
        assert_eq!(levels(1.0, true), (1.0, 0.0));
        assert_eq!(levels(0.3, false), (0.0, 1.0));
        let (w, d) = levels(0.5, true);
        assert!((w - 0.5).abs() < 1e-6 && (d - 0.5).abs() < 1e-6);
    }

    /// The command of entry `label` of a menu's items.
    fn cmd_of(items: &[PItem], label: &str) -> Cmd {
        items.iter().find(|i| i.label == label).unwrap_or_else(|| panic!("no {label:?}")).cmd.clone()
    }

    /// The first leaf of `items` (and their submenus) labelled `label`.
    fn leaf(items: &[PItem], label: &str) -> Option<Cmd> {
        items.iter().find_map(|i| if i.children.is_empty() { (i.label == label).then(|| i.cmd.clone()) } else { leaf(&i.children, label) })
    }

    /// The original's Patcher state built by hand (spec: plugins/patcher/state.md §1 to §5): `nodes` as (plugin, the
    /// node's own name, its state), node k with id 1002 + 3k, its audio input 1003 + 3k and output 1004 + 3k; Audio
    /// input 1000 and Audio output 1001; then `links` as (to, from, level).
    fn patcher_state(nodes: &[(&str, &str, &[u8])], links: &[(u32, u32, f32)]) -> Vec<u8> {
        let chunk = |id: u32, body: &[u8]| -> Vec<u8> { [&id.to_le_bytes()[..], &(body.len() as u64).to_le_bytes(), body].concat() };
        let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() };
        let words = |w: &[u32]| -> Vec<u8> { w.iter().flat_map(|x| x.to_le_bytes()).collect() };
        let mut b = 4u32.to_le_bytes().to_vec();
        b.extend(chunk(1000, &[0; 64]));
        for (k, &(plugin, name, state)) in nodes.iter().enumerate() {
            let id = 1002 + 3 * k as u32;
            let mut g = chunk(5000, &words(&[2, id, 0, 0, 1, 5, 0, 0, 0, 0]));
            g.extend(chunk(5004, &utf16(plugin)));
            g.extend(chunk(5008, &utf16(plugin)));
            g.extend(chunk(5010, &utf16(name)));
            g.extend(chunk(5005, state));
            g.extend(chunk(5009, &words(&[0, 0, id + 1, 0, os_flp::patcher::AUDIO_IN, 0, 0])));
            g.extend(chunk(5009, &words(&[0, 0, id + 2, 0, os_flp::patcher::AUDIO_OUT, 0, 0])));
            g.extend(chunk(5001, &[]));
            b.extend(chunk(0, &g));
        }
        for (id, name) in [(1000, "Audio input"), (1001, "Audio output")] {
            b.extend(chunk(0, &[chunk(1400, &words(&[id, 0, 0, 7, 2, 0, 0])), chunk(1402, &utf16(name)), chunk(1401, &[])].concat()));
        }
        for &(to, from, level) in links {
            let d = [words(&[to, 0, from, 0]), level.to_le_bytes().to_vec(), words(&[2, 0, 0])].concat();
            b.extend(chunk(0, &[chunk(1300, &d), chunk(1301, &[])].concat()));
        }
        b.extend(chunk(1001, &[]));
        b
    }

    /// The links of a serial chain through `n` nodes of [`patcher_state`], each at `level`.
    fn chain_links(n: u32, level: f32) -> Vec<(u32, u32, f32)> {
        let (input, output) = (|k: u32| 1003 + 3 * k, |k: u32| 1004 + 3 * k);
        let mut l = vec![(if n == 0 { 1001 } else { input(0) }, 1000, level)];
        l.extend((1..n).map(|k| (input(k), output(k - 1), level)));
        if n > 0 {
            l.push((1001, output(n - 1), level));
        }
        l
    }

    // spec: plugins/patcher/state.md "7. What slice 5 can do with this"; plugins/patcher/README.md "4. Implementation slices (proposed, smallest first)" (slice 5)

    // spec: plugins/patcher/README.md "3.3 Patcherize (slot menu, channel menu)" (Shift+drop), "2.8 Presets and Patcherize"
    #[test]
    fn patcher_visual_graph_editor_layouts_drags_nodes_and_resets() {
        use crate::app::Action;
        use crate::container::AudioEndpoint::{Input, Member, Output};
        let mut a = App::new(None);
        a.state.session.plugins.available = crate::plugins::builtin();
        a.state.session.plugins.effects = crate::plugins::builtin_effects();
        a.state.session.plugins.set_rate(48000);
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        let eq = a.state.session.plugins.effects.iter().position(|e| e.desc.name.contains("EQ")).unwrap();
        crate::mixer::select(&mut a.state, 2, false);
        crate::mixer::run(&mut a, crate::mixer::MCmd::AddEffect(0, eq));
        crate::mixer::run(&mut a, crate::mixer::MCmd::AddEffect(1, eq));
        a.plugin_tick();
        crate::mixer::run(&mut a, crate::mixer::MCmd::Wrap(0, true));
        a.plugin_tick();

        show(&mut a.state, 2, 0);
        a.container_act(CAct::Panel(Panel::Audio));
        a.paint(&mut canvas, None);

        // Verify topological left-to-right layout: Input.x < Member(1).x < Member(2).x < Output.x
        let hit = |app: &App, ep| app.hits.iter().rev().find(|h| h.action == Action::Container(CAct::GraphNode(ep))).unwrap().rect;
        let r_in = hit(&a, Input);
        let r_m1 = hit(&a, Member(1));
        let r_m2 = hit(&a, Member(2));
        let r_out = hit(&a, Output);
        assert!(r_in.x < r_m1.x && r_m1.x < r_m2.x && r_m2.x < r_out.x, "serial chain flows left to right");

        // Drag Member(1) downward and to the right on the 2D canvas.
        a.mouse_move(r_m1.cx(), r_m1.cy());
        a.mouse_down();
        a.mouse_move(r_m1.cx() + 30.0, r_m1.cy() + 55.0);
        a.mouse_up();
        a.paint(&mut canvas, None);
        let moved = hit(&a, Member(1));
        assert!((moved.x - (r_m1.x + 30.0)).abs() < 2.0, "node X moved freely");
        assert!((moved.y - (r_m1.y + 55.0)).abs() < 2.0, "node Y moved freely");

        // Right-clicking a member node on the graph opens its member context menu.
        assert!(a.container_right(&Action::Container(CAct::GraphNode(Member(1)))));
        let popup = a.state.playlist.popup.take().expect("member menu from graph node");
        assert!(popup.items.iter().any(|i| i.label == "Open editor"));

        // Double-clicking a member node on the graph opens its plugin editor (clears graph_click, does not start a drag).
        a.drag = None;
        a.container_act(CAct::GraphNode(Member(1)));
        a.drag = None;
        a.container_act(CAct::GraphNode(Member(1)));
        assert!(a.drag.is_none() && a.graph_click.is_none(), "double-click dispatched open instead of drag");
        #[cfg(plugin_windows)]
        {
            let mk = member_key(&a.state.session, place_key(2, 0), 1).expect("member 1 hosted");
            assert!(
                a.state.z.last() == Some(&crate::app::Win::Hosted(mk)) || a.state.message.is_some(),
                "double-click attempted to open member editor"
            );
        }

        // Auto layout snaps nodes back to clean topological defaults.
        a.container_act(CAct::AutoLayout);
        a.paint(&mut canvas, None);
        let reset = hit(&a, Member(1));
        assert!((reset.x - r_m1.x).abs() < 1.0 && (reset.y - r_m1.y).abs() < 1.0, "Auto layout restored node position");
    }
}
