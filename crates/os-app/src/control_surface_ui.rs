// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_engine::effects::control_surface::{self, Surface};

use crate::app::{App, Drag, State, Win};
use crate::control::command::Command;
use crate::edit::automation::surface_slot;
use crate::mixer::MCmd;
use crate::playlist::{Cmd, EditTarget, PItem, Popup};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    Name,
    Level,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Act {
    Level(u32, usize),
    Menu(u32, usize),
}

#[derive(Default)]
pub struct Editor {
    pub owner: u32,
    pub pos: (f32, f32),
    pub focus: usize,
    placed: bool,
}

pub fn read(s: &State, owner: u32) -> Option<Surface> {
    let (track, slot) = surface_slot(&s.session.project, owner)?;
    Surface::from_state(&s.session.project.mixer[track].slots[slot].as_ref()?.state)
}

/// Add a surface to the selected mixer track and open its controls.
pub fn add(s: &mut State) -> Option<String> {
    crate::control_ui::settle_ids(s);
    let track = crate::edit::mixer::track(&s.session, s.selected_mixer)?;
    let Some(slot) = track.slots.iter().position(Option::is_none) else {
        return Some("Every slot of this track is in use".into());
    };
    let c = Command::AddEffect { track: track.id.0, slot: Some(slot as u8), plugin: control_surface::NAME.into() };
    match crate::control_ui::command(s, "Add Control Surface", None, vec![c]) {
        Ok(_) => {
            open(s, slot as u8);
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
    let owner = crate::control::command::key_owner(&s.session, crate::plugins::fx_key(track, slot)).unwrap_or(0);
    if read(s, owner).is_none() {
        s.message = Some("Unsupported Control Surface state".into());
        return true;
    }
    if !s.control_surface.placed {
        let work = s.work_rect();
        let (w, h) = crate::views::control_surface::SIZE;
        s.control_surface.pos = ((work.cx() - w / 2.0).max(work.x).round(), (work.cy() - h / 2.0).max(work.y).round());
        s.control_surface.placed = true;
    }
    if s.control_surface.owner != owner {
        s.control_surface.focus = 0;
    }
    s.control_surface.owner = owner;
    s.raise(Win::ControlSurface);
    true
}

fn current(s: &State, owner: u32, output: usize) -> bool {
    s.shown(Win::ControlSurface) && s.control_surface.owner == owner && output < control_surface::COUNT
}

fn menu(s: &mut State, owner: u32, output: usize, (x, y): (f32, f32)) {
    if !current(s, owner, output) {
        return;
    }
    s.control_surface.focus = output;
    s.raise(Win::ControlSurface);
    let edit = |field| Cmd::Mixer(MCmd::EditSurfaceControl(owner, output, field));
    let items = vec![
        PItem::new("Set value...", edit(Field::Level)),
        PItem::new("Rename...", edit(Field::Name)).key("F2"),
    ];
    s.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
}

pub fn context(s: &mut State, act: Act, at: (f32, f32)) {
    let (Act::Level(owner, output) | Act::Menu(owner, output)) = act;
    menu(s, owner, output, at);
}

impl App {
    pub fn surface_act(&mut self, act: Act) {
        match act {
            Act::Menu(owner, output) => menu(&mut self.state, owner, output, self.mouse),
            Act::Level(owner, output) => {
                self.finish_surface_drag();
                if !current(&self.state, owner, output) {
                    return;
                }
                self.state.control_surface.focus = output;
                self.state.raise(Win::ControlSurface);
                self.drag = Some(Drag::SurfaceLevel(owner, output));
                self.surface_drag(owner, output, self.mouse.0);
            }
        }
        self.invalidate();
    }

    pub fn surface_drag(&mut self, owner: u32, output: usize, x: f32) {
        if !current(&self.state, owner, output) {
            self.finish_surface_drag();
            return;
        }
        let track = crate::views::control_surface::slider(&self.state, output);
        let level = (((x - track.x) / track.w).clamp(0.0, 1.0) * 10_000.0).round() as u16;
        if let Err(message) = set_level(&mut self.state, owner, output, level, Some(crate::history::Run::Surface(owner, output))) {
            self.finish_surface_drag();
            self.say(message);
        }
        self.damage_win(Win::ControlSurface);
    }

    pub fn finish_surface_drag(&mut self) {
        if let Some(Drag::SurfaceLevel(owner, output)) = self.drag {
            self.drag = None;
            self.state.session.history.end_run_of(crate::history::Run::Surface(owner, output));
        }
    }
}

fn set_level(s: &mut State, owner: u32, output: usize, level: u16, run: Option<crate::history::Run>) -> Result<(), String> {
    let surface = read(s, owner).ok_or("the Control Surface slot is gone")?;
    let control = surface.0.get(output).ok_or("no such surface control")?;
    if level == control.level {
        return Ok(());
    }
    let command = Command::SetSurfaceControl { owner, output, name: None, level: Some(level) };
    crate::control_ui::command(s, command.name(), run, vec![command]).map(|_| ())
}

pub fn key(s: &mut State, key: &crate::keys::Key, shift: bool) -> bool {
    use crate::keys::{Key, NamedKey};

    let owner = s.control_surface.owner;
    let output = s.control_surface.focus;
    match key {
        Key::Named(NamedKey::Tab) => {
            let step = if shift { control_surface::COUNT - 1 } else { 1 };
            s.control_surface.focus = (output + step) % control_surface::COUNT;
        }
        Key::Named(NamedKey::Enter | NamedKey::F2) => {
            if read(s, owner).is_some() {
                let r = crate::views::control_surface::slider(s, output);
                let field = if *key == Key::Named(NamedKey::F2) { Field::Name } else { Field::Level };
                edit(s, owner, output, field, (r.x, r.y));
            }
        }
        Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight) => {
            if let Some(surface) = read(s, owner) {
                let step = if *key == Key::Named(NamedKey::ArrowLeft) { -100 } else { 100 };
                let level = (i32::from(surface.0[output].level) + step).clamp(0, 10_000) as u16;
                s.message = set_level(s, owner, output, level, None).err();
            }
        }
        Key::Named(NamedKey::Escape) => s.hide(Win::ControlSurface),
        _ => return false,
    }
    true
}

pub fn edit(s: &mut State, owner: u32, output: usize, field: Field, at: (f32, f32)) {
    if !current(s, owner, output) {
        return;
    }
    crate::playlist::start_edit(s, EditTarget::SurfaceControl(owner, output, field), at);
    if let Some(edit) = &mut s.playlist.edit {
        edit.sel = true;
    }
}

pub fn edit_text(s: &State, owner: u32, output: usize, field: Field) -> String {
    let Some(surface) = read(s, owner) else { return String::new() };
    let Some(control) = surface.0.get(output) else { return String::new() };
    match field {
        Field::Name => control.name.clone(),
        Field::Level => format!("{:.2}%", f32::from(control.level) / 100.0),
    }
}

pub fn accept(s: &mut State, owner: u32, output: usize, field: Field, text: &str) -> Result<(), String> {
    let (name, level) = match field {
        Field::Name => (Some(text.into()), None),
        Field::Level => {
            let value = text.trim().trim_end_matches('%').trim().parse::<f64>()
                .ok().filter(|v| (0.0..=100.0).contains(v)).ok_or("Enter a control value from 0% to 100%")?;
            (None, Some((value * 100.0).round() as u16))
        }
    };
    let command = Command::SetSurfaceControl { owner, output, name, level };
    crate::control_ui::command(s, command.name(), None, vec![command]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{test_project, Action, App};
    use crate::keys::{Key, NamedKey};
    use crate::mixer::MHit;
    use os_model::target::TEMPO;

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
        assert_eq!((&*surface.0[2].name, surface.0[2].level), ("Motion", 7500));
        let link = &reopened.state.session.project.controller_links[0];
        assert_eq!((link.source_slot(), link.output(), link.target()), (Some((2, 0)), 2, TEMPO));
        assert_eq!(tempo(&reopened), 394.0);
    }
}
