// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::path::{Path, PathBuf};

use os_session::container_preset::{self, Kind, Target};

use crate::app::{App, State, Win};
use crate::container::{CHANNEL, CONTAINER};
use crate::dialog::Then;
use crate::filedlg::{FileDlg, Mode};
use crate::playlist::{Cmd, PItem, Popup};
use crate::presets::{self, EXT, PCmd};

fn effect_target(s: &mut State, track: u16, slot: Option<u8>) -> Option<Target> {
    crate::mixer::track_ids(s);
    let track = crate::mixer::track(&s.session, track)?.id.0;
    Some(Target::Effect { track, slot })
}

pub fn menu(app: &mut App, t: u16, k: u8) {
    let s = &mut app.state;
    crate::control_ui::settle_ids(s);
    let Some(owner) = crate::edit::container::place_id(&s.session, t, k) else { return };
    let target = if k == CHANNEL { Some(Target::Rack) } else { effect_target(s, t, None) };
    let mut items = vec![PItem::new("Save preset as...", Cmd::Preset(PCmd::SaveContainer(owner.0)))];
    if let Some(target) = target {
        items.push(PItem::new("Open preset as new Container...", Cmd::Preset(PCmd::OpenContainer(target))));
    }
    let (x, y) = app.mouse;
    s.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
    app.invalidate();
}

pub fn save_dialog(app: &mut App, owner: u32) {
    let Some((track, slot)) = crate::edit::container::id_place(&app.state.session, owner) else { return };
    let name = crate::container::title(&app.state.session, track, slot).unwrap_or_else(|| CONTAINER.into());
    let dlg = FileDlg::new(Mode::Save, "Save Container preset", "preset", Then::SaveContainerPreset(owner))
        .filter("Lemon Studio preset", &[EXT])
        .start(preset_dir().as_deref())
        .name(&format!("{}.{EXT}", presets::folder_name(&name)));
    app.file_dialog(dlg);
}

pub fn open_dialog(app: &mut App, target: Target) {
    let dlg = FileDlg::new(Mode::Open, "Open Container preset", "preset", Then::OpenContainerPreset(target))
        .filter("Lemon Studio preset", &[EXT])
        .start(preset_dir().as_deref());
    app.file_dialog(dlg);
}

