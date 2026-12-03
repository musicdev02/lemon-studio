// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::path::{Path, PathBuf};

use os_engine::effects::control_surface::{self, Control, ControlKind, Surface};

use crate::app::{App, Drag, State, Win};
use crate::control::command::Command;
use crate::edit::automation::{surface_slot, surface_output_links, SurfaceLayout};
use crate::mixer::MCmd;
use crate::playlist::{Cmd, EditTarget, Mark, PItem, Popup};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    Name,
    Level,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Act {
    Level(u32, usize),
    Menu(u32, usize),
    Add(u32),
    AddXy(u32),
    Presets(u32),
    Rows,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PresetAction {
    Open,
    Save,
    Load(PathBuf),
}

const PRESET_ID: &str = "lemon-control-surface";

#[derive(Default)]
pub struct Editor {
    pub owner: u32,
    pub pos: (f32, f32),
    pub focus: usize,
    pub scroll: f32,
    placed: bool,
    heard: Option<crate::transport::SurfaceFrame>,
}

pub fn heard(s: &State) -> Option<&control_surface::Levels> {
    let frame = s.control_surface.heard.as_ref()?;
    (frame.owner == s.control_surface.owner && s.session.transport.surface_frame_current(frame.generation)).then_some(&frame.levels)
}

impl App {
    pub fn surface_tick(&mut self) {
        let s = &mut self.state;
        let owner = s.control_surface.owner;
        let visible = s.shown(Win::ControlSurface);
        let surface = visible.then(|| surface_slot(&s.session.project, owner)).flatten()
            .map(|(track, slot)| (owner, s.session.project.mixer[track].index, slot as u8));
        let heard = s.session.transport.surface_frame(surface);
        if heard != s.control_surface.heard {
            s.control_surface.heard = heard;
            if visible {
                self.damage_win(Win::ControlSurface);
            }
        }
    }
}

pub fn read(s: &State, owner: u32) -> Option<Surface> {
    let (track, slot) = surface_slot(&s.session.project, owner)?;
    Surface::from_state(&s.session.project.mixer[track].slots[slot].as_ref()?.state)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuilderAction {
    Create(u32),
    Open(u32),
}

/// Entry from Tools on all menu bars. Existing surfaces can be opened without changing which mixer track is selected.
pub fn builder(s: &mut State, (x, y): (f32, f32)) {
    crate::control_ui::settle_ids(s);
    let command = |action| Cmd::Mixer(MCmd::ControlBuilder(action));
    let max = crate::mixer::max_insert(&s.session.project);
    let tracks = &s.session.project.mixer;
    let available = || tracks.iter().filter(|track| track.index <= max && track.slots.iter().any(Option::is_none));
    let new_track = available().find(|track| track.index == s.selected_mixer).or_else(|| available().next());
    let mut items = vec![PItem::head("Control Builder")];
    if let Some(track) = new_track {
        let label = crate::mixer::name(&s.session, track.index);
        items.push(PItem::new(format!("New surface on {label}"), command(BuilderAction::Create(track.id.0))));
    } else {
        items.push(PItem::new("No empty mixer slots", Cmd::Nothing).off());
    }
    let mut surfaces = tracks.iter().filter(|track| track.index <= max).flat_map(|track| {
        track.slots.iter().enumerate().filter_map(move |(slot, effect)| {
            effect.as_ref().filter(|effect| effect.name == control_surface::NAME).map(|effect| (track.index, slot, effect.id.0))
        })
    }).peekable();
    if surfaces.peek().is_some() {
        items.push(PItem::sep());
    }
    for (track, slot, owner) in surfaces {
        let label = crate::mixer::name(&s.session, track);
        let name = crate::mixer::slot_name(&s.session, track, slot as u8).unwrap_or_else(|| control_surface::NAME.into());
        items.push(PItem::new(format!("{label} · Slot {} · {name}", slot + 1), command(BuilderAction::Open(owner)))
            .mark(Mark::Check(current(s, owner))));
    }
    s.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
}

pub fn run_builder(s: &mut State, action: BuilderAction) -> Option<String> {
    match action {
        BuilderAction::Create(track) => add_on(s, track),
        BuilderAction::Open(owner) => (!show(s, owner)).then(|| "The Control Surface is unavailable".into()),
    }
}

/// Add a surface to the selected mixer track and open its controls.
pub fn add(s: &mut State) -> Option<String> {
    crate::control_ui::settle_ids(s);
    let track = crate::edit::mixer::track(&s.session, s.selected_mixer)?;
    add_on(s, track.id.0)
}

fn add_on(s: &mut State, track: u32) -> Option<String> {
    // Leaving the slot unset uses the first empty slot at the time the command runs.
    let command = Command::AddEffect { track, slot: None, plugin: control_surface::NAME.into() };
    match crate::control_ui::command(s, "Add Control Surface", None, vec![command]) {
        Ok(results) => {
            let owner = results.first().and_then(|result| result["slot"].as_u64())?;
            show(s, owner as u32);
            None
        }
        Err(message) => Some(message),
    }
}

/// Open the surface editor. Returns false for an ordinary effect.
pub fn open(s: &mut State, slot: u8) -> bool {
    let track = s.selected_mixer;
    let is_surface = crate::edit::mixer::track(&s.session, track)
        .and_then(|track| track.slots.get(usize::from(slot))).and_then(Option::as_ref)
        .is_some_and(|effect| effect.name == control_surface::NAME);
    if !is_surface {
        return false;
    }
    crate::control_ui::settle_ids(s);
    if let Some(owner) = owner_at(s, slot) {
        show(s, owner);
    }
    true
}

fn show(s: &mut State, owner: u32) -> bool {
    let Some(surface) = read(s, owner) else {
        s.message = Some("Unsupported Control Surface state".into());
        return false;
    };
    if !s.control_surface.placed {
        let work = s.work_rect();
        let (w, h) = crate::views::control_surface::size(&surface, work.h);
        s.control_surface.pos = ((work.cx() - w / 2.0).max(work.x).round(), (work.cy() - h / 2.0).max(work.y).round());
        s.control_surface.placed = true;
    }
    if s.control_surface.owner != owner {
        s.session.transport.surface_press().release();
    }
    if s.control_surface.owner != owner || surface.get(s.control_surface.focus).is_none() {
        s.control_surface.focus = surface.controls().first().map_or(0, |c| usize::from(c.id));
        s.control_surface.scroll = 0.0;
    }
    s.control_surface.owner = owner;
    s.raise(Win::ControlSurface);
    true
}

fn current(s: &State, owner: u32) -> bool {
    s.shown(Win::ControlSurface) && s.control_surface.owner == owner
}

pub fn owner_at(s: &State, slot: u8) -> Option<u32> {
    let plugin = crate::edit::mixer::track(&s.session, s.selected_mixer)?.slots.get(usize::from(slot))?.as_ref()?;
    (plugin.name == control_surface::NAME && plugin.id.0 != 0).then_some(plugin.id.0)
}

fn preset_command(owner: u32, action: PresetAction) -> Cmd {
    Cmd::Mixer(MCmd::SurfacePreset(owner, action))
}

pub fn preset_rows(owner: u32) -> Vec<PItem> {
    let mut rows: Vec<_> = crate::presets::user(control_surface::NAME).into_iter()
        .map(|preset| PItem::new(preset.name, preset_command(owner, PresetAction::Load(preset.path))))
        .collect();
    if rows.is_empty() {
        rows.push(PItem::new("(no presets)", Cmd::Nothing).off());
    }
    rows
}

fn preset_menu(s: &mut State, owner: u32, (x, y): (f32, f32)) {
    if !current(s, owner) {
        return;
    }
    let mut items = preset_rows(owner);
    items.extend([
        PItem::sep(),
        PItem::new("Open preset...", preset_command(owner, PresetAction::Open)),
        PItem::new("Save preset as...", preset_command(owner, PresetAction::Save)),
    ]);
    s.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
}

pub fn run_preset(app: &mut App, owner: u32, action: PresetAction) -> Option<String> {
    use crate::dialog::Then;
    use crate::filedlg::{FileDlg, Mode};
    use crate::presets::{self, EXT};

    if read(&app.state, owner).is_none() {
        return Some("The Control Surface slot is unavailable".into());
    }
    let (mode, title, then) = match action {
        PresetAction::Open => (Mode::Open, "Open Control Surface preset", Then::OpenSurfacePreset(owner)),
        PresetAction::Save => (Mode::Save, "Save Control Surface preset", Then::SaveSurfacePreset(owner)),
        PresetAction::Load(path) => return Some(load_preset(&mut app.state, owner, &path)),
    };
    let saving = mode == Mode::Save;
    let dir = presets::dir_for(control_surface::NAME)
        .filter(|dir| !saving || std::fs::create_dir_all(dir).is_ok());
    let dlg = FileDlg::new(mode, title, "preset", then)
        .filter("Lemon Studio preset", &[EXT]).start(dir.as_deref());
    app.file_dialog(if saving { dlg.name("New preset.ospreset") } else { dlg });
    None
}

pub fn save_preset(s: &State, owner: u32, path: PathBuf) -> String {
    use crate::presets::{self, Header};

    let Some(surface) = read(s, owner) else { return "The Control Surface slot is unavailable".into() };
    let header = Header { plugin: control_surface::NAME.into(), id: PRESET_ID.into(), format: "native".into(), body: String::new() };
    let path = presets::with_ext(path);
    match presets::save(&path, &header, &surface.state()) {
        Ok(()) => format!("Saved preset {}", presets::shown_name(&path)),
        Err(e) => format!("Preset not saved: {e}"),
    }
}

fn decode_preset(bytes: &[u8]) -> Option<Result<Surface, String>> {
    let (header, state) = crate::presets::decode(bytes)?;
    (header.id == PRESET_ID && header.format == "native").then(|| {
        Surface::from_state(state).filter(|_| header.body.is_empty())
            .ok_or_else(|| "Invalid Control Surface preset".into())
    })
}

fn apply_preset(s: &mut State, owner: u32, surface: Surface) -> Result<u64, String> {
    let edit = SurfaceLayout::ApplyPreset { state: surface.state() };
    let command = Command::EditSurfaceLayout { owner, edit };
    let results = crate::control_ui::command(s, command.name(), None, vec![command])?;
    if current(s, owner) {
        reveal_focus(s);
    }
    Ok(results[0]["disconnected"].as_u64().unwrap_or(0))
}

pub fn load_preset(s: &mut State, owner: u32, path: &Path) -> String {
    let preset = crate::presets::read(path).and_then(|bytes|
        decode_preset(&bytes).ok_or_else(|| "Choose a Control Surface preset".to_owned())?
    );
    preset_status(path, preset.and_then(|surface| apply_preset(s, owner, surface)))
}

fn preset_status(path: &Path, result: Result<u64, String>) -> String {
    let name = crate::presets::shown_name(path);
    match result {
        Ok(0) => format!("Preset: {name}"),
        Ok(1) => format!("Preset: {name} · Disconnected 1 controller link"),
        Ok(n) => format!("Preset: {name} · Disconnected {n} controller links"),
        Err(e) => e,
    }
}

/// A native surface preset dropped on an existing surface, an empty mixer slot or the workspace.
pub fn drop_preset(s: &mut State, path: &Path, win: Option<Win>, slot: Option<u8>) -> Option<String> {
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(crate::presets::EXT)) {
        return None;
    }
    let bytes = crate::presets::read(path).ok()?;
    let preset = match decode_preset(&bytes)? {
        Ok(preset) => preset,
        Err(e) => return Some(e),
    };
    if win == Some(Win::ControlSurface) {
        return Some(preset_status(path, apply_preset(s, s.control_surface.owner, preset)));
    }
    crate::control_ui::settle_ids(s);
    if let Some(owner) = slot.and_then(|slot| owner_at(s, slot)) {
        return Some(preset_status(path, apply_preset(s, owner, preset)));
    }
    let track = crate::edit::mixer::track(&s.session, s.selected_mixer)?;
    let slot = match slot {
        Some(slot) if track.slots[usize::from(slot)].is_some() => return Some("Drop this preset on a Control Surface or an empty mixer slot".into()),
        Some(slot) => slot,
        None => match track.slots.iter().position(Option::is_none) {
            Some(slot) => slot as u8,
            None => return Some("Every slot of this track is in use".into()),
        },
    };
    let command = Command::AddEffect { track: track.id.0, slot: Some(slot), plugin: control_surface::NAME.into() };
    let result = crate::control_ui::command_then(s, "Add Control Surface preset", vec![command], |_, made| {
        let owner = made[0]["slot"].as_u64().unwrap_or(0) as u32;
        let edit = SurfaceLayout::ApplyPreset { state: preset.state() };
        vec![Command::EditSurfaceLayout { owner, edit }]
    });
    if result.is_ok() {
        open(s, slot);
    }
    Some(preset_status(path, result.map(|_| 0)))
}

pub fn focused_row(s: &State, surface: &Surface) -> Option<usize> {
    surface.row(s.control_surface.focus).or_else(|| (!surface.controls().is_empty()).then_some(0))
}

fn reveal_focus(s: &mut State) {
    let Some(surface) = read(s, s.control_surface.owner) else { return };
    let Some(row) = focused_row(s, &surface) else { return };
    s.control_surface.focus = usize::from(surface.controls()[row].id);
    s.control_surface.scroll = crate::views::control_surface::reveal(s, &surface, row);
}

pub(crate) fn release_missing_press(s: &State) -> bool {
    let press = s.session.transport.surface_press();
    let Some((owner, output)) = press.current() else { return false };
    let valid = current(s, owner) && read(s, owner).and_then(|surface| surface.get(usize::from(output)).map(|c| c.kind))
        == Some(ControlKind::Momentary);
    !valid && press.release()
}

fn menu(app: &mut App, owner: u32, output: usize, (x, y): (f32, f32)) {
    let last = app.state.tweaks.first().and_then(|tweak| app.tweak_automation(tweak));
    let s = &mut app.state;
    let Some(surface) = read(s, owner).filter(|_| current(s, owner)) else { return };
    let Some(row) = surface.row(output) else { return };
    s.control_surface.focus = output;
    s.raise(Win::ControlSurface);
    let edit = |field| Cmd::Mixer(MCmd::EditSurfaceControl(owner, output, field));
    let layout = |edit| Cmd::Mixer(MCmd::EditSurfaceLayout(owner, edit));
    let control = &surface.controls()[row];
    let types = ControlKind::ALL.into_iter().filter(|&kind| kind != ControlKind::Xy).map(|kind|
        PItem::new(kind.label(), Cmd::Mixer(MCmd::SetSurfaceKind(owner, output, kind))).mark(Mark::Radio(kind == control.kind))
    ).collect();
    let output = control.id;
    let links: usize = control.outputs().map(|axis| surface_output_links(&s.session.project, owner, axis.id)).sum();
    let remove = match links {
        0 => "Remove control".into(),
        1 => "Remove control and disconnect 1 link".into(),
        n => format!("Remove control and disconnect {n} links"),
    };
    let mut up = PItem::new("Move up", layout(SurfaceLayout::Move { output, earlier: true }));
    up.enabled = row > 0;
    let mut down = PItem::new("Move down", layout(SurfaceLayout::Move { output, earlier: false }));
    down.enabled = row + 1 < surface.controls().len();
    let value_label = if control.kind == ControlKind::Xy { "Set position..." } else { "Set value..." };
    let mut value = PItem::new(value_label, edit(Field::Level));
    value.enabled = control.kind != ControlKind::Momentary;
    let mut items = vec![value, PItem::new("Rename...", edit(Field::Name)).key("F2")];
    if control.kind != ControlKind::Xy {
        items.push(PItem::sub("Control type", types));
    }
    let parameter = |label, output| PItem::new(label, Cmd::Mixer(MCmd::SurfaceParameter(owner, usize::from(output))));
    let routes = |label, output| PItem::sub(label, crate::automation_ui::surface_output_items(s, owner, output, last.as_ref()));
    if let Some(y) = control.y {
        items.push(parameter("X axis automation and MIDI...", output));
        items.push(parameter("Y axis automation and MIDI...", y.id));
        items.push(routes("X output routing", output));
        items.push(routes("Y output routing", y.id));
    } else {
        if control.kind != ControlKind::Momentary {
            items.push(parameter("Automation and MIDI...", output));
        }
        items.push(routes("Output routing", output));
    }
    items.extend([PItem::sep(), up, down, PItem::new(remove, layout(SurfaceLayout::Remove { output }))]);
    s.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
}

pub fn parameter_menu(s: &mut State, owner: u32, output: usize, (x, y): (f32, f32)) {
    let Some((track, slot)) = surface_slot(&s.session.project, owner) else { return };
    let key = crate::plugins::fx_key(s.session.project.mixer[track].index, slot as u8);
    if crate::params_ui::surface_input(s, key, output).is_none() {
        return;
    }
    let create = crate::params_ui::automation(s, key, output);
    let items = crate::params_ui::level_items(s, create, crate::typein::Target::Param(key, output));
    s.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
}

pub fn context(app: &mut App, act: Act, at: (f32, f32)) {
    if let Act::Level(owner, output) | Act::Menu(owner, output) = act {
        menu(app, owner, output, at);
    }
}

pub fn set_kind(s: &mut State, owner: u32, output: usize, kind: ControlKind) -> Option<String> {
    if !current(s, owner) {
        return None;
    }
    let command = Command::SetSurfaceControl { owner, output, name: None, level: None, kind: Some(kind.key().into()), position: None };
    crate::control_ui::command(s, "Change surface control type", None, vec![command]).err()
}

pub fn layout(s: &mut State, owner: u32, edit: SurfaceLayout) -> Option<String> {
    if !current(s, owner) {
        return None;
    }
    let command = Command::EditSurfaceLayout { owner, edit };
    match crate::control_ui::command(s, command.name(), None, vec![command]) {
        Ok(results) => {
            let result = results.first()?;
            if let Some(output) = result["output"].as_u64() {
                s.control_surface.focus = output as usize;
            }
            reveal_focus(s);
            match result["disconnected"].as_u64().unwrap_or(0) {
                0 => None,
                1 => Some("Disconnected 1 controller link".into()),
                n => Some(format!("Disconnected {n} controller links")),
            }
        }
        Err(message) => Some(message),
    }
}

fn insert(s: &mut State, owner: u32, xy: bool) {
    let after = read(s, owner).and_then(|surface| focused_row(s, &surface).map(|row| surface.controls()[row].id));
    let edit = if xy { SurfaceLayout::InsertXy { after } } else { SurfaceLayout::Insert { after } };
    s.message = layout(s, owner, edit);
}

impl App {
    pub fn surface_act(&mut self, act: Act) {
        match act {
            Act::Menu(owner, output) => menu(self, owner, output, self.mouse),
            Act::Add(owner) => insert(&mut self.state, owner, false),
            Act::AddXy(owner) => insert(&mut self.state, owner, true),
            Act::Presets(owner) => preset_menu(&mut self.state, owner, self.mouse),
            Act::Rows => (),
            Act::Level(owner, output) => {
                self.finish_surface_drag();
                let Some(surface) = read(&self.state, owner).filter(|_| current(&self.state, owner)) else { return };
                let Some(control) = surface.get(output) else { return };
                self.state.control_surface.focus = output;
                self.state.raise(Win::ControlSurface);
                match control.kind {
                    ControlKind::Fader => {
                        self.drag = Some(Drag::SurfaceLevel(owner, output));
                        self.surface_drag(self.mouse.0, self.mouse.1);
                    }
                    ControlKind::Knob => {
                        self.drag = Some(Drag::SurfaceKnob { owner, output, y0: self.mouse.1, level: control.level });
                    }
                    ControlKind::Switch => {
                        self.state.message = set_level(&mut self.state, owner, control, 10_000 - control.level, None).err();
                    }
                    ControlKind::Momentary => self.state.session.transport.surface_press().press(owner, control.id),
                    ControlKind::Xy => {
                        self.drag = Some(Drag::SurfaceXy(owner, output));
                        self.surface_drag(self.mouse.0, self.mouse.1);
                    }
                }
            }
        }
        self.invalidate();
    }

    pub fn surface_drag(&mut self, x: f32, y: f32) {
        let (owner, output, kind) = match self.drag {
            Some(Drag::SurfaceLevel(owner, output)) => (owner, output, ControlKind::Fader),
            Some(Drag::SurfaceXy(owner, output)) => (owner, output, ControlKind::Xy),
            Some(Drag::SurfaceKnob { owner, output, .. }) => (owner, output, ControlKind::Knob),
            _ => return,
        };
        let Some(surface) = read(&self.state, owner).filter(|_| current(&self.state, owner)) else {
            self.finish_surface_drag();
            return;
        };
        let Some(row) = surface.row(output).filter(|&row| surface.controls()[row].kind == kind) else {
            self.finish_surface_drag();
            return;
        };
        let control = &surface.controls()[row];
        let run = Some(crate::history::Run::Surface(owner, output));
        let normalized = |at: f32| (at.clamp(0.0, 1.0) * 10_000.0).round() as u16;
        let result = match self.drag {
            Some(Drag::SurfaceKnob { y0, level, .. }) => {
                let level = (f32::from(level) + (y0 - y) * 100.0).clamp(0.0, 10_000.0).round() as u16;
                set_level(&mut self.state, owner, control, level, run)
            }
            Some(Drag::SurfaceXy(..)) => {
                let pad = crate::views::control_surface::slider(&self.state, row).inset(5.0);
                let position = [normalized((x - pad.x) / pad.w), normalized((pad.bottom() - y) / pad.h)];
                set_position(&mut self.state, owner, control, position, run)
            }
            _ => {
                let track = crate::views::control_surface::slider(&self.state, row);
                set_level(&mut self.state, owner, control, normalized((x - track.x) / track.w), run)
            }
        };
        if let Err(message) = result {
            self.finish_surface_drag();
            self.say(message);
        }
        self.damage_win(Win::ControlSurface);
    }

    pub fn finish_surface_drag(&mut self) {
        if self.state.session.transport.surface_press().release() {
            self.damage_win(Win::ControlSurface);
        }
        if let Some(Drag::SurfaceLevel(owner, output) | Drag::SurfaceXy(owner, output) | Drag::SurfaceKnob { owner, output, .. }) = self.drag {
            self.drag = None;
            self.state.session.history.end_run_of(crate::history::Run::Surface(owner, output));
        }
    }
}

fn set_level(s: &mut State, owner: u32, control: &Control, level: u16, run: Option<crate::history::Run>) -> Result<(), String> {
    let level = control.kind.adjust_level(level);
    if level == control.level {
        return Ok(());
    }
    let command = Command::SetSurfaceControl { owner, output: usize::from(control.id), name: None, level: Some(level), kind: None, position: None };
    crate::control_ui::command(s, command.name(), run, vec![command]).map(|_| ())
}

fn set_position(s: &mut State, owner: u32, control: &Control, position: [u16; 2], run: Option<crate::history::Run>) -> Result<(), String> {
    if control.y.is_some_and(|y| [control.level, y.level] == position) {
        return Ok(());
    }
    let command = Command::SetSurfaceControl {
        owner, output: usize::from(control.id), name: None, level: None, kind: None, position: Some(position),
    };
    crate::control_ui::command(s, "Move X/Y pad", run, vec![command]).map(|_| ())
}

pub fn key(s: &mut State, key: &crate::keys::Key, shift: bool) -> bool {
    use crate::keys::{Key, NamedKey};

    let owner = s.control_surface.owner;
    if *key == Key::Named(NamedKey::Escape) {
        s.hide(Win::ControlSurface);
        return true;
    }
    if *key == Key::Named(NamedKey::Insert) {
        insert(s, owner, shift);
        return true;
    }
    let Some(surface) = read(s, owner) else { return false };
    let Some(row) = focused_row(s, &surface) else { return false };
    let control = &surface.controls()[row];
    let output = usize::from(control.id);
    match key {
        Key::Named(NamedKey::Tab | NamedKey::ArrowUp | NamedKey::ArrowDown | NamedKey::Home | NamedKey::End) => {
            let count = surface.controls().len();
            let next = match key {
                Key::Named(NamedKey::ArrowUp) => row.saturating_sub(1),
                Key::Named(NamedKey::ArrowDown) => (row + 1).min(count - 1),
                Key::Named(NamedKey::Home) => 0,
                Key::Named(NamedKey::End) => count - 1,
                _ => (row + if shift { count - 1 } else { 1 }) % count,
            };
            s.control_surface.focus = usize::from(surface.controls()[next].id);
            reveal_focus(s);
        }
        Key::Named(NamedKey::Enter | NamedKey::F2) => {
            reveal_focus(s);
            let r = crate::views::control_surface::slider(s, row);
            let field = if *key == Key::Named(NamedKey::F2) { Field::Name } else { Field::Level };
            edit(s, owner, output, field, (r.x, r.y));
        }
        Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight) if control.kind != ControlKind::Momentary => {
            let right = *key == Key::Named(NamedKey::ArrowRight);
            let level = if control.kind == ControlKind::Switch {
                if right { 10_000 } else { 0 }
            } else {
                let step = if right { 100 } else { -100 };
                (i32::from(control.level) + step).clamp(0, 10_000) as u16
            };
            s.message = set_level(s, owner, control, level, None).err();
        }
        _ => return false,
    }
    true
}

