// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use os_engine::effects::control_surface::{self, Surface};

use crate::app::State;
use crate::control::command::Command;
use crate::edit::automation::surface_slot;
use crate::mixer::MCmd;
use crate::playlist::{Cmd, EditTarget, PItem, Popup};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    Name,
    Level,
}

fn read(s: &State, owner: u32) -> Option<Surface> {
    let (track, slot) = surface_slot(&s.session.project, owner)?;
    Surface::from_state(&s.session.project.mixer[track].slots[slot].as_ref()?.state)
}

/// Add a surface to the selected mixer track and open its controls.
pub fn add(s: &mut State, at: (f32, f32)) -> Option<String> {
    crate::control_ui::settle_ids(s);
    let track = crate::edit::mixer::track(&s.session, s.selected_mixer)?;
    let Some(slot) = track.slots.iter().position(Option::is_none) else {
        return Some("Every slot of this track is in use".into());
    };
    let c = Command::AddEffect { track: track.id.0, slot: Some(slot as u8), plugin: control_surface::NAME.into() };
    match crate::control_ui::command(s, "Add Control Surface", None, vec![c]) {
        Ok(_) => {
            open(s, slot as u8, at);
            None
        }
        Err(message) => Some(message),
    }
}

/// Open the named outputs beside the mixer slot. Returns false for an ordinary effect.
pub fn open(s: &mut State, slot: u8, (x, y): (f32, f32)) -> bool {
    let track = s.selected_mixer;
    let is_surface = crate::edit::mixer::track(&s.session, track)
        .and_then(|track| track.slots.get(usize::from(slot))).and_then(Option::as_ref)
        .is_some_and(|effect| effect.name == control_surface::NAME);
    if !is_surface {
        return false;
    }
    crate::control_ui::settle_ids(s);
    let owner = crate::control::command::key_owner(&s.session, crate::plugins::fx_key(track, slot)).unwrap_or(0);
    let Some(surface) = read(s, owner) else {
        s.message = Some("Unsupported Control Surface state".into());
        return true;
    };
    let mut items = vec![PItem::head(control_surface::NAME)];
    for (output, control) in surface.0.iter().enumerate() {
        let edit = |field| Cmd::Mixer(MCmd::EditSurfaceControl(owner, output, field));
        items.push(PItem::sub(format!("{}  ·  {:.2}%", control.name, f32::from(control.level) / 100.0), vec![
            PItem::new("Set value...", edit(Field::Level)),
            PItem::new("Rename...", edit(Field::Name)),
        ]));
    }
    s.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
    true
}

pub fn edit(s: &mut State, owner: u32, output: usize, field: Field, at: (f32, f32)) {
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
            app.act(Action::PlPopup(3));
            app.act(Action::PlPopupSub(usize::from(field == Field::Name)));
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