fn preset_dir() -> Option<PathBuf> {
    let dir = presets::dir_for(CONTAINER)?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

pub fn save(s: &State, owner: u32, path: PathBuf) -> String {
    let Some((track, slot)) = crate::edit::container::id_place(&s.session, owner) else { return "The Container is unavailable".into() };
    let Some(state) = crate::container::snapshot_state(&s.session, track, slot) else { return "The Container is unavailable".into() };
    let kind = if slot == CHANNEL { Kind::Rack } else { Kind::Effect };
    let path = presets::with_ext(path);
    match container_preset::save(&path, kind, &state) {
        Ok(()) => {
            crate::data_folder_ui::reread(s);
            format!("Saved preset {}", presets::shown_name(&path))
        }
        Err(e) => format!("Preset not saved: {e}"),
    }
}

pub fn insert(app: &mut App, target: Target, path: &Path) -> String {
    let state = match container_preset::read(path, target.kind()) {
        Ok(state) => state,
        Err(e) => return e,
    };
    let name = presets::shown_name(path);
    let command = crate::control::command::Command::InsertContainerPreset { target, name: name.clone(), state };
    let s = &mut app.state;
    let result = match crate::control_ui::command(s, command.name(), None, vec![command]) {
        Ok(mut results) => results.pop().unwrap_or_default(),
        Err(e) => return e.trim_start_matches("command 0: ").to_owned(),
    };
    match target {
        Target::Rack => {
            if let Some(row) = s.session.project.channels.iter().position(|ch| Some(u64::from(ch.id.0)) == result["channel"].as_u64()) {
                s.selected_channel = row;
                s.rack.select_only(row);
                crate::rack::autosize(s);
                crate::container_ui::show(s, row as u16, CHANNEL);
            }
        }
        Target::Effect { .. } => {
            if let (Some(track), Some(slot)) = (result["track"].as_u64(), result["index"].as_u64()) {
                crate::container_ui::show(s, track as u16, slot as u8);
            }
        }
    }
    app.invalidate();
    format!("Preset: {name}")
}

pub fn drop_preset(app: &mut App, path: &Path, win: Option<Win>, slot: Option<u8>) -> Option<String> {
    let target = match container_preset::kind_of(path)? {
        Kind::Rack if win == Some(Win::Mixer) => return Some("Drop this Container preset on the channel rack".into()),
        Kind::Rack => Target::Rack,
        Kind::Effect if win == Some(Win::ChannelRack) => return Some("Drop this Container preset on an empty mixer slot".into()),
        Kind::Effect => {
            let selected = app.state.selected_mixer;
            match effect_target(&mut app.state, selected, slot) {
                Some(target) => target,
                None => return Some("Select a mixer track for this Container preset".into()),
            }
        }
    };
    Some(insert(app, target, path))
}

#[cfg(all(test, feature = "stock-balance", feature = "stock-trio"))]
#[allow(deprecated)]
mod tests {
    use super::*;
    use crate::container::{self, AudioEndpoint, AudioRoute, CAct, Member};
    use os_engine::{HostedEffect, Instrument};

    fn app() -> App {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        app.reset_hosted();
        app.state.session.plugins.available = crate::plugins::builtin();
        app.state.session.plugins.effects = crate::plugins::builtin_effects();
        app.state.session.plugins.set_rate(48_000);
        app.state.plugdb.rebuild(&app.state.session.plugins);
        crate::mixer::select(&mut app.state, 2, false);
        app
    }

    fn tick(app: &mut App) {
        for _ in 0..3 {
            app.plugin_tick();
        }
    }

    fn pick(app: &mut App, label: &str, path: PathBuf) {
        use crate::app::Action;
        app.act(Action::Container(CAct::Presets));
        let index = app.state.playlist.popup.as_ref().unwrap().items.iter().position(|it| it.label == label).unwrap();
        crate::dialog::fake::answer(Some(path));
        app.act(Action::PlPopup(index));
    }

    fn effect_audio(app: &App, track: u16, slot: u8) -> (f32, f32) {
        let key = container::place_key(track, slot);
        let mut chain = app.state.session.plugins.containers[&key].fx.lock().unwrap();
        let (mut left, mut right) = ([0.0; 512], [0.0; 512]);
        for _ in 0..4 {
            left.fill(0.75);
            right.fill(0.5);
            chain.process_fx(48_000, &mut left, &mut right);
        }
        (left[511], right[511])
    }

    fn channel_audio(app: &App, row: u16) -> f32 {
        let key = container::place_key(row, CHANNEL);
        let mut chain = app.state.session.plugins.containers[&key].fx.lock().unwrap();
        Instrument::reset(&mut *chain);
        chain.note_on(0, 69, 0.8);
        let (mut left, mut right) = ([0.0; 512], [0.0; 512]);
        let mut peak = 0.0_f32;
        for _ in 0..4 {
            Instrument::process(&mut *chain, 48_000, &mut left, &mut right);
            peak = left.iter().chain(&right).fold(peak, |p, v| p.max(v.abs()));
        }
        Instrument::reset(&mut *chain);
        peak
    }

    #[test]
    fn container_presets_insert_fresh_graphs_and_reopen_native_audio() {
        use AudioEndpoint::{Input, Member as Port, Output};
        let dir = std::env::temp_dir().join(format!("lemon-container-presets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let effect = dir.join("Quarter stereo.ospreset");
        let rack = dir.join("Selected Trio.ospreset");
        let mut source = app();

        assert!(source.drop_container_on_slot(Some(0), false).is_none());
        let balance = source.state.session.plugins.effects.iter().position(|plug| plug.desc.name == "Lemon Balance").unwrap();
        assert!(source.add_member(0, balance, false).is_none());
        let session = &mut source.state.session;
        let mut members = container::members(session, 2, 0).unwrap();
        let missing = Member { id: 2, uid: "clap:missing.container.fixture".into(), name: "Unavailable".into(),
            wet: 1.0, state: vec![0xff, 0x42, 0, 0x17], ..Member::default() };
        members.push(missing.clone());
        *container::state_in_mut(session.project.get_mut(), 2, 0).unwrap() = container::encode(&members);
        let routes = [
            AudioRoute { from: Input, to: Port(1), gain: 1.0 },
            AudioRoute { from: Port(1), to: Output, gain: 0.5 },
            AudioRoute { from: Input, to: Output, gain: 0.25 },
        ];
        container::set_audio_routes(session, 2, 0, Some(&routes)).unwrap();
        tick(&mut source);
        let key = crate::container::member_key(&source.state.session, container::place_key(2, 0), 1).unwrap();
        assert!(effect_audio(&source, 2, 0).0 > 0.4);
        assert!(source.state.session.plugins.set_param_named(key, "Volume", 0.0));
        let expected = (0.1875, 0.125);
        assert_eq!(effect_audio(&source, 2, 0), expected);
        let model_state = container::state_in(&source.state.session.project, 2, 0).unwrap().to_vec();
        crate::container_ui::show(&mut source.state, 2, 0);
        pick(&mut source, "Save preset as...", effect.clone());
        assert_eq!(source.state.message.as_deref(), Some("Saved preset Quarter stereo"));
        assert_eq!(container::state_in(&source.state.session.project, 2, 0).unwrap(), model_state);
        let saved = container_preset::read(&effect, Kind::Effect).unwrap();
        let members = container::decode(&saved).unwrap();
        assert_eq!(members[0].state, source.state.session.plugins.state(key).unwrap());
        assert_eq!(members[1], missing);

        assert!(source.drop_container_on_rack(None, false).is_none());
        let source_row = source.state.selected_channel as u16;
        let trio = source.state.session.plugins.index_of(crate::osc3::LEMON_TRIO).unwrap();
        let selected_mixer = source.state.selected_mixer;
        source.state.selected_mixer = source_row;
        source.add_member(CHANNEL, trio, true);
        source.add_member(CHANNEL, trio, true);
        source.state.selected_mixer = selected_mixer;
        let rack_routes = [AudioRoute { from: Port(2), to: Output, gain: 0.5 }];
        container::set_audio_routes(&mut source.state.session, source_row, CHANNEL, Some(&rack_routes)).unwrap();
        container::set_note_inputs(&mut source.state.session, source_row, Some(vec![2])).unwrap();
        tick(&mut source);
        assert!(channel_audio(&source, source_row) > 0.01);
        pick(&mut source, "Save preset as...", rack.clone());
        assert_eq!(source.state.message.as_deref(), Some("Saved preset Selected Trio"));

        let mut target = app();
        let channel_count = target.state.session.project.channels.len();
        let previous_channels = target.state.session.project.channels.clone();
        let target_track = effect_target(&mut target.state, 3, Some(2)).unwrap();
        target.state.session.project.get_mut().controller_links.push(os_model::ControllerLink::new(0, 0, os_model::target::MAIN_VOLUME));
        let previous_links = target.state.session.project.controller_links.clone();
        let existing_slot_ids: Vec<_> = target.state.session.project.mixer.iter()
            .flat_map(|track| track.slots.iter().flatten().map(|slot| slot.id.0)).collect();
        assert_eq!(insert(&mut target, target_track, &rack), "Open this Container preset in the channel rack");
        assert!(crate::mixer::track(&target.state.session, 3).unwrap().slots[2].is_none());
        crate::dialog::fake::answer(Some(effect.clone()));
        open_dialog(&mut target, target_track);
        assert_eq!(target.state.message.as_deref(), Some("Preset: Quarter stereo"));
        let fresh = crate::edit::container::place_id(&target.state.session, 3, 2).unwrap().0;
        assert_ne!(fresh, 0);
        assert!(!existing_slot_ids.contains(&fresh));
        let history = target.state.session.history.done;
        assert!(insert(&mut target, target_track, &effect).contains("empty mixer slot"));
        assert_eq!(history, target.state.session.history.done);
        assert_eq!(crate::history_ui::undo(&mut target.state).as_deref(), Some("Add Container preset"));
        assert!(crate::mixer::track(&target.state.session, 3).unwrap().slots[2].is_none());
        assert_eq!(crate::history_ui::redo(&mut target.state).as_deref(), Some("Add Container preset"));
        assert_eq!(crate::edit::container::place_id(&target.state.session, 3, 2).map(|id| id.0), Some(fresh));
        assert_eq!(target.state.session.project.controller_links, previous_links);
        assert_eq!(target.state.session.project.channels, previous_channels);
        target.drop_file(rack.clone());
        assert_eq!(target.state.message.as_deref(), Some("Preset: Selected Trio"));
        let row = channel_count as u16;
        let id = target.state.session.project.channels[channel_count].id.0;
        assert_ne!(id, 0);
        assert!(!previous_channels.iter().any(|ch| ch.id.0 == id));
        assert_eq!(crate::history_ui::undo(&mut target.state).as_deref(), Some("Add Container preset"));
        assert_eq!(target.state.session.project.channels, previous_channels);
        assert_eq!(crate::history_ui::redo(&mut target.state).as_deref(), Some("Add Container preset"));
        assert_eq!(target.state.session.project.channels[channel_count].id.0, id);
        tick(&mut target);
        assert_eq!(container::audio_routes(&target.state.session, 3, 2), Some(routes.to_vec()));
        assert_eq!(effect_audio(&target, 3, 2), expected);
        assert_eq!(container::note_inputs(&target.state.session, row), Some(vec![2]));
        assert!(channel_audio(&target, row) > 0.01);

        let path = dir.join("Preset audio.lemon");
        target.save_to(path.clone());
        let mut reopened = app();
        reopened.open(path.clone());
        tick(&mut reopened);
        assert_eq!(reopened.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(effect_audio(&reopened, 3, 2), expected);
        assert_eq!(container::audio_routes(&reopened.state.session, row, CHANNEL), Some(rack_routes.to_vec()));
        assert_eq!(container::note_inputs(&reopened.state.session, row), Some(vec![2]));
        assert!(channel_audio(&reopened, row) > 0.01);
        assert_eq!(container::members(&reopened.state.session, 3, 2).unwrap()[1], missing);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