pub fn edit(s: &mut State, owner: u32, output: usize, field: Field, at: (f32, f32)) {
    if !current(s, owner) || read(s, owner).is_none_or(|surface|
        surface.get(output).is_none_or(|control| field == Field::Level && control.kind == ControlKind::Momentary)
    ) {
        return;
    }
    crate::playlist::start_edit(s, EditTarget::SurfaceControl(owner, output, field), at);
    if let Some(edit) = &mut s.playlist.edit {
        edit.sel = true;
    }
}

pub fn level_text(kind: ControlKind, level: u16, y: Option<u16>) -> String {
    if matches!(kind, ControlKind::Switch | ControlKind::Momentary) {
        return String::from(if level == 0 { "Off" } else { "On" });
    }
    let x = f32::from(level) / 100.0;
    if let Some(y) = y {
        return format!("{x:.2}%, {:.2}%", f32::from(y) / 100.0);
    }
    format!("{x:.2}%")
}

pub fn edit_text(s: &State, owner: u32, output: usize, field: Field) -> String {
    let Some(surface) = read(s, owner) else { return String::new() };
    let Some(control) = surface.get(output) else { return String::new() };
    match field {
        Field::Name => control.name.clone(),
        Field::Level => level_text(control.kind, control.level, control.y.map(|axis| axis.level)),
    }
}

