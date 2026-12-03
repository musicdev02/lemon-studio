// Copyright (C) 2026 ItsAlphaNeon
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::lemon_midi_out` (step 9: the session's side stays there).

#![allow(unused_imports)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use crossbeam_queue::ArrayQueue;
use os_engine::{Instrument, TransportInfo};
use os_model::{Channel, ChannelKind};
#[allow(unused_imports)]
use crate::lemon_midi_out::*;

const RESET_CHOICES: [(u32, &str); 6] = [
    (RESET_PROGRAM, "Send program and banks"),
    (RESET_PAN, "Send pan"),
    (RESET_VOLUME, "Send volume"),
    (RESET_PITCH, "Center pitch bend"),
    (RESET_RANGE, "Send pitch bend range"),
    (RESET_CUT, "Cut sounding notes"),
];

impl crate::app::App {
    /// Every MIDI Out channel has its instrument, with the channel's settings and levels; rows that are no longer MIDI
    /// Out channels lose theirs. Runs every tick.
    pub fn sync_midi_outs(&mut self) {
        self.host(sync_midi_outs);
    }

    pub(crate) fn midi_out_reset_menu(&mut self, row: usize) {
        use crate::playlist::{Cmd, Mark, PItem, Popup};

        crate::control_ui::settle_ids(&mut self.state);
        let p = &self.state.session.project;
        let Some(settings) = row_settings(p, row) else { return };
        let owner = p.channels[row].id.0;
        let mut items = vec![PItem::new("Send current values", Cmd::MidiOutSendNow(owner)), PItem::sep()];
        for (flag, title) in RESET_CHOICES {
            items.push(PItem::new(title, Cmd::MidiOutReset(owner, flag)).mark(Mark::Check(settings.unticked & flag == 0)));
        }
        let (x, y) = self.mouse;
        self.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    pub(crate) fn midi_out_reset(&mut self, owner: u32, flag: u32) -> Option<String> {
        use crate::control::command::Command;

        let s = &mut self.state;
        let row = s.session.project.channels.iter().position(|c| c.id.0 == owner)?;
        let old = row_settings(&s.session.project, row)?;
        let command = Command::SetMidiOut {
            channel: owner, midi_channel: None, port: None, patch: None, bank: None, bank2: None,
            send_levels: None, map_color: None, reset_unticked: Some(old.unticked ^ flag),
        };
        crate::control_ui::command(s, "MIDI Out reset option", None, vec![command]).err()
    }

    pub(crate) fn midi_out_send_now(&mut self, owner: u32) -> Option<String> {
        let row = self.state.session.project.channels.iter().position(|c| c.id.0 == owner)?;
        row_settings(&self.state.session.project, row)?;
        self.sync_midi_outs();
        let inst = self.state.session.plugins.midi_outs.get(&row)?;
        let Ok(mut inst) = inst.lock() else { return Some("MIDI Out is unavailable".into()) };
        inst.send_current_settings();
        Some("Sent MIDI Out reset values".into())
    }

    /// ADD ▸ MIDI Out (spec §6.2): a MIDI Out channel on the master track, its window open. One undo step, "Add
    /// channel".
    pub fn add_midi_out(&mut self) -> Option<String> {
        use crate::control::command::Command;
        let s = &mut self.state;
        crate::mixer::track_ids(s);
        let c = Command::AddChannel { name: None, plugin: Some(LEMON_MIDI_OUT.into()), sample: None, track: None, kind: None, color: None, target: None, points: Vec::new(), children: Vec::new() };
        let id = match crate::control_ui::command(s, crate::history::ADD_CHANNEL, None, vec![c]) {
            Ok(r) => r.first().and_then(|v| v["channel"].as_u64())? as u32,
            Err(e) => return Some(e),
        };
        let row = s.session.project.channels.iter().position(|c| c.id.0 == id)?;
        s.selected_channel = row;
        s.rack.select_only(row);
        crate::rack::autosize(s);
        self.open_channel_window(row);
        Some("Added a MIDI Out channel (Lemon MIDI Out)".into())
    }

    /// TOOLS ▸ Set up for MIDI export: the question first (spec: ui/menus.md "Prepare for MIDI export").
    pub fn ask_midi_export(&mut self) {
        use crate::dialog::{spans, Answer, Kind, Msg, Then};
        self.show_msg(Msg::new(Kind::Question, "Confirm", spans(&[PREP_CONFIRM]), &[Answer::Ok, Answer::Cancel], Then::MidiExportConfirm));
    }

    /// Ok to the question (spec §6.6): every sampler and instrument plugin channel becomes a MIDI Out channel, MIDI
    /// channel 1, 2, 3 … in rack order (the 17th is 1 again), port 0, patch 1, on the master track, each with a cut
    /// group of its own (§4); names, places and notes stay. One undo step: the channels take new ids, so their old
    /// instruments, kept by the old ones (`Plugins::keep`), come back with an undo (`control::host`).
    pub fn prepare_midi_export(&mut self) -> String {
        let rows: Vec<usize> = self.state.session.project.channels.iter().enumerate().filter(|(_, c)| matches!(c.kind, ChannelKind::Sampler | ChannelKind::Plugin)).map(|(r, _)| r).collect();
        if rows.is_empty() {
            return "No channels to set up for MIDI export".into();
        }
        use crate::control::command::Command;
        let s = &mut self.state;
        crate::mixer::track_ids(s);
        let groups = cut_groups(&rows.iter().map(|&r| s.session.project.channels[r].misc.cut).collect::<Vec<_>>());
        let ids: Vec<u32> = rows.iter().map(|&r| s.session.project.channels[r].id.0).collect();
        let first = ids.iter().map(|&channel| Command::ReplaceInstrument { channel, plugin: Some(LEMON_MIDI_OUT.into()) }).collect();
        // The replaced channels' new ids, in order: each a MIDI channel of its own and a cut group of its own.
        let then = |_: &crate::app::State, r: &[serde_json::Value]| {
            r.iter()
                .filter_map(|v| v["channel"].as_u64())
                .enumerate()
                .flat_map(|(i, id)| {
                    let channel = id as u32;
                    let mut cut = Command::set_channel(channel);
                    if let Command::SetChannel { cut: c, cut_by: b, .. } = &mut cut {
                        (*c, *b) = (Some(groups[i]), Some(groups[i]));
                    }
                    let out = Command::SetMidiOut { channel, midi_channel: Some((i % 16) as u8), port: None, patch: None, bank: None, bank2: None, send_levels: None, map_color: None, reset_unticked: None };
                    [out, cut]
                })
                .collect()
        };
        if let Err(e) = crate::control_ui::command_then(s, PREP_LABEL, first, then) {
            return e;
        }
        self.sync_midi_outs();
        self.open_channel_window(rows[0]);
        let n = rows.len();
        format!("Set up for MIDI export: {n} channel{} now play{} Lemon MIDI Out", if n == 1 { "" } else { "s" }, if n == 1 { "s" } else { "" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::app::App;
    use crate::knobs::KnobId;

    fn app() -> App {
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        a.state.session.file = None;
        a.state.session.path = None;
        a.state.session.plugins = crate::plugins::Plugins::default();
        a.state.session.plugins.available = crate::plugins::builtin();
        a
    }

    #[test]
    fn midi_out_reset_menu_edits_the_saved_options_and_sends_to_the_selected_port() {
        use crate::{app::Action, playlist::Mark};

        let dir = std::env::temp_dir().join(format!("lemon-midi-reset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Reset settings.lemon");
        let mut app = app();
        assert!(app.add_midi_out().is_some());
        let row = app.state.plugin_channel;
        let settings = Settings { port: 9, channel: 6, patch: 41, bank: [3, 4], ..Settings::default() };
        let p = app.state.session.project.get_mut();
        assert!(set_row_settings(p, row, &settings));
        p.channels[row].volume = 0.5;
        p.channels[row].pan = -0.25;
        p.channels[row].misc.pitch_range = 12;
        let sink = Arc::new(ArrayQueue::new(64));
        let inst = Arc::new(std::sync::Mutex::new(MidiOutInstrument::new(Live::of(&p.channels[row]), sink.clone())));
        app.state.session.plugins.midi_outs.insert(row, inst.clone());

        let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
        let click = |app: &mut App, canvas: &mut os_ui::Canvas, action| {
            app.paint(canvas, None);
            let hit = app.hits.iter().rev().find(|h| h.action == action).unwrap().rect;
            app.mouse_move(hit.cx(), hit.cy());
            app.mouse_down();
            app.mouse_up();
        };
        let select = |app: &mut App, canvas: &mut os_ui::Canvas, label| {
            click(app, canvas, Action::MidiOutResetMenu(row));
            let items = &app.state.playlist.popup.as_ref().unwrap().items;
            let (index, item) = items.iter().enumerate().find(|(_, item)| item.label == label).unwrap();
            let mark = item.mark;
            click(app, canvas, Action::PlPopup(index));
            mark
        };
        assert_eq!(select(&mut app, &mut canvas, "Send program and banks"), Mark::Check(true));
        assert_eq!(row_settings(&app.state.session.project, row).unwrap().unticked, RESET_PROGRAM);
        app.undo_key(false);
        assert_eq!(row_settings(&app.state.session.project, row), Some(settings));
        app.undo_key(true);
        assert_eq!(row_settings(&app.state.session.project, row), Some(Settings { unticked: RESET_PROGRAM, ..settings }));

        inst.lock().unwrap().note_on(0, 60, 0.5);
        assert_eq!(sink.pop().map(|o| o.bytes), Some([0x96, 60, 64]));
        assert_eq!(select(&mut app, &mut canvas, "Send current values"), Mark::None);
        let received: Vec<_> = std::iter::from_fn(|| sink.pop()).collect();
        assert!(received.iter().all(|m| m.port == 9));
        assert_eq!(received.iter().map(|m| m.bytes).collect::<Vec<_>>(), [
            [0x86, 60, 64], [0xb6, 10, 48], [0xb6, 7, 64], [0xe6, 0, 64], [0xb6, 101, 0], [0xb6, 100, 0], [0xb6, 6, 12],
        ]);

        assert!(app.save_to_result(path.clone()), "{:?}", app.state.message);
        let mut restored = App::new(None);
        restored.open(path.clone());
        assert_eq!(restored.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(row_settings(&restored.state.session.project, row), Some(Settings { unticked: RESET_PROGRAM, ..settings }));
        assert_eq!(restored.state.session.project.channels[row].misc.pitch_range, 12);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn piano_roll_drum_labels_follow_midi_out_channel_and_color_after_reopen() {
        use crate::app::{Action, Win};
        use os_model::Note;

        let dir = std::env::temp_dir().join(format!("lemon-midi-drum-labels-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Percussion.lemon");
        let mut app = app();
        assert!(app.add_midi_out().is_some());
        let row = app.state.plugin_channel;
        let channel = app.state.session.project.channels[row].index;
        let settings = Settings { channel: 9, ..Settings::default() };
        set_row_settings(app.state.session.project.get_mut(), row, &settings);
        crate::piano::pattern_mut(&mut app.state.session).notes = vec![
            Note { key: 36, length: 72, group: 2, ..Note::step(channel, 0) },
            Note { key: 42, length: 72, group: 9, ..Note::step(channel, 96) },
        ];
        app.state.raise(Win::PianoRoll);
        crate::piano::center_keys(&mut app.state, 400.0);
        let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
        let labels = |app: &mut App, canvas: &mut os_ui::Canvas| {
            app.paint(canvas, None);
            (0..2).map(|i| {
                app.hits.iter().find(|h| h.action == Action::PianoNote(i)).unwrap().hint.to_string()
            }).collect::<Vec<_>>()
        };
        let keyboard_name = |app: &mut App, key| {
            let keys = app.hits.iter().find(|h| h.action == Action::PianoKeys).unwrap().rect;
            let grid = app.piano_geom().unwrap();
            app.mouse_move(keys.cx(), grid.y_of(key) + grid.row / 2.0);
            app.hint.to_string()
        };
        let fixed = labels(&mut app, &mut canvas);
        assert!(fixed[0].starts_with("Bass Drum 1 ") && fixed[1].starts_with("Closed Hi-Hat "));
        assert_eq!(keyboard_name(&mut app, 36), "Bass Drum 1 / 36");

        let settings = Settings { channel: 4, map_color: true, ..settings };
        set_row_settings(app.state.session.project.get_mut(), row, &settings);
        app.state.piano.colour = 9;
        let mapped = labels(&mut app, &mut canvas);
        let note_name = crate::note_names::note_name(&app.state.session.settings, 36);
        assert!(mapped[0].starts_with(&note_name));
        assert!(mapped[1].starts_with("Closed Hi-Hat "));
        assert_eq!(keyboard_name(&mut app, 42), "Closed Hi-Hat / 42");
        assert!(app.save_to_result(path.clone()), "{:?}", app.state.message);

        let mut reopened = App::new(None);
        reopened.open(path.clone());
        assert_eq!(row_settings(&reopened.state.session.project, row), Some(settings));
        reopened.state.selected_channel = row;
        reopened.state.piano.colour = 9;
        reopened.state.raise(Win::PianoRoll);
        crate::piano::center_keys(&mut reopened.state, 400.0);
        assert_eq!(labels(&mut reopened, &mut canvas), mapped);
        assert_eq!(keyboard_name(&mut reopened, 42), "Closed Hi-Hat / 42");
        assert_eq!(drum_name(35), Some("Acoustic Bass Drum"));
        assert_eq!(drum_name(81), Some("Open Triangle"));
        assert_eq!(drum_name(82), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// ADD ▸ MIDI Out makes a channel holding the original's plugin and default state; the window's knobs edit the
    /// state in place; a save keeps it byte for byte and a reopened project plays it again (spec §6.1-6.3).
    #[test]
    fn midi_out_channels_save_and_reopen() {
        let path = std::env::temp_dir().join(format!("lemon-midi-out-{}.flp", std::process::id()));
        let mut a = app();
        a.add_midi_out();
        let row = a.state.session.project.channels.len() - 1;
        let ch = &a.state.session.project.channels[row];
        assert!(is_midi_out(ch));
        assert_eq!((ch.name.as_deref(), ch.plugin.as_deref(), ch.mixer_track, ch.color), (Some(LEMON_MIDI_OUT), Some(FILE_NAME), 0, Some(COLOR)));
        assert_eq!(ch.plugin_state.as_deref(), Some(default_state().as_slice()));
        assert_eq!(crate::project_plugins::plugin_title(ch).as_deref(), Some("Lemon MIDI Out"));
        assert!(a.state.shown(crate::app::Win::Plugin) && a.state.plugin_channel == row, "its window opens");
        // The window's values.
        a.state.set_knob(KnobId::MidiOut(row, MoKnob::Channel), 9.0 / 15.0);
        a.state.set_knob(KnobId::MidiOut(row, MoKnob::Port), 5.0 / 255.0);
        a.state.set_knob(KnobId::MidiOut(row, MoKnob::Patch), 34.0 / 128.0);
        a.state.set_knob(KnobId::MidiOut(row, MoKnob::Bank), 0.0);
        a.state.set_knob(KnobId::MidiOut(row, MoKnob::Bank2), 3.0 / 128.0);
        assert_eq!(a.state.knob_text(KnobId::MidiOut(row, MoKnob::Patch)), "MIDI Out patch: 34 Electric Bass (finger)");
        assert_eq!(a.state.knob_text(KnobId::MidiOut(row, MoKnob::Channel)), "MIDI Out channel: 10");
        assert_eq!(a.state.knob_text(KnobId::MidiOut(row, MoKnob::Bank)), "MIDI Out bank: ---");
        let want = Settings { channel: 9, port: 5, patch: 34, bank: [-1, 2], ..Settings::default() };
        assert_eq!(row_settings(&a.state.session.project, row), Some(want));
        // Its instrument follows the settings.
        a.sync_midi_outs();
        assert_eq!(a.state.session.plugins.midi_outs.get(&row).map(|i| i.lock().unwrap().live.settings), Some(want));
        assert!(a.state.session.plugins.instruments().iter().any(|(r, _)| *r == row));
        let state = a.state.session.project.channels[row].plugin_state.clone().unwrap();
        assert_eq!(state.len(), 967);

        a.save_to(path.clone());
        assert!(a.state.message.as_deref().is_some_and(|m| m.starts_with("Saved")), "{:?}", a.state.message);
        let saved = os_flp::project::load(&os_flp::FlpFile::parse(&std::fs::read(&path).unwrap()).unwrap()).unwrap();
        let ch = &saved.channels[row];
        assert_eq!((ch.kind, ch.plugin.as_deref(), ch.plugin_state.as_deref()), (ChannelKind::Plugin, Some(FILE_NAME), Some(state.as_slice())));

        // Reopened: played again, not looked for as an installed plugin; saved again unchanged.
        let mut b = App::new(None);
        b.state.session.plugins.available = crate::plugins::builtin();
        b.open(path.clone());
        b.sync_native();
        b.sync_midi_outs();
        assert!(b.state.session.plugins.midi_outs.contains_key(&row) && !b.state.session.hosted_rows.contains(&row), "{:?}", b.state.message);
        assert_eq!(row_settings(&b.state.session.project, row), Some(want));
        b.save_to(path.clone());
        let again = os_flp::project::load(&os_flp::FlpFile::parse(&std::fs::read(&path).unwrap()).unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(again.channels[row], saved.channels[row]);
    }

    /// TOOLS ▸ Set up for MIDI export (spec: ui/menus.md, plugins/midi-out.md §6.6): the question, then every sampler
    /// and instrument channel is a MIDI Out channel on MIDI channel 1, 2, 3 … with its own cut group, its name kept;
    /// an automation clip channel is left alone. One undo step brings the channels and their instruments back.
    #[test]
    fn set_up_for_midi_export() {
        let mut a = app();
        // The five samplers, then a Lemon Trio and an automation clip channel.
        let trio = crate::projects::add_plugin_channel(a.state.session.project.get_mut(), crate::osc3::LEMON_TRIO);
        let auto = crate::projects::add_channel(a.state.session.project.get_mut());
        a.state.session.project.get_mut().channels[auto].kind = ChannelKind::Automation;
        a.state.session.project.get_mut().channels[1].misc.cut = 4;
        for _ in 0..4 {
            a.plugin_tick();
        }
        let hosted_before = a.state.session.hosted_rows.clone();
        assert!(hosted_before.contains(&0), "{hosted_before:?}");
        assert_eq!(hosted_before.contains(&trio), cfg!(feature = "stock-trio"));
        let before = a.state.session.project.channels.clone();

        a.ask_midi_export();
        let Some(crate::dialog::Body::Msg(m)) = a.state.dialogs.last().map(|d| &d.body) else { panic!("the question") };
        assert_eq!((m.title.as_str(), m.text[0].0.as_str(), &m.then), ("Confirm", PREP_CONFIRM, &crate::dialog::Then::MidiExportConfirm));
        a.state.dialogs.clear();

        let msg = a.prepare_midi_export();
        assert_eq!(msg, "Set up for MIDI export: 6 channels now play Lemon MIDI Out");
        let p = &a.state.session.project;
        for (i, ch) in p.channels[..=trio].iter().enumerate() {
            assert!(is_midi_out(ch), "row {i}");
            assert_eq!(ch.name, before[i].name);
            assert_eq!((ch.mixer_track, ch.color, ch.sample_path.as_deref()), (0, Some(COLOR), None));
            assert_eq!(row_settings(p, i), Some(Settings { channel: i as u8, ..Settings::default() }));
        }
        let groups: Vec<u32> = p.channels[..=trio].iter().map(|c| c.misc.cut).collect();
        assert_eq!(groups, vec![1, 4, 2, 3, 5, 6]);
        assert_eq!(p.channels[auto], before[auto]);
        assert!(!a.state.session.hosted_rows.iter().any(|&r| r <= trio), "the instruments went");
        assert_eq!(a.state.session.plugins.midi_outs.len(), 6);
        assert!(a.state.shown(crate::app::Win::Plugin) && a.state.plugin_channel == 0);
        assert_eq!(a.state.session.history.entries(&crate::settings_file::store()).last().map(|e| e.1), Some(PREP_LABEL));

        a.undo_key(false);
        for _ in 0..4 {
            a.plugin_tick();
        }
        for (i, ch) in a.state.session.project.channels.iter().enumerate() {
            assert_eq!(ch, &before[i], "row {i} back");
        }
        assert_eq!(a.state.session.hosted_rows, hosted_before, "the same instruments are back");
        assert!(a.state.session.plugins.midi_outs.is_empty());
    }

    /// Sampler channels of an opened file, set up for MIDI export and saved: the file's channels are MIDI Out channels
    /// with their states, their names and their notes, no sample, on the master track.
    #[test]
    fn set_up_for_midi_export_saves() {
        let dir = std::env::temp_dir().join(format!("lemon-midi-out-prep-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let (first, second) = (dir.join("a.flp"), dir.join("b.flp"));
        let mut a = app();
        a.state.session.project.get_mut().patterns[0].notes.push(os_model::Note { length: 48, key: 60, ..os_model::Note::step(2, 0) });
        a.save_to(first.clone());
        let mut b = App::new(None);
        b.state.session.plugins.available = crate::plugins::builtin();
        b.open(first.clone());
        assert!(b.state.session.project.channels.iter().all(|c| c.rack.origin.is_some()));
        b.prepare_midi_export();
        let states: Vec<Option<Vec<u8>>> = b.state.session.project.channels.iter().map(|c| c.plugin_state.clone()).collect();
        b.save_to(second.clone());
        assert!(b.state.message.as_deref().is_some_and(|m| m.starts_with("Saved")), "{:?}", b.state.message);
        let saved = os_flp::project::load(&os_flp::FlpFile::parse(&std::fs::read(&second).unwrap()).unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let names = ["Kick", "Clap", "Hat", "Snare", "Pluck"];
        assert_eq!(saved.channels.len(), 5);
        for (i, ch) in saved.channels.iter().enumerate() {
            assert!(is_midi_out(ch), "row {i}: {:?} {:?}", ch.kind, ch.plugin);
            assert_eq!((ch.name.as_deref(), ch.sample_path.as_deref(), ch.mixer_track), (Some(names[i]), None, 0));
            assert_eq!(ch.plugin_state, states[i]);
            assert_eq!(settings(ch.plugin_state.as_deref().unwrap()).channel, i as u8);
        }
        assert_eq!(saved.patterns[0].notes.len(), 1);
    }

    /// A MIDI Out check flips with a click, one undo step; a value is a knob step (spec §6.3).
    #[test]
    fn midi_out_settings_undo() {
        let mut a = app();
        a.add_midi_out();
        let row = a.state.session.project.channels.len() - 1;
        let id = KnobId::MidiOut(row, MoKnob::SendLevels);
        crate::history::knob(&mut a.state.session, id, false);
        a.state.set_knob(id, 0.0);
        assert!(!row_settings(&a.state.session.project, row).unwrap().send_levels);
        a.undo_key(false);
        assert!(row_settings(&a.state.session.project, row).unwrap().send_levels);
        assert_eq!(a.state.session.project.channels[row].plugin_state.as_deref(), Some(default_state().as_slice()));
    }
}