pub fn accept(s: &mut State, owner: u32, output: usize, field: Field, text: &str) -> Result<(), String> {
    if field == Field::Name {
        let command = Command::SetSurfaceControl { owner, output, name: Some(text.into()), level: None, kind: None, position: None };
        return crate::control_ui::command(s, command.name(), None, vec![command]).map(|_| ());
    }
    let text = text.trim();
    let surface = read(s, owner).ok_or("the Control Surface slot is gone")?;
    let control = surface.get(output).ok_or("no such surface control")?;
    if control.kind == ControlKind::Momentary {
        return Err("Hold the momentary switch to turn it on".into());
    }
    let percent = |s: &str| s.trim().trim_end_matches('%').trim().parse::<f64>()
        .ok().filter(|value| (0.0..=100.0).contains(value)).map(|value| (value * 100.0).round() as u16);
    if control.kind == ControlKind::Xy {
        let position = text.split_once(',').and_then(|(x, y)| Some([percent(x)?, percent(y)?]))
            .ok_or("Enter X and Y percentages, separated by a comma")?;
        return set_position(s, owner, control, position, None);
    }
    let level = if control.kind == ControlKind::Switch {
        if text.eq_ignore_ascii_case("on") { 10_000 } else if text.eq_ignore_ascii_case("off") { 0 }
        else { return Err("Enter On or Off".into()); }
    } else {
        percent(text).ok_or("Enter a control value from 0% to 100%")?
    };
    set_level(s, owner, control, level, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{test_project, Action, App};
    use crate::keys::{Key, NamedKey};
    use crate::mixer::MHit;
    use os_model::target::TEMPO;

    #[test]
    fn tools_control_builder_creates_reopens_and_applies_linked_control_presets() {
        use crate::dialog::fake;
        use crate::views::menus::{self, TOOLS_MENU};
        use os_model::{Clip, ClipSource};

        let dir = std::env::temp_dir().join(format!("lemon-tools-control-builder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("Input.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&audio).unwrap(), 48_000, &[0.15, 0.2].repeat(48_000)).unwrap();
        let mut app = App::new(None);
        let mut project = test_project();
        project.channels[0].sample_path = Some(audio.to_string_lossy().into_owned());
        let mut arrangement = os_flp::project::default_arrangement();
        arrangement.clips.push(Clip::new(0, 96, 0, ClipSource::Pattern(1)));
        project.arrangements = vec![arrangement];
        app.state.session.project = crate::locked::Locked::new(project);
        app.state.selected_mixer = 2;

        let pick = |app: &mut App, label: &str| {
            let row = app.state.playlist.popup.as_ref().unwrap().items.iter()
                .position(|item| item.enabled && item.label.starts_with(label)).unwrap();
            app.act(Action::PlPopup(row));
        };
        let tools = |app: &mut App| {
            let bar = menus::bar_model(&app.state);
            let row = bar[TOOLS_MENU].rows.iter().find(|row| row.label == "Control Builder").unwrap();
            let (menu, item) = row.pick.filter(|_| row.enabled).expect("the Tools command is enabled");
            app.act(Action::MenuItem(menu, item));
        };
        tools(&mut app);
        pick(&mut app, "New surface on Bus 2");
        assert!(app.state.shown(Win::ControlSurface));
        let owner = owner_at(&app.state, 0).unwrap();
        app.act(Action::ControlSurface(Act::Add(owner)));
        let output = app.state.control_surface.focus;
        assert_eq!(read(&app.state, owner).unwrap().controls().len(), 5);
        let enter = |app: &mut App, label, text: &str| {
            app.act(Action::ControlSurface(Act::Menu(owner, output)));
            pick(app, label);
            app.state.playlist.edit.as_mut().unwrap().text = text.into();
            app.key(&Key::Named(NamedKey::Enter), false, false);
        };
        enter(&mut app, "Rename...", "Breakdown");
        enter(&mut app, "Set value...", "0%");
        app.note_host_tweak(&Action::Fader(0));
        app.act(Action::ControlSurface(Act::Menu(owner, output)));
        pick(&mut app, "Output routing");
        let items = &app.state.playlist.popup.as_ref().unwrap().items;
        let route = items.iter().find(|item| item.label == "Output routing").unwrap().children.iter()
            .position(|item| item.label.starts_with("Link last tweaked")).unwrap();
        app.act(Action::PlPopupSub(route));
        let links = app.state.session.project.controller_links.clone();
        assert_eq!(links.len(), 1);

        let preset = dir.join("Breakdown.ospreset");
        app.act(Action::ControlSurface(Act::Presets(owner)));
        fake::answer(Some(preset.clone()));
        pick(&mut app, "Save preset as...");
        assert!(preset.is_file());
        enter(&mut app, "Set value...", "100%");
        let peak = |app: &App| {
            let mut engine = os_engine::Engine::new(&app.state.session.project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            engine.note_on(0, 60, 100);
            let mut samples = Vec::new();
            engine.render_ticks(8, &mut samples);
            samples.iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()))
        };
        assert!(peak(&app) > 0.01);

        app.act(Action::CloseWin(Win::ControlSurface));
        app.state.selected_mixer = 1;
        tools(&mut app);
        pick(&mut app, "Bus 2 · Slot 1");
        assert_eq!((app.state.selected_mixer, app.state.control_surface.owner), (1, owner));
        app.act(Action::ControlSurface(Act::Presets(owner)));
        fake::answer(Some(preset));
        pick(&mut app, "Open preset...");
        assert_eq!(app.state.session.project.controller_links, links);
        assert_eq!(peak(&app), 0.0);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Apply Control Surface preset"));
        assert!(peak(&app) > 0.01);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Apply Control Surface preset"));

        let native = dir.join("Builder.lemon");
        assert!(app.save_to_result(native.clone()));
        app.open(native);
        tools(&mut app);
        pick(&mut app, "Bus 2 · Slot 1");
        assert_eq!(app.state.control_surface.owner, owner);
        assert_eq!(read(&app.state, owner).unwrap().get(output).unwrap().name, "Breakdown");
        assert_eq!(app.state.session.project.controller_links, links);
        assert_eq!(peak(&app), 0.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_named_surface_control_routes_through_undo_and_native_project_reopen() {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.state.selected_mixer = 2;
        app.act(Action::Mix(MHit::Options));
        let add = app.state.playlist.popup.as_ref().unwrap().items.iter()
            .position(|item| item.label == "Add Control Surface").unwrap();
        app.act(Action::PlPopup(add));
        let owner = app.state.session.project.mixer[2].slots[0].as_ref().unwrap().id.0;
        assert_ne!(owner, 0);

        let write = |app: &mut App, field, value: &str| {
            app.act(Action::Mix(MHit::SlotName(0)));
            app.act(Action::ControlSurface(Act::Menu(owner, 2)));
            app.act(Action::PlPopup(usize::from(field == Field::Name)));
            assert_eq!(app.state.playlist.edit.as_ref().unwrap().target, EditTarget::SurfaceControl(owner, 2, field));
            app.state.playlist.edit.as_mut().unwrap().text = value.into();
            app.key(&Key::Named(NamedKey::Enter), false, false);
            assert!(app.state.playlist.edit.is_none());
        };
        write(&mut app, Field::Name, "Motion");
        write(&mut app, Field::Level, "25%");

        let choices = crate::automation_ui::controller_items(&app.state, TEMPO);
        let command = choices[0].children.iter().find(|item| item.label.ends_with("Lemon Control Surface / Motion"))
            .expect("the named output appears in the existing target menu").cmd.clone();
        crate::playlist::run(&mut app, command);
        let engine = |app: &App| {
            let p = &app.state.session.project;
            let mut e = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::new(None), 44100, os_engine::PlayMode::Song);
            e.set_looping(true);
            e
        };
        let tempo = |app: &App| {
            let mut e = engine(app);
            e.process(&mut [0.0; 512]);
            e.tempo()
        };
        let mut playing = engine(&app);
        playing.process(&mut [0.0; 512]);
        assert_eq!(playing.tempo(), 138.0);
        write(&mut app, Field::Level, "75%");
        let mut updated = engine(&app);
        updated.continue_from(&mut playing);
        updated.process(&mut [0.0; 512]);
        assert_eq!(updated.tempo(), 394.0);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Edit surface control"));
        assert_eq!(tempo(&app), 138.0);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Edit surface control"));
        assert_eq!(tempo(&app), 394.0);

        // Move the visible fader while the same playing engine accepts each edit in place.
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        let track = crate::views::control_surface::slider(&app.state, 2);
        let count = app.state.session.history.done();
        let mut sent = app.state.session.project.clone();
        let mut playing = engine(&app);
        playing.process(&mut [0.0; 512]);
        assert_eq!(playing.tempo(), 394.0);
        app.mouse_move(track.x + 0.75 * track.w, track.cy());
        app.mouse_down();
        assert!(matches!(app.drag, Some(Drag::SurfaceLevel(id, 2)) if id == owner));
        for (x, level, bpm) in [(0.5, 5000, 266.0), (0.25, 2500, 138.0)] {
            app.mouse_move(track.x + x * track.w, track.cy());
            let edits = os_engine::live_edits(&mut sent, &app.state.session.project).expect("a surface fader is a live edit");
            assert_eq!(edits, [os_engine::LiveEdit::SurfaceLevel(2, 0, owner, 2, level)]);
            playing.apply_edit(edits[0]);
            playing.process(&mut [0.0; 512]);
            assert_eq!(playing.tempo(), bpm);
        }
        app.mouse_up();
        assert_eq!(app.state.session.history.done(), count + 1);
        app.undo_key(false);
        assert_eq!(tempo(&app), 394.0);

        // The new editor is also operable from its keyboard focus.
        app.key(&Key::Named(NamedKey::F2), false, false);
        assert_eq!(app.state.playlist.edit.as_ref().unwrap().target, EditTarget::SurfaceControl(owner, 2, Field::Name));
        app.key(&Key::Named(NamedKey::Escape), false, false);
        assert!(app.state.shown(Win::ControlSurface));
        app.key(&Key::Named(NamedKey::Tab), false, false);
        app.key(&Key::Named(NamedKey::Enter), false, false);
        assert_eq!(app.state.playlist.edit.as_ref().unwrap().target, EditTarget::SurfaceControl(owner, 3, Field::Level));
        app.key(&Key::Named(NamedKey::Escape), false, false);

        let path = std::env::temp_dir().join(format!("lemon-control-surface-{}.lemon", std::process::id()));
        app.save_to(path.clone());
        let mut reopened = App::new(None);
        let opened = crate::project_io::open_headless(&mut reopened.state.session, &path);
        std::fs::remove_file(&path).unwrap();
        opened.unwrap();
        assert!(crate::lemon_state::unknown_features(reopened.state.session.file.as_ref().unwrap()).is_empty());
        let surface = read(&reopened.state, owner).unwrap();
        let control = surface.get(2).unwrap();
        assert_eq!((&*control.name, control.level), ("Motion", 7500));
        let link = &reopened.state.session.project.controller_links[0];
        assert_eq!((link.source_slot(), link.output(), link.target()), (Some((2, 0)), 2, TEMPO));
        assert_eq!(tempo(&reopened), 394.0);
    }
    #[test]
    fn authoring_a_legacy_surface_keeps_link_ids_and_undo_restores_deleted_routes() {
        use os_model::{target::MAIN_VOLUME, ControllerLink};
        use crate::edit::automation::ControllerSource;

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.state.selected_mixer = 2;
        app.act(Action::Mix(MHit::Options));
        let index = app.state.playlist.popup.as_ref().unwrap().items.iter()
            .position(|item| item.label == "Add Control Surface").unwrap();
        app.act(Action::PlPopup(index));
        let owner = app.state.control_surface.owner;
        accept(&mut app.state, owner, 1, Field::Name, "Speed").unwrap();
        accept(&mut app.state, owner, 1, Field::Level, "25%").unwrap();
        let source = |output| ControllerSource { track: 2, slot: 0, output };
        let link = |target, output| Command::SetControllerLink { target, source: Some(source(output)) };
        crate::control_ui::command(&mut app.state, "Internal controller links", None, vec![link(TEMPO, 1), link(MAIN_VOLUME, 2)]).unwrap();
        let mut opaque = ControllerLink::new(0x1234, 1, 0xdead_beef);
        opaque.bytes[5] = 0x9e;
        app.state.session.project.get_mut().controller_links.push(opaque);
        let saved = |app: &App| app.state.session.project.mixer[2].slots[0].as_ref().unwrap().state.clone();
        let ids = |app: &App| read(&app.state, owner).unwrap().controls().iter().map(|c| c.id).collect::<Vec<_>>();
        let click_menu = |app: &mut App, output, label: &str| {
            app.act(Action::ControlSurface(Act::Menu(owner, output)));
            let popup = app.state.playlist.popup.as_ref().unwrap();
            let i = popup.items.iter().position(|item| item.label == label && item.enabled).unwrap();
            app.act(Action::PlPopup(i));
        };
        let tempo = |app: &App| {
            let p = &app.state.session.project;
            let mut e = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::new(None), 44100, os_engine::PlayMode::Song);
            e.set_looping(true);
            e.process(&mut [0.0; 512]);
            e.tempo()
        };

        let legacy_bytes = saved(&app);
        let original_links = app.state.session.project.controller_links.clone();
        assert!(!control_surface::has_dynamic_layout(&legacy_bytes));
        click_menu(&mut app, 1, "Move up");
        let moved_bytes = saved(&app);
        assert!(control_surface::has_dynamic_layout(&moved_bytes));
        assert_eq!(ids(&app), [1, 0, 2, 3]);
        assert_eq!(app.state.session.project.controller_links, original_links);
        assert_eq!(tempo(&app), 138.0);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Move surface control"));
        assert_eq!(saved(&app), legacy_bytes);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Move surface control"));
        assert_eq!(saved(&app), moved_bytes);

        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        let add = app.hits.iter().find(|h| h.action == Action::ControlSurface(Act::Add(owner))).unwrap().rect;
        app.mouse_move(add.cx(), add.cy());
        app.mouse_down();
        app.mouse_up();
        assert_eq!(ids(&app), [1, 4, 0, 2, 3]);
        let before_remove = saved(&app);
        click_menu(&mut app, 1, "Remove control and disconnect 1 link");
        let after_remove = saved(&app);
        assert_eq!(ids(&app), [4, 0, 2, 3]);
        let remaining = original_links[1..].to_vec();
        assert_eq!(app.state.session.project.controller_links, remaining);
        assert_eq!(tempo(&app), 130.0);

        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Remove surface control"));
        assert_eq!(saved(&app), before_remove);
        assert_eq!(app.state.session.project.controller_links, original_links);
        assert_eq!(tempo(&app), 138.0);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Remove surface control"));
        assert_eq!(saved(&app), after_remove);
        assert_eq!(app.state.session.project.controller_links, remaining);

        app.act(Action::ControlSurface(Act::Add(owner)));
        assert_eq!(ids(&app), [4, 5, 0, 2, 3]);
        let choices = crate::automation_ui::controller_items(&app.state, TEMPO);
        let command = choices[0].children.iter().find(|item| item.label.ends_with("Lemon Control Surface / Control 6")).unwrap().cmd.clone();
        crate::playlist::run(&mut app, command);
        assert_eq!(app.state.session.project.controller_links.last().unwrap().output(), 5);
        let mut sent = app.state.session.project.clone();
        app.paint(&mut canvas, None);
        let row = crate::views::control_surface::slider(&app.state, 1);
        app.mouse_move(row.x, row.cy());
        app.mouse_down();
        app.mouse_move(row.x + 0.75 * row.w, row.cy());
        app.mouse_up();
        assert_eq!(os_engine::live_edits(&mut sent, &app.state.session.project).unwrap(),
            [os_engine::LiveEdit::SurfaceLevel(2, 0, owner, 5, 7500)]);
        assert_eq!(tempo(&app), 394.0);
        let links = app.state.session.project.controller_links.clone();
        let want_bytes = saved(&app);
        let path = std::env::temp_dir().join(format!("lemon-control-surface-layout-{}.lemon", std::process::id()));
        app.save_to(path.clone());
        let mut reopened = App::new(None);
        let opened = crate::project_io::open_headless(&mut reopened.state.session, &path);
        std::fs::remove_file(&path).unwrap();
        opened.unwrap();
        assert_eq!(saved(&reopened), want_bytes);
        assert_eq!(reopened.state.session.project.controller_links, links);
        assert_eq!(tempo(&reopened), 394.0);
        assert!(crate::edit::automation::controller_output(&reopened.state.session.project, source(1)).is_none());
        assert_eq!(crate::edit::automation::controller_output(&reopened.state.session.project, source(2)).as_deref(), Some("Control 3"));
        assert_eq!(crate::edit::automation::controller_output(&reopened.state.session.project, source(5)).as_deref(), Some("Control 6"));
    }

    #[test]
    fn knob_and_switch_gestures_keep_output_ids_across_undo_and_reopen() {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.state.selected_mixer = 2;
        app.act(Action::Mix(MHit::Options));
        let add = app.state.playlist.popup.as_ref().unwrap().items.iter()
            .position(|item| item.label == "Add Control Surface").unwrap();
        app.act(Action::PlPopup(add));
        let owner = app.state.control_surface.owner;

        let link = |app: &mut App, label: &str| {
            let choices = crate::automation_ui::controller_items(&app.state, TEMPO);
            let command = choices[0].children.iter().find(|item| item.label.ends_with(label)).unwrap().cmd.clone();
            crate::playlist::run(app, command);
        };
        let set_type = |app: &mut App, output, kind: ControlKind| {
            app.act(Action::ControlSurface(Act::Menu(owner, output)));
            let menu = app.state.playlist.popup.as_ref().unwrap().items.iter()
                .position(|item| item.label == "Control type").unwrap();
            app.act(Action::PlPopup(menu));
            let popup = app.state.playlist.popup.as_ref().unwrap();
            let item = popup.items[popup.sub.unwrap()].children.iter()
                .position(|item| item.label == kind.label()).unwrap();
            app.act(Action::PlPopupSub(item));
        };
        let engine = |app: &App| {
            let mut engine = os_engine::Engine::new(
                &app.state.session.project, &mut os_engine::SampleLibrary::new(None), 44100, os_engine::PlayMode::Song,
            );
            engine.set_looping(true);
            engine.process(&mut [0.0; 512]);
            engine
        };
        let bytes = |app: &App| app.state.session.project.mixer[2].slots[0].as_ref().unwrap().state.clone();
        let saved_output = |app: &App| app.state.session.project.controller_links[0].output();

        accept(&mut app.state, owner, 0, Field::Level, "25%").unwrap();
        accept(&mut app.state, owner, 1, Field::Level, "60%").unwrap();
        link(&mut app, "Lemon Control Surface / Control 1");
        let old = bytes(&app);
        assert_eq!(saved_output(&app), 0);
        set_type(&mut app, 0, ControlKind::Knob);
        let typed = bytes(&app);
        assert!(control_surface::has_typed_controls(&typed));
        assert_eq!(saved_output(&app), 0);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Change surface control type"));
        assert_eq!(bytes(&app), old);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Change surface control type"));
        assert_eq!(bytes(&app), typed);

        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        let knob = crate::views::control_surface::slider(&app.state, 0);
        let mut sent = app.state.session.project.clone();
        let mut playing = engine(&app);
        assert_eq!(playing.tempo(), 138.0);
        let count = app.state.session.history.done();
        app.mouse_move(knob.cx(), knob.cy());
        app.mouse_down();
        assert!(matches!(app.drag, Some(Drag::SurfaceKnob { owner: id, output: 0, .. }) if id == owner));
        assert_eq!(bytes(&app), typed, "pressing a knob alone keeps its value");
        for (dy, expected, bpm) in [(25.0, 5000, 266.0), (50.0, 7500, 394.0)] {
            app.mouse_move(knob.cx(), knob.cy() - dy);
            let edits = os_engine::live_edits(&mut sent, &app.state.session.project).unwrap();
            assert_eq!(edits, [os_engine::LiveEdit::SurfaceLevel(2, 0, owner, 0, expected)]);
            playing.apply_edit(edits[0]);
            playing.process(&mut [0.0; 512]);
            assert_eq!(playing.tempo(), bpm);
        }
        app.mouse_up();
        assert_eq!(app.state.session.history.done(), count + 1);
        app.undo_key(false);
        assert_eq!(engine(&app).tempo(), 138.0);
        crate::history_ui::redo(&mut app.state).unwrap();

        link(&mut app, "Lemon Control Surface / Control 2");
        assert_eq!(saved_output(&app), 1);
        set_type(&mut app, 1, ControlKind::Switch);
        assert_eq!(saved_output(&app), 1);
        assert_eq!(edit_text(&app.state, owner, 1, Field::Level), "On");
        assert_eq!(engine(&app).tempo(), 522.0);
        app.paint(&mut canvas, None);
        let switch = crate::views::control_surface::slider(&app.state, 1);
        let mut playing = engine(&app);
        let mut sent = app.state.session.project.clone();
        app.mouse_move(switch.cx(), switch.cy());
        app.mouse_down();
        app.mouse_up();
        assert_eq!(edit_text(&app.state, owner, 1, Field::Level), "Off");
        let edits = os_engine::live_edits(&mut sent, &app.state.session.project).unwrap();
        assert_eq!(edits, [os_engine::LiveEdit::SurfaceLevel(2, 0, owner, 1, 0)]);
        playing.apply_edit(edits[0]);
        playing.process(&mut [0.0; 512]);
        assert_eq!(playing.tempo(), 10.0);
        app.undo_key(false);
        assert_eq!(engine(&app).tempo(), 522.0);
        crate::history_ui::redo(&mut app.state).unwrap();
        app.key(&Key::Named(NamedKey::ArrowRight), false, false);
        assert_eq!(engine(&app).tempo(), 522.0);

        let path = std::env::temp_dir().join(format!("lemon-control-surface-types-{}.lemon", std::process::id()));
        app.save_to(path.clone());
        let mut reopened = App::new(None);
        let opened = crate::project_io::open_headless(&mut reopened.state.session, &path);
        std::fs::remove_file(&path).unwrap();
        opened.unwrap();
        assert_eq!(bytes(&reopened), bytes(&app));
        assert_eq!(saved_output(&reopened), 1);
        let surface = read(&reopened.state, owner).unwrap();
        assert_eq!((surface.get(0).unwrap().kind, surface.get(0).unwrap().level), (ControlKind::Knob, 7500));
        assert_eq!((surface.get(1).unwrap().kind, surface.get(1).unwrap().level), (ControlKind::Switch, 10_000));
        assert_eq!(engine(&reopened).tempo(), 522.0);
    }

    #[test]
    fn momentary_press_releases_on_mouse_up_focus_close_stop_and_undo() {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.state.selected_mixer = 2;
        assert_eq!(add(&mut app.state), None);
        let owner = app.state.control_surface.owner;
        app.act(Action::ControlSurface(Act::Menu(owner, 0)));
        let menu = app.state.playlist.popup.as_ref().unwrap().items.iter()
            .position(|item| item.label == "Control type").unwrap();
        app.act(Action::PlPopup(menu));
        let popup = app.state.playlist.popup.as_ref().unwrap();
        let item = popup.items[popup.sub.unwrap()].children.iter()
            .position(|item| item.label == "Momentary switch").unwrap();
        app.act(Action::PlPopupSub(item));
        let choices = crate::automation_ui::controller_items(&app.state, TEMPO);
        let command = choices[0].children.iter().find(|item| item.label.ends_with("Lemon Control Surface / Control 1")).unwrap().cmd.clone();
        crate::playlist::run(&mut app, command);
        let make_engine = |app: &App| {
            let mut e = os_engine::Engine::new(
                &app.state.session.project, &mut os_engine::SampleLibrary::new(None), 44100, os_engine::PlayMode::Song,
            );
            e.set_looping(true);
            e
        };
        let press = app.state.session.transport.surface_press().clone();
        let mut engine = make_engine(&app);
        engine.set_surface_press(press.clone());
        engine.next_tick().unwrap();
        assert_eq!(engine.tempo(), 10.0);
        let baseline = read(&app.state, owner).unwrap().state();
        let done = app.state.session.history.done();

        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        let push = |app: &mut App, canvas: &mut os_ui::Canvas, engine: &mut os_engine::Engine| {
            app.paint(canvas, None);
            let control = crate::views::control_surface::slider(&app.state, 0);
            app.mouse_move(control.cx(), control.cy());
            app.mouse_down();
            assert_eq!(press.current(), Some((owner, 0)));
            engine.next_tick().unwrap();
            assert_eq!(engine.tempo(), 522.0);
            assert_eq!(read(&app.state, owner).unwrap().state(), baseline);
            assert_eq!(app.state.session.history.done(), done);
        };
        let released = |engine: &mut os_engine::Engine| {
            assert_eq!(press.current(), None);
            engine.next_tick().unwrap();
            assert_eq!(engine.tempo(), 10.0);
        };

        push(&mut app, &mut canvas, &mut engine);
        app.mouse_move(-15.0, -20.0);
        assert_eq!(press.current(), Some((owner, 0)), "leaving the button while held keeps it on");
        app.mouse_up_from(None);
        released(&mut engine);

        push(&mut app, &mut canvas, &mut engine);
        app.main_focused(false);
        released(&mut engine);
        app.main_focused(true);

        push(&mut app, &mut canvas, &mut engine);
        app.act(Action::CloseWin(Win::ControlSurface));
        released(&mut engine);
        assert!(!app.state.shown(Win::ControlSurface));
        app.act(Action::Mix(MHit::SlotName(0)));

        push(&mut app, &mut canvas, &mut engine);
        engine.pause();
        assert!((0..32).any(|_| engine.next_tick().unwrap().3), "the engine is rendering held ticks");
        app.act(Action::Stop);
        released(&mut engine);
        engine.resume();

        push(&mut app, &mut canvas, &mut engine);
        let path = std::env::temp_dir().join(format!("lemon-control-surface-momentary-{}.lemon", std::process::id()));
        app.save_to(path.clone());
        let mut reopened = App::new(None);
        let opened = crate::project_io::open_headless(&mut reopened.state.session, &path);
        std::fs::remove_file(path).unwrap();
        opened.unwrap();
        assert_eq!(reopened.state.session.transport.surface_press().current(), None);
        let restored = read(&reopened.state, owner).unwrap();
        assert_eq!(restored.state(), baseline);
        assert_eq!(restored.get(0).unwrap().kind, ControlKind::Momentary);
        let mut render = make_engine(&app);
        render.set_surface_press(press.clone());
        render.render_ticks(1, &mut Vec::new());
        assert_eq!(render.tempo(), 10.0, "a render never reads the held pointer");
        assert_eq!(engine.tempo(), 522.0, "saving leaves the running press alone");

        crate::history_ui::undo(&mut app.state).unwrap();
        released(&mut engine);
        assert_eq!(app.state.session.history.done(), done - 1);
    }

    #[test]
    fn surface_preset_reuses_matching_local_outputs_and_restores_routes_on_undo() {
        use crate::dialog::fake;
        use crate::edit::automation::ControllerSource;
        use os_model::target::MAIN_VOLUME;

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.state.selected_mixer = 2;
        assert_eq!(add(&mut app.state), None);
        let source = app.state.control_surface.owner;
        accept(&mut app.state, source, 2, Field::Name, "Motion").unwrap();
        accept(&mut app.state, source, 2, Field::Level, "75%").unwrap();
        assert_eq!(set_kind(&mut app.state, source, 2, ControlKind::Knob), None);
        for (output, name) in [(0, "Preset only"), (1, "Duplicate"), (3, "Duplicate")] {
            accept(&mut app.state, source, output, Field::Name, name).unwrap();
        }
        assert_eq!(layout(&mut app.state, source, SurfaceLayout::Move { output: 2, earlier: true }), None);
        let layout_before_save = read(&app.state, source).unwrap();
        let dir = std::env::temp_dir().join(format!("lemon-surface-presets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let preset = dir.join("Performance.ospreset");

        app.act(Action::ControlSurface(Act::Presets(source)));
        let item = app.state.playlist.popup.as_ref().unwrap().items.iter().position(|item| item.label == "Save preset as...").unwrap();
        fake::answer(Some(preset.clone()));
        app.act(Action::PlPopup(item));
        let bytes = std::fs::read(&preset).unwrap();
        assert_eq!(decode_preset(&bytes), Some(Ok(layout_before_save)));

        app.state.selected_mixer = 3;
        assert_eq!(add(&mut app.state), None);
        let owner = app.state.control_surface.owner;
        accept(&mut app.state, owner, 0, Field::Name, "Motion").unwrap();
        accept(&mut app.state, owner, 1, Field::Name, "Duplicate").unwrap();
        assert_eq!(set_kind(&mut app.state, owner, 0, ControlKind::Knob), None);
        accept(&mut app.state, owner, 0, Field::Level, "25%").unwrap();
        let link = |target, output| Command::SetControllerLink {
            target, source: Some(ControllerSource { track: 3, slot: 0, output }),
        };
        crate::control_ui::command(&mut app.state, "Link controllers", None, vec![link(TEMPO, 0), link(MAIN_VOLUME, 1)]).unwrap();
        let old = read(&app.state, owner).unwrap().state();
        let links = app.state.session.project.controller_links.clone();
        let count = app.state.session.history.done();

        // The mixer slot reads and applies presets with the editor closed.
        app.act(Action::CloseWin(Win::ControlSurface));
        let menu = crate::mixer::slot_menu(&app, 0, 0.0, 0.0);
        let open = menu.items.iter().find(|item| item.label == "Open preset...").unwrap();
        assert!(open.enabled);
        fake::answer(Some(preset.clone()));
        crate::playlist::run(&mut app, open.cmd.clone());
        assert_eq!(app.state.message.as_deref(), Some("Preset: Performance · Disconnected 1 controller link"));
        let applied = read(&app.state, owner).unwrap();
        assert_eq!(applied.controls().iter().map(|c| c.id).collect::<Vec<_>>(), [4, 0, 5, 6]);
        assert_eq!(applied.get(0).unwrap().level, 7500);
        assert_eq!(app.state.session.project.controller_links, links[..1]);
        assert_eq!(app.state.session.history.done(), count + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Apply Control Surface preset"));
        assert_eq!(read(&app.state, owner).unwrap().state(), old);
        assert_eq!(app.state.session.project.controller_links, links);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Apply Control Surface preset"));
        assert_eq!(read(&app.state, owner), Some(applied.clone()));
        assert_eq!(load_preset(&mut app.state, owner, &preset), "Preset: Performance");
        assert_eq!(app.state.session.history.done(), count + 1);
        assert_eq!(read(&app.state, owner), Some(applied.clone()));

        // A workspace drop creates a reusable surface as one undoable action.
        app.state.selected_mixer = 4;
        assert_eq!(crate::presets_ui::dropped(&mut app, &preset).as_deref(), Some("Preset: Performance"));
        assert_eq!(app.state.control_surface.owner, owner_at(&app.state, 0).unwrap());
        assert_ne!(app.state.control_surface.owner, owner);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Add Control Surface preset"));
        assert!(app.state.session.project.mixer[4].slots[0].is_none());

        let path = dir.join("Reopen.lemon");
        app.save_to(path.clone());
        let mut reopened = App::new(None);
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        assert_eq!(read(&reopened.state, owner), Some(applied));
        assert_eq!(reopened.state.session.project.controller_links, links[..1]);
        let mut engine = os_engine::Engine::new(
            &reopened.state.session.project, &mut os_engine::SampleLibrary::new(None), 44100, os_engine::PlayMode::Song,
        );
        engine.set_looping(true);
        engine.next_tick().unwrap();
        assert_eq!(engine.tempo(), 394.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn extended_surface_scrolls_and_reveals_keyboard_focused_controls() {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(test_project());
        app.state.selected_mixer = 2;
        assert_eq!(add(&mut app.state), None);
        let owner = app.state.control_surface.owner;
        app.key(&Key::Named(NamedKey::End), false, false);
        for _ in 4..12 {
            app.key(&Key::Named(NamedKey::Insert), false, false);
        }
        let surface = read(&app.state, owner).unwrap();
        assert_eq!(surface.controls().len(), 12);
        assert!(control_surface::has_expanded_layout(&surface.state()));
        assert_eq!(app.state.control_surface.focus, 11);
        assert!(app.state.control_surface.scroll > 0.0);
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        let visible = |app: &App, output| app.hits.iter().any(|h| h.action == Action::ControlSurface(Act::Level(owner, output)) && h.rect.h > 0.0);
        app.paint(&mut canvas, None);
        assert!(visible(&app, 11));
        assert!(!visible(&app, 0));
        assert!(app.bar(crate::app::Scroll::SurfaceRows).is_some());

        app.key(&Key::Named(NamedKey::Home), false, false);
        app.paint(&mut canvas, None);
        assert!(visible(&app, 0));
        let first = crate::views::control_surface::slider(&app.state, 0);
        app.mouse_move(first.cx(), first.cy());
        app.wheel(0.0, -2.0, false, false);
        app.paint(&mut canvas, None);
        assert!(!visible(&app, 0));
        assert!(visible(&app, 2));
        app.key(&Key::Named(NamedKey::End), false, false);
        app.paint(&mut canvas, None);
        assert!(visible(&app, 11));
        app.key(&Key::Named(NamedKey::F2), false, false);
        assert_eq!(app.state.playlist.edit.as_ref().unwrap().target, EditTarget::SurfaceControl(owner, 11, Field::Name));
        app.state.playlist.edit.as_mut().unwrap().text = "Extra".into();
        app.key(&Key::Named(NamedKey::Enter), false, false);
        let surface = read(&app.state, owner).unwrap();
        assert_eq!(surface.get(11).unwrap().name, "Extra");
        assert_eq!(set_kind(&mut app.state, owner, 11, ControlKind::Switch), None);
        let surface = read(&app.state, owner).unwrap();
        let path = std::env::temp_dir().join(format!("lemon-surface-workspace-{}.lemon", std::process::id()));
        app.save_to(path.clone());
        let mut reopened = App::new(None);
        let opened = crate::project_io::open_headless(&mut reopened.state.session, &path);
        std::fs::remove_file(path).unwrap();
        opened.unwrap();
        assert_eq!(read(&reopened.state, owner), Some(surface));
    }

    #[test]
    fn xy_pad_drives_two_outputs_and_keeps_them_through_presets_and_reopen() {
        use os_model::target::MAIN_VOLUME;

        let dir = std::env::temp_dir().join(format!("lemon-surface-xy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("Tone.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wav).unwrap(), 48_000, &vec![0.15; 96_000]).unwrap();
        let mut project = test_project();
        project.channels[0].sample_path = Some(wav.to_string_lossy().into_owned());
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(project);
        app.state.selected_mixer = 2;
        assert_eq!(add(&mut app.state), None);
        let owner = app.state.control_surface.owner;
        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        let add_pad = app.hits.iter().find(|h| h.action == Action::ControlSurface(Act::AddXy(owner))).unwrap().rect;
        app.mouse_move(add_pad.cx(), add_pad.cy());
        app.mouse_down();
        app.mouse_up();
        let surface = read(&app.state, owner).unwrap();
        let output = app.state.control_surface.focus;
        let row = surface.row(output).unwrap();
        let pad = surface.get(output).unwrap();
        assert_eq!(pad.kind, ControlKind::Xy);
        let y_id = usize::from(pad.y.unwrap().id);
        assert_ne!(output, y_id);
        accept(&mut app.state, owner, output, Field::Name, "Motion").unwrap();

        for (target, axis) in [(TEMPO, "Motion X"), (MAIN_VOLUME, "Motion Y")] {
            let choices = crate::automation_ui::controller_items(&app.state, target);
            let item = choices[0].children.iter().find(|item| item.label.ends_with(axis)).unwrap();
            crate::playlist::run(&mut app, item.cmd.clone());
        }
        let links = app.state.session.project.controller_links.clone();
        assert_eq!(links.iter().map(|link| usize::from(link.output())).collect::<Vec<_>>(), [output, y_id]);

        let mut engine = os_engine::Engine::new(
            &app.state.session.project, &mut os_engine::SampleLibrary::new(None), 48_000, os_engine::PlayMode::Song,
        );
        engine.set_looping(true);
        engine.note_on(0, 60, 100);
        let mut audio = [0.0f32; 8192];
        engine.process(&mut audio);
        assert_eq!(engine.tempo(), 266.0);
        let peak = |samples: &[f32]| samples.iter().fold(0.0f32, |level, sample| level.max(sample.abs()));
        let initial_peak = peak(&audio[4096..]);
        assert!(initial_peak > 0.01);
        let position = |app: &App| {
            let surface = read(&app.state, owner).unwrap();
            let pad = surface.get(output).unwrap();
            [pad.level, pad.y.unwrap().level]
        };
        app.paint(&mut canvas, None);
        let area = crate::views::control_surface::slider(&app.state, row).inset(5.0);
        let count = app.state.session.history.done();
        let mut sent = app.state.session.project.clone();
        app.mouse_move(area.cx(), area.cy());
        app.mouse_down();
        assert!(matches!(app.drag, Some(Drag::SurfaceXy(..))));
        for (x, y, levels, tempo) in [(0.25, 0.75, [2500, 7500], 138.0), (0.75, 0.0, [7500, 0], 394.0)] {
            app.mouse_move(area.x + x * area.w, area.bottom() - y * area.h);
            assert_eq!(position(&app), levels);
            let changes = os_engine::live_edits(&mut sent, &app.state.session.project).unwrap();
            assert_eq!(changes, [
                os_engine::LiveEdit::SurfaceLevel(2, 0, owner, output, levels[0]),
                os_engine::LiveEdit::SurfaceLevel(2, 0, owner, y_id, levels[1]),
            ]);
            for edit in changes {
                engine.apply_edit(edit);
            }
            engine.process(&mut audio);
            assert_eq!(engine.tempo(), tempo);
            if levels[1] == 7500 {
                assert!(peak(&audio[4096..]) > initial_peak * 1.1, "the Y axis raises the sounding instrument");
            }
        }
        assert_eq!(peak(&audio[4096..]), 0.0, "the Y axis mutes the sounding instrument after the gain glide");
        app.mouse_up();
        assert_eq!(app.state.session.history.done(), count + 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Move X/Y pad"));
        assert_eq!(position(&app), [5000, 5000]);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Move X/Y pad"));
        assert_eq!(position(&app), [7500, 0]);

        app.act(Action::ControlSurface(Act::Menu(owner, output)));
        let edit = app.state.playlist.popup.as_ref().unwrap().items.iter().position(|item| item.label == "Set position...").unwrap();
        app.act(Action::PlPopup(edit));
        app.state.playlist.edit.as_mut().unwrap().text = "33.25%, 66.5%".into();
        app.key(&Key::Named(NamedKey::Enter), false, false);
        assert_eq!(position(&app), [3325, 6650]);
        let preset = dir.join("Motion.ospreset");
        assert_eq!(save_preset(&app.state, owner, preset.clone()), "Saved preset Motion");
        accept(&mut app.state, owner, output, Field::Level, "33.25%, 10%").unwrap();
        assert_eq!(load_preset(&mut app.state, owner, &preset), "Preset: Motion");
        assert_eq!(position(&app), [3325, 6650], "the preset restores a changed Y by itself");
        assert_eq!(app.state.session.project.controller_links, links);
        assert_eq!(layout(&mut app.state, owner, SurfaceLayout::Move { output: output as u16, earlier: true }), None);
        assert_eq!(read(&app.state, owner).unwrap().row(output), Some(row - 1));
        assert_eq!(app.state.session.project.controller_links, links);

        app.act(Action::ControlSurface(Act::Menu(owner, output)));
        let remove = app.state.playlist.popup.as_ref().unwrap().items.iter()
            .position(|item| item.label == "Remove control and disconnect 2 links").unwrap();
        app.act(Action::PlPopup(remove));
        assert!(app.state.session.project.controller_links.is_empty());
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Remove surface control"));
        assert_eq!(app.state.session.project.controller_links, links);

        let path = dir.join("Motion.lemon");
        app.save_to(path.clone());
        let mut reopened = App::new(None);
        crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
        assert_eq!(read(&reopened.state, owner), read(&app.state, owner));
        assert_eq!(reopened.state.session.project.controller_links, links);
        assert_eq!(position(&reopened), [3325, 6650]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn surface_output_menus_route_each_axis_through_mixer_moves_undo_and_reopen() {
        use crate::edit::automation::ControllerSource;
        use os_model::target::{self, MIXER_VOLUME};
        use os_model::{Clip, ClipSource};

        let dir = std::env::temp_dir().join(format!("lemon-surface-output-routing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("Input.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&audio).unwrap(), 48_000, &[0.15, 0.2].repeat(48_000)).unwrap();
        let mut app = App::new(None);
        let mut project = test_project();
        project.channels[0].sample_path = Some(audio.to_string_lossy().into_owned());
        let mut arrangement = os_flp::project::default_arrangement();
        arrangement.clips.push(Clip::new(0, 96, 0, ClipSource::Pattern(1)));
        project.arrangements = vec![arrangement];
        app.state.session.project = crate::locked::Locked::new(project);
        app.state.selected_mixer = 2;
        assert_eq!(add(&mut app.state), None);
        let owner = app.state.control_surface.owner;
        app.act(Action::ControlSurface(Act::AddXy(owner)));
        let output = app.state.control_surface.focus;
        let y_id = read(&app.state, owner).unwrap().get(output).unwrap().y.unwrap().id;
        accept(&mut app.state, owner, output, Field::Name, "Motion").unwrap();
        accept(&mut app.state, owner, output, Field::Level, "0%, 25%").unwrap();

        let route = |app: &mut App, axis, prefix: &str| {
            app.act(Action::ControlSurface(Act::Menu(owner, output)));
            let menu = app.state.playlist.popup.as_ref().unwrap();
            let header = menu.items.iter().position(|item| item.label == axis).unwrap();
            let link = menu.items[header].children.iter()
                .position(|item| item.enabled && item.label.starts_with(prefix)).unwrap();
            app.act(Action::PlPopup(header));
            app.act(Action::PlPopupSub(link));
        };
        let render = |app: &App| {
            let mut engine = os_engine::Engine::new(&app.state.session.project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            engine.note_on(0, 60, 100);
            let mut samples = Vec::new();
            engine.render_ticks(8, &mut samples);
            let peak = samples.iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()));
            (engine.tempo(), peak)
        };
        let original = render(&app);
        assert!(original.1 > 0.01);
        app.note_host_tweak(&Action::Fader(0));
        route(&mut app, "X output routing", "Link last tweaked");
        app.note_host_tweak(&Action::Tempo);
        route(&mut app, "Y output routing", "Link last tweaked");
        assert_eq!(render(&app), (138.0, 0.0));

        let track = app.state.session.project.mixer[2].id.0;
        let move_slot = Command::MoveEffect { track, slot: 0, to: 1 };
        crate::control_ui::command(&mut app.state, move_slot.name(), None, vec![move_slot]).unwrap();
        let links = |app: &App| app.state.session.project.controller_links.iter().map(|link| {
            (link.target(), ControllerSource::of(link).unwrap())
        }).collect::<Vec<_>>();
        let expected = [(target::mixer(0, MIXER_VOLUME), ControllerSource { track: 2, slot: 1, output: output as u16 }),
            (TEMPO, ControllerSource { track: 2, slot: 1, output: y_id })];
        assert_eq!(links(&app), expected);

        route(&mut app, "X output routing", "Disconnect");
        assert_eq!(links(&app), expected[1..]);
        assert!(render(&app).1 > 0.01);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Internal controller link"));
        assert_eq!(links(&app), expected);
        assert_eq!(render(&app), (138.0, 0.0));

        let native = dir.join("Routed.lemon");
        assert!(app.save_to_result(native.clone()));
        app.open(native);
        assert_eq!(links(&app), expected);
        assert_eq!(render(&app), (138.0, 0.0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn source_routing_uses_the_tweaked_slot_switch_after_a_move_and_track_change() {
        use os_model::{Clip, ClipSource, Id, SlotPlugin, target};

        let dir = std::env::temp_dir().join(format!("lemon-surface-slot-switch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("Input.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&audio).unwrap(), 48_000, &[0.15, 0.2].repeat(48_000)).unwrap();
        let mut app = App::new(None);
        let mut project = test_project();
        project.channels[0].sample_path = Some(audio.to_string_lossy().into_owned());
        project.mixer[1].slots[0] = Some(SlotPlugin {
            id: Id::NONE, name: "Fruity Balance".into(),
            state: os_engine::effects::balance::Settings { v: [0, 0] }.to_state(),
        });
        let mut arrangement = os_flp::project::default_arrangement();
        arrangement.clips.push(Clip::new(0, 96, 0, ClipSource::Pattern(1)));
        project.arrangements = vec![arrangement];
        app.state.session.project = crate::locked::Locked::new(project);
        app.state.selected_mixer = 2;
        assert_eq!(add(&mut app.state), None);
        let owner = app.state.control_surface.owner;
        accept(&mut app.state, owner, 0, Field::Level, "100%").unwrap();

        app.state.selected_mixer = 1;
        app.act(Action::Mix(MHit::SlotLed(0)));
        assert!(!app.state.session.project.mixer[1].slot_on[0]);
        let track = app.state.session.project.mixer[1].id.0;
        let move_slot = Command::MoveEffect { track, slot: 0, to: 1 };
        crate::control_ui::command(&mut app.state, move_slot.name(), None, vec![move_slot]).unwrap();
        app.state.selected_mixer = 2;
        app.act(Action::Mix(MHit::SlotName(0)));

        let peak = |app: &App| {
            let mut engine = os_engine::Engine::new(&app.state.session.project, &mut os_engine::SampleLibrary::default(), 48_000, os_engine::PlayMode::Song);
            engine.note_on(0, 60, 100);
            let mut samples = Vec::new();
            engine.render_ticks(8, &mut samples);
            samples.iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()))
        };
        assert!(peak(&app) > 0.01);
        app.act(Action::ControlSurface(Act::Menu(owner, 0)));
        let menu = app.state.playlist.popup.as_ref().unwrap();
        let header = menu.items.iter().position(|item| item.label == "Output routing").unwrap();
        let link = menu.items[header].children.iter().position(|item| item.label.starts_with("Link last tweaked")).unwrap();
        app.act(Action::PlPopup(header));
        app.act(Action::PlPopupSub(link));
        let expected = target::slot(1, 1, target::SLOT_ON);
        assert_eq!(app.state.session.project.controller_links[0].target(), expected);
        assert_eq!(peak(&app), 0.0);

        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Internal controller link"));
        assert!(peak(&app) > 0.01);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Internal controller link"));
        let native = dir.join("Switch.lemon");
        assert!(app.save_to_result(native.clone()));
        app.open(native);
        assert_eq!(app.state.session.project.controller_links[0].target(), expected);
        assert_eq!(peak(&app), 0.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn surface_parameters_drive_audio_from_clips_events_and_reopened_midi_links() {
        use os_model::target::{MIXER_VOLUME, mixer, slot_param};
        use os_model::{Clip, ClipSource};
        use crate::midi_in::{self, Ev};
        use crate::typein::Target;

        let dir = std::env::temp_dir().join(format!("lemon-surface-inputs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("Tone.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wav).unwrap(), 48_000, &vec![0.15; 96_000]).unwrap();
        let mut app = App::new(None);
        let mut project = test_project();
        project.channels[0].sample_path = Some(wav.to_string_lossy().into_owned());
        let ppq = u32::from(project.ppq);
        let mut arrangement = os_flp::project::default_arrangement();
        arrangement.clips.push(Clip::new(0, ppq * 4, 0, ClipSource::Pattern(1)));
        project.arrangements = vec![arrangement];
        app.state.session.project = crate::locked::Locked::new(project);
        app.state.selected_mixer = 2;
        assert_eq!(add(&mut app.state), None);
        let owner = app.state.control_surface.owner;
        app.act(Action::ControlSurface(Act::AddXy(owner)));
        let output = app.state.control_surface.focus;
        let y_id = usize::from(read(&app.state, owner).unwrap().get(output).unwrap().y.unwrap().id);
        accept(&mut app.state, owner, output, Field::Name, "Motion").unwrap();
        let master = mixer(0, MIXER_VOLUME);
        for (target, name) in [(master, "Motion X"), (TEMPO, "Motion Y")] {
            let choices = crate::automation_ui::controller_items(&app.state, target);
            let command = choices[0].children.iter().find(|item| item.label.ends_with(name)).unwrap().cmd.clone();
            crate::playlist::run(&mut app, command);
        }
        let click = |app: &mut App, label: &str| {
            let index = app.state.playlist.popup.as_ref().unwrap().items.iter().position(|item| item.label == label && item.enabled).unwrap();
            app.act(Action::PlPopup(index));
        };
        let axis_menu = |app: &mut App, axis: &str| {
            app.state.raise(Win::ControlSurface);
            app.act(Action::ControlSurface(Act::Menu(owner, output)));
            click(app, &format!("{axis} axis automation and MIDI..."));
        };
        let (x_target, y_target) = (slot_param(2, 0, output as u16), slot_param(2, 0, y_id as u16));
        accept(&mut app.state, owner, output, Field::Level, "0%, 50%").unwrap();
        app.state.playlist.range = Some((ppq, ppq * 2));
        axis_menu(&mut app, "X");
        click(&mut app, "Create automation clip");
        assert_eq!(app.state.session.project.automations.last().unwrap().targets, [x_target]);
        accept(&mut app.state, owner, output, Field::Level, "50%, 50%").unwrap();
        axis_menu(&mut app, "Y");
        click(&mut app, "Edit automation");
        assert_eq!(app.state.events.target, y_target);
        crate::events::replace(&mut app.state, ppq, ppq * 2, &[(ppq, 16384)]);
        assert_eq!(crate::events::points_of(&app.state, y_target), [(ppq, 16384)]);

        axis_menu(&mut app, "Y");
        click(&mut app, "MIDI learn...");
        let settings = &app.state.session.settings;
        crate::midi_cfg::Switch::Remote.set(settings, true);
        crate::midi_cfg::set_input(settings, "Surface Input", crate::midi_cfg::InCfg { enabled: true, port: Some(9) });
        crate::prefs::set_check(&crate::prefs::PICKUP, false);
        let send = |app: &mut App, val| {
            app.midi_events(vec![Ev {
                dev: std::sync::Arc::from("Surface Input"),
                msg: midi_in::parse(&[0xb2, 85, val]).unwrap(),
                at: std::time::Instant::now(),
            }]);
        };
        send(&mut app, 100);
        if app.state.link_box.is_some() {
            app.act(Action::Remote(crate::remote::RAct::Accept));
        }
        let remote = Target::Param(crate::plugins::fx_key(2, 0), y_id);
        assert_eq!(crate::remote::project_link_of(&app.state.session, remote).unwrap().ch, 2);
        assert_eq!(layout(&mut app.state, owner, SurfaceLayout::Move { output: output as u16, earlier: true }), None);
        let track = app.state.session.project.mixer[2].id.0;
        let move_slot = Command::MoveEffect { track, slot: 0, to: 1 };
        crate::control_ui::command(&mut app.state, move_slot.name(), None, vec![move_slot]).unwrap();
        let (x_target, y_target) = (slot_param(2, 1, output as u16), slot_param(2, 1, y_id as u16));
        let key = crate::plugins::fx_key(2, 1);
        let input = |app: &App, index| crate::params_ui::param_value(&app.state, key, index).unwrap();
        assert_eq!(crate::remote::project_link_of(&app.state.session, Target::Param(key, y_id)).unwrap().ch, 2);
        let path = dir.join("Inputs.lemon");
        app.save_to(path.clone());
        app.open(path);
        assert_eq!(app.state.session.project.automations.last().unwrap().targets, [x_target]);
        let auto = app.state.session.project.automations.last().unwrap();
        assert!(auto.points.iter().all(|point| point.value == 0.0), "{:?}", auto.points);
        let clip = app.state.session.project.arrangement().unwrap().clips.iter().find(|clip| clip.source == ClipSource::Channel(auto.channel)).unwrap();
        assert_eq!((clip.position, clip.length, clip.muted), (ppq, ppq, false));
        assert_eq!(app.state.session.project.controller_links.len(), 2);
        assert_eq!(app.state.session.project.controller_links[0].target(), master);
        let channel = app.state.session.project.channel(auto.channel).unwrap();
        assert_eq!((channel.pan, channel.volume), (-1.0, 1.0));
        assert_eq!(crate::events::points_of(&app.state, y_target), [(ppq, 16384)]);
        assert_eq!(input(&app, output), 0.5);
        assert_eq!(input(&app, y_id), 0.5);

        let play = |mode| os_engine::Engine::new(&app.state.session.project, &mut os_engine::SampleLibrary::new(None), 48_000, mode);
        let peak = |samples: &[f32]| samples.iter().fold(0.0f32, |p, sample| p.max(sample.abs()));
        let mut song = play(os_engine::PlayMode::Song);
        let mut audio = Vec::new();
        song.note_on(0, 60, 100);
        assert!(!song.render_ticks(8, &mut audio));
        assert_eq!(song.tempo(), 266.0);
        assert!(peak(&audio) > 0.01);

        song.seek_tick(u64::from(ppq));
        song.note_on(0, 60, 100);
        audio.clear();
        assert!(!song.render_ticks(8, &mut audio));
        assert_eq!(song.tempo(), 138.0);
        assert_eq!(peak(&audio[audio.len() / 2..]), 0.0, "the arranged clip mutes the sounding note through its X axis link");

        let mut pattern = play(os_engine::PlayMode::Pattern(1));
        pattern.seek_tick(u64::from(ppq));
        pattern.note_on(0, 60, 100);
        audio.clear();
        for _ in 0..8 {
            audio.extend_from_slice(pattern.next_tick().unwrap().0);
        }
        assert_eq!(pattern.tempo(), 138.0);
        assert!(peak(&audio) > 0.01, "pattern preview plays the event without the arranged X clip");
        song.seek_tick(0);
        song.note_on(0, 60, 100);
        audio.clear();
        assert!(!song.render_ticks(8, &mut audio));
        assert_eq!(song.tempo(), 266.0);
        assert!(peak(&audio) > 0.01, "seeking before the lane restores the saved positions");

        let mut sent = app.state.session.project.clone();
        send(&mut app, 127);
        assert_eq!(input(&app, output), 0.5);
        assert_eq!(input(&app, y_id), 1.0);
        let edits = os_engine::live_edits(&mut sent, &app.state.session.project).unwrap();
        assert_eq!(edits, [os_engine::LiveEdit::SurfaceLevel(2, 1, owner, y_id, 10_000)]);
        for edit in edits {
            song.apply_edit(edit);
        }
        song.next_tick().unwrap();
        assert_eq!(song.tempo(), 522.0);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Edit surface control"));
        assert_eq!(input(&app, y_id), 0.5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn painted_xy_position_tracks_playback_and_keeps_manual_values() {
        use os_model::{Clip, ClipSource, Note};
        use os_model::target::{MIXER_VOLUME, mixer, slot_param};
        use os_session::device::sim;
        use std::time::{Duration, Instant};

        struct RestoreSim(Option<sim::Config>);
        impl Drop for RestoreSim {
            fn drop(&mut self) {
                sim::set(self.0);
            }
        }
        let _restore = RestoreSim(sim::config());
        sim::set(Some(sim::Config { block: 256, rate: 48_000 }));

        let dir = std::env::temp_dir().join(format!("lemon-surface-feedback-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("Tone.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wav).unwrap(), 48_000, &vec![0.35; 48_000 * 4]).unwrap();
        let mut project = test_project();
        let ppq = u32::from(project.ppq);
        project.channels[0].sample_path = Some(wav.to_string_lossy().into_owned());
        project.patterns[0].notes = vec![Note { length: 6 * ppq, key: 60, ..Note::step(0, 2 * ppq) }];
        let mut arr = os_flp::project::default_arrangement();
        arr.clips.push(Clip::new(0, 16 * ppq, 0, ClipSource::Pattern(1)));
        project.arrangements = vec![arr];

        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(project);
        app.state.selected_mixer = 2;
        assert_eq!(add(&mut app.state), None);
        let owner = app.state.control_surface.owner;
        app.act(Action::ControlSurface(Act::AddXy(owner)));
        let id = app.state.control_surface.focus;
        let surface = read(&app.state, owner).unwrap();
        let row = surface.row(id).unwrap();
        let y = surface.get(id).unwrap().y.unwrap().id;
        app.state.playlist.range = Some((2 * ppq, 6 * ppq));
        for (target, value) in [(id as u16, 0.25), (y, 0.8)] {
            let channel = crate::playlist::create_automation(&mut app.state, slot_param(2, 0, target), "Motion", value);
            assert_eq!(app.state.session.project.automation(channel).unwrap().points[0].value, value);
        }
        app.state.playlist.range = None;
        let gain = mixer(0, MIXER_VOLUME);
        let command = Command::SetControllerLink {
            target: gain,
            source: Some(crate::edit::automation::ControllerSource { track: 2, slot: 0, output: id as u16 }),
        };
        crate::control_ui::command(&mut app.state, command.name(), None, vec![command]).unwrap();
        app.state.raise(Win::ControlSurface);

        let mut canvas = os_ui::Canvas::new(1920, 1080, 1.0).unwrap();
        app.paint(&mut canvas, None);
        let pad = crate::views::control_surface::slider(&app.state, row).inset(5.0);
        let coord = |x, y| (pad.x + x * pad.w, pad.bottom() - y * pad.h);
        let pixel = |canvas: &os_ui::Canvas, at: (f32, f32)| {
            let (x, y) = (at.0.round() as usize, at.1.round() as usize);
            let mut row = vec![0; x + y + 1];
            canvas.copy_region_to_xrgb_at(&mut row, 1, (x, y, 1, 1), (0, 0));
            row[x + y]
        };
        let (home, driven) = (coord(0.5, 0.5), coord(0.25, 0.8));
        let marker = pixel(&canvas, home);
        assert_ne!(pixel(&canvas, driven), marker);
        let paint_at = |app: &mut App, canvas: &mut os_ui::Canvas, at, stage| {
            app.paint(canvas, None);
            assert_eq!(pixel(canvas, at), marker, "{stage}: the pad marker is at {at:?}");
        };

        app.play_song_from(2 * ppq);
        let start = Instant::now();
        loop {
            app.surface_tick();
            let driven = heard(&app.state).is_some_and(|levels| levels.shown(control_surface::Axis { id: y, level: 5000 }) == 8000);
            if driven && app.state.session.transport.take_peaks().0 > 0.002 {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "the selected automation and audio did not reach the simulated device");
            std::thread::sleep(Duration::from_millis(5));
        }
        paint_at(&mut app, &mut canvas, driven, "playing at the automated position");
        let path = dir.join("Motion.lemon");
        app.save_to(path.clone());

        app.mouse_move(home.0, home.1);
        app.mouse_down();
        paint_at(&mut app, &mut canvas, home, "pressing at the saved position");
        let manual = coord(0.625, 0.375);
        app.mouse_move(manual.0, manual.1);
        paint_at(&mut app, &mut canvas, manual, "dragging");
        app.mouse_up();
        app.state.session.transport.stop();
        // Stop changes the drawing immediately, even before another UI tick clears the readback cache.
        paint_at(&mut app, &mut canvas, manual, "stopping");
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Move X/Y pad"));
        paint_at(&mut app, &mut canvas, home, "undoing the drag");

        app.play_song_from(2 * ppq);
        let start = Instant::now();
        while heard(&app.state).is_none_or(|levels| levels.shown(control_surface::Axis { id: y, level: 5000 }) != 8000) {
            app.surface_tick();
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        paint_at(&mut app, &mut canvas, driven, "playing the automation again");
        app.play_song_from(0);
        paint_at(&mut app, &mut canvas, home, "seeking before the clip");

        app.open(path);
        let opened_at = Instant::now();
        while app.loading() {
            app.tick();
            assert!(opened_at.elapsed() < Duration::from_secs(5), "the project did not finish reopening");
            std::thread::sleep(Duration::from_millis(5));
        }
        app.state.selected_mixer = 2;
        assert!(open(&mut app.state, 0));
        let reopened = read(&app.state, owner).unwrap();
        assert_eq!(reopened.get(id).unwrap().level, 5000);
        assert_eq!(reopened.get(id).unwrap().y.unwrap().level, 5000);
        app.paint(&mut canvas, None);
        let reopened_pad = crate::views::control_surface::slider(&app.state, reopened.row(id).unwrap()).inset(5.0);
        paint_at(&mut app, &mut canvas, (reopened_pad.cx(), reopened_pad.cy()), "reopening");
        std::fs::remove_dir_all(dir).unwrap();
    }

}
