// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::slicer` (step 9: the session's side stays there).

#![allow(unused_imports)]
use os_model::{Channel, ChannelKind, Note, Project};
use crate::plugins::{Plugins, FX_KEY};
#[allow(unused_imports)]
use crate::slicer::*;

use crate::control::command::{Command, NoteIn};

/// Loads the loop and changes its pattern together, creating the selected pattern when it is still empty.
pub fn apply_dropped_loop(state: &mut crate::app::State, owner: u32, plugin: Vec<u8>, notes: &[os_hostlink::NoteOut]) -> Result<(), String> {
    const NAME: &str = crate::control::command::PLUGIN_STATE;
    let mut commands = vec![Command::SetPluginState { owner, state: plugin }];
    if let Some(dump) = auto_dump_on_drop(&state.session, owner, notes) {
        commands.push(dump);
    } else if !notes.is_empty() {
        commands.push(Command::AddPattern { name: None, color: None, number: Some(state.session.pattern()) });
        return crate::control_ui::command_then(state, NAME, commands, |state, _| {
            auto_dump_on_drop(&state.session, owner, notes).into_iter().collect()
        }).map(|_| ());
    }
    crate::control_ui::command(state, NAME, None, commands).map(|_| ())
}

/// Sends a newly dropped loop's Auto dump to the current pattern as part of the load's undo step.
fn auto_dump_on_drop(session: &crate::session::Session, owner: u32, notes: &[os_hostlink::NoteOut]) -> Option<Command> {
    if notes.is_empty() {
        return None;
    }
    let pattern = session.project.patterns.iter().find(|p| p.number == session.pattern())?.id.0;
    let ppq = f64::from(session.project.ppq.max(1));
    let notes = notes.iter().map(|n| NoteIn::of(&dumped_note(n, 0, 0.0, ppq), owner)).collect();
    Some(Command::SetNotes { pattern, channel: Some(owner), notes })
}

fn dumped_note(n: &os_hostlink::NoteOut, channel: u16, offset: f64, scale: f64) -> Note {
    let start = (offset + n.start * scale).round().max(0.0) as u32;
    let end = (offset + n.end * scale).round().max(0.0) as u32;
    let fine_pitch = (120 + n.cents / 10).clamp(0, 240) as u8;
    let pan = (64 + i16::from(n.pan)).clamp(0, 128) as u8;
    Note { length: end.saturating_sub(start), key: u16::from(n.key), velocity: n.velocity, fine_pitch, pan, ..Note::step(channel, start) }
}

impl crate::app::App {
    /// Hosts Lemon Slicer on every Fruity Slicer channel without an instance, started from the channel's saved state
    /// (a new instance's when it has none). A row waiting for the picker's own instance is left to it; a row whose
    /// instance failed is not tried again.
    pub fn sync_slicer(&mut self) {
        self.host(sync_slicer);
    }

    /// Notes a plugin sent for channel row `row` (Lemon Slicer's dump): they replace the channel's notes in the
    /// current pattern, positions rounded to the project's ticks, as one undo step. An effect's notes (`row` a mixer
    /// slot's key: Tesla's Convert to score) go to the selected channel.
    pub fn notes_from_plugin(&mut self, row: usize, notes: &[os_hostlink::NoteOut]) {
        self.notes_from_plugin_edit(row, notes, crate::presets::WindowEdit::Nothing);
    }

    #[cfg(plugin_windows)]
    pub(crate) fn notes_from_plugin_batch(&mut self, row: usize, batch: os_hostlink::NoteBatch) {
        if !batch.editor_edit {
            self.notes_from_plugin(row, &batch.notes);
            return;
        }
        let s = &mut self.state;
        let edit = s.session.plugins.state(row).map_or(crate::presets::WindowEdit::Unknown, |now| {
            s.editor_host.take_known(row, &now, s.session.history.changes())
        });
        self.notes_from_plugin_edit(row, &batch.notes, edit);
    }

    /// Apply an automatic dump and the editor change that generated it as one undo step.
    pub(crate) fn notes_from_plugin_edit(&mut self, row: usize, notes: &[os_hostlink::NoteOut], edit: crate::presets::WindowEdit) {
        use crate::control::command::{Taken, Thing};

        let from_effect = crate::plugins::fx_of(row).is_some();
        let row = if from_effect { self.state.selected_channel } else { row };
        let s = &mut self.state;
        let Some(ch) = s.session.project.channels.get(row).map(|c| c.index) else { return };
        if notes.is_empty() {
            return;
        }
        let ppq = f64::from(s.session.project.ppq.max(1));
        let range = (!from_effect && s.selected_channel == row).then_some(s.piano.range).flatten().filter(|&(start, end)| end > start);
        let (offset, scale) = range.map_or((0.0, ppq), |(start, end)| {
            let beats = notes.iter().map(|n| n.end).fold(0.0, f64::max);
            (f64::from(start), if beats > 0.0 { f64::from(end - start) / beats } else { ppq })
        });
        let before = crate::presets::window_edit_side(&mut s.session, row, edit, true);
        let pattern = s.session.pattern();
        let combined = before.and_then(|before| {
            crate::history::settle(&mut s.session);
            crate::control::settle_in(&mut s.session);
            let owner = crate::control::command::key_owner(&s.session, row).filter(|&id| id != 0)?;
            Some((Taken::Plugin(owner, Box::new(before)), s.session.project.pattern(pattern).cloned()))
        });
        if combined.is_none() {
            crate::piano::snapshot_as(&mut s.session, "Dump to piano roll");
        }
        let p = crate::piano::pattern_mut(&mut s.session);
        p.notes.retain(|n| n.channel != ch || range.is_some_and(|(a, b)| !(a..b).contains(&n.position)));
        p.notes.extend(notes.iter().map(|n| dumped_note(n, ch, offset, scale)));
        crate::piano::finish_edit(s);
        if let Some((plugin, before_pattern)) = combined {
            crate::control::settle_in(&mut s.session);
            let pattern = match before_pattern {
                Some(before) => Taken::Pattern(Box::new(before)),
                None => Taken::Gone(Thing::Pattern(s.session.project.pattern(pattern).unwrap().id.0)),
            };
            let undo = [pattern, plugin].into_iter().map(|value| Command::Put(Box::new(value))).collect();
            crate::history::record(&mut s.session, "Slicer edit and auto dump", crate::history::Snap::Commands(undo));
            crate::history::done_with(&mut s.session);
        }
        s.session.dirty = true;
        s.message = Some(format!("Dumped {} notes to the piano roll", notes.len()));
        self.invalidate();
    }
}

#[cfg(all(test, feature = "stock-slicer"))]
mod tests {
    use super::*;
    use crate::app::App;
    use lemon_slicer::state::{Slice, State, H_BEATS, H_BPM};
    use os_engine::SharedInstrument;

    /// A 1 s stereo 16-bit WAV at 44.1 kHz: a tone in its second half.
    fn loop_file(name: &str) -> std::path::PathBuf {
        let frames = 44100usize;
        let mut data = Vec::new();
        for i in 0..frames {
            let v = if i >= frames / 2 { ((i as f32 * 0.05).sin() * 16000.0) as i16 } else { 0 };
            data.extend(v.to_le_bytes());
            data.extend(v.to_le_bytes());
        }
        let mut fmt = Vec::new();
        for v in [1u16, 2] {
            fmt.extend(v.to_le_bytes());
        }
        fmt.extend(44100u32.to_le_bytes());
        fmt.extend((44100u32 * 4).to_le_bytes());
        fmt.extend(4u16.to_le_bytes());
        fmt.extend(16u16.to_le_bytes());
        let mut body = b"WAVE".to_vec();
        for (id, b) in [(b"fmt ", &fmt), (b"data", &data)] {
            body.extend(id);
            body.extend((b.len() as u32).to_le_bytes());
            body.extend(b);
        }
        let mut f = b"RIFF".to_vec();
        f.extend((body.len() as u32).to_le_bytes());
        f.extend(body);
        let p = std::env::temp_dir().join(format!("openstudio-slicer-{}-{name}.wav", std::process::id()));
        std::fs::write(&p, f).unwrap();
        p
    }

    /// A Fruity Slicer state for `path`: two slices (silence, then the tone), 2 beats at 120 BPM.
    fn state_for(path: &std::path::Path) -> Vec<u8> {
        let mut s = State::default();
        s.set_f32(H_BEATS, 2.0);
        s.set_f32(H_BPM, 120.0);
        s.set_path(&path.to_string_lossy());
        s.slices = vec![Slice { name: b"Rest".to_vec(), ..Slice::at(0) }, Slice::at(22050)];
        s.to_bytes()
    }

    /// A Fruity Slicer channel added in the app saves the original's new-channel state; one with a loop saves its
    /// bytes, and the reopened project hosts it again from them (the file's own spelling of the id kept).
    #[test]
    fn slicer_channels_save_and_reopen() {
        let file = std::env::temp_dir().join(format!("openstudio-slicer-{}.flp", std::process::id()));
        let wav = loop_file("reopen");
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        a.state.session.file = None;
        a.state.session.path = None;
        a.state.session.plugins.available = crate::plugins::builtin();
        let row = crate::projects::add_plugin_channel(a.state.session.project.get_mut(), LEMON_SLICER);
        let ch = &a.state.session.project.channels[row];
        assert_eq!((ch.kind, ch.plugin.as_deref()), (ChannelKind::Plugin, Some(FILE_NAME)));
        assert_eq!(crate::project_plugins::plugin_title(ch).as_deref(), Some(LEMON_SLICER));
        a.sync_slicer();
        assert!(a.state.session.hosted_rows.contains(&row));
        a.save_to(file.clone());
        let saved = os_flp::project::load(&os_flp::FlpFile::parse(&std::fs::read(&file).unwrap()).unwrap()).unwrap();
        assert_eq!(saved.channels[row].plugin_state.as_deref(), Some(lemon_slicer::params::default_state().as_slice()));

        let fl = state_for(&wav);
        assert!(a.state.session.plugins.set_state(row, &plugin_state(&crate::settings_file::store(), &fl)));
        a.state.session.project.get_mut().channels[row].plugin = Some("Fruity slicer".into());
        a.save_to(file.clone());
        let saved = os_flp::project::load(&os_flp::FlpFile::parse(&std::fs::read(&file).unwrap()).unwrap()).unwrap();
        assert_eq!(saved.channels[row].plugin.as_deref(), Some("Fruity slicer"));
        assert_eq!(saved.channels[row].plugin_state.as_deref(), Some(fl.as_slice()));
        let mut b = App::new(None);
        b.state.session.plugins.available = crate::plugins::builtin();
        b.open(file.clone());
        b.sync_slicer();
        assert!(b.state.session.hosted_rows.contains(&row), "{:?}", b.state.message);
        assert_eq!(b.state.session.plugins.slicer_file_state(row), Some(fl.clone()));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(wav);
    }

    /// A file Tesla sends to a new Lemon Slicer channel: a hosted Fruity Slicer channel named after the file, sliced at
    /// its regions, selected; undone, it goes (spec: plugins/tesla/README.md "Sending slices to Lemon Slicer").
    #[test]
    fn a_sent_file_becomes_a_sliced_slicer_channel() {
        use tesla::sample::{Cue, Format, Sample};
        let path = std::env::temp_dir().join(format!("openstudio-to-slicer-{}.wav", std::process::id()));
        let mut s = Sample::from_channels(44100, vec![vec![0.25; 44100]], Format::Int16);
        for (i, (pos, len)) in [(0usize, 11025usize), (11025, 11025), (22050, 22050)].into_iter().enumerate() {
            s.cues.push(Cue { id: i as u32 + 1, name: format!("Part {}", i + 1), pos, len: Some(len) });
        }
        std::fs::write(&path, tesla::wav::write(&s, tesla::wav::Depth::Own)).unwrap();
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        a.state.session.plugins.available = crate::plugins::builtin();
        let before = a.state.session.project.channels.len();
        a.sample_from_plugin(path.to_string_lossy().into_owned(), os_hostlink::AudioTo::Slicer);
        assert_eq!(a.state.session.project.channels.len(), before + 1, "{:?}", a.state.message);
        let row = before;
        let ch = &a.state.session.project.channels[row];
        assert!(is_slicer(ch));
        assert_eq!(ch.name.as_deref(), Some(format!("openstudio-to-slicer-{}", std::process::id()).as_str()));
        let st = State::parse(ch.plugin_state.as_deref().unwrap()).unwrap();
        assert_eq!(st.slices.iter().map(|s| s.start).collect::<Vec<_>>(), [0, 11025, 22050]);
        assert_eq!(st.slices[1].name(), "Part 2");
        assert_eq!(a.state.selected_channel, row);
        assert!(a.state.session.hosted_rows.contains(&row));
        assert!(a.state.message.as_deref().is_some_and(|m| m.contains("3 slices")));
        assert_eq!(crate::history_ui::undo(&mut a.state).as_deref(), Some(crate::history::ADD_CHANNEL));
        assert_eq!(a.state.session.project.channels.len(), before);
        let _ = std::fs::remove_file(&path);
    }

    /// A loop dropped on Lemon Slicer's window, from the system or the browser (Discord feedback 2026-10-30), replaces its
    /// loop and is sliced as its own Load does, on the same channel; a file it can't read leaves the loop as it was and
    /// says why; another plugin's window doesn't take it this way.
    #[test]
    fn a_dropped_loop_goes_into_the_slicer() {
        use tesla::sample::{Cue, Format, Sample};
        let first = std::env::temp_dir().join(format!("openstudio-drop-slicer-{}.wav", std::process::id()));
        let mut s = Sample::from_channels(44100, vec![vec![0.25; 44100]], Format::Int16);
        s.cues.push(Cue { id: 1, name: "Part 1".into(), pos: 0, len: Some(22050) });
        s.cues.push(Cue { id: 2, name: "Part 2".into(), pos: 22050, len: Some(22050) });
        std::fs::write(&first, tesla::wav::write(&s, tesla::wav::Depth::Own)).unwrap();
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        a.state.session.plugins.available = crate::plugins::builtin();
        a.sample_from_plugin(first.to_string_lossy().into_owned(), os_hostlink::AudioTo::Slicer);
        let row = a.state.session.project.channels.len() - 1;
        let channels = a.state.session.project.channels.len();
        let loaded = |a: &App| State::parse(&a.state.session.plugins.slicer_file_state(row).unwrap()).unwrap();
        let notes = |a: &App| {
            let ch = a.state.session.project.channels[row].index;
            crate::piano::notes(&a.state.session).iter().filter(|n| n.channel == ch).map(|n| (n.key, n.position, n.length)).collect::<Vec<_>>()
        };
        assert_eq!(loaded(&a).slices.len(), 2);
        let before_notes = notes(&a);

        let dropped = loop_file("dropped");
        a.state.session.plugin_edited = false;
        a.file_on_plugin_window(row, dropped.clone());
        // The state goes in on the next tick, as a command's does.
        a.host_commands();
        let st = loaded(&a);
        assert_eq!(notes(&a).len(), st.slices.len());
        assert_eq!(st.path(), dropped.to_string_lossy());
        assert!(!st.slices.is_empty() && st.slices.iter().all(|s| s.name() != "Part 2"), "sliced anew");
        assert_eq!(a.state.session.project.channels.len(), channels, "no new channel");
        assert!(a.state.message.as_deref().is_some_and(|m| m.contains("loaded in Lemon Slicer")), "{:?}", a.state.message);
        assert!(a.state.session.plugin_edited, "the project counts as changed");
        // One undo step: the loop before comes back, and redo brings the dropped one again.
        assert_eq!(a.state.session.history.newest_done(), Some(crate::control::command::PLUGIN_STATE));
        crate::history_ui::undo(&mut a.state);
        a.host_commands();
        assert_eq!(loaded(&a).path(), first.to_string_lossy(), "undone");
        assert_eq!(notes(&a), before_notes);
        crate::history_ui::redo(&mut a.state);
        a.host_commands();
        assert_eq!(loaded(&a).path(), dropped.to_string_lossy(), "redone");

        let bad = std::env::temp_dir().join(format!("openstudio-drop-slicer-{}.wav.txt", std::process::id()));
        std::fs::write(&bad, b"not audio").unwrap();
        assert!(a.loop_to_slicer(row, &bad.to_string_lossy()));
        assert_eq!(loaded(&a).path(), dropped.to_string_lossy(), "the loop stays");
        assert!(a.state.message.as_deref().is_some_and(|m| m.starts_with("Lemon Slicer: ")), "{:?}", a.state.message);
        assert!(!a.loop_to_slicer(0, &dropped.to_string_lossy()), "row 0 hosts no Lemon Slicer");

        a.state.session.set_pattern(4);
        assert!(a.state.session.project.pattern(4).is_none());
        assert!(a.loop_to_slicer(row, &first.to_string_lossy()));
        a.host_commands();
        assert_eq!(notes(&a).len(), 2);
        crate::history_ui::undo(&mut a.state);
        a.host_commands();
        assert!(a.state.session.project.pattern(4).is_none());
        assert_eq!(loaded(&a).path(), dropped.to_string_lossy());

        for p in [first, dropped, bad] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[cfg(all(plugin_windows, not(windows)))]
    #[test]
    fn a_slicer_timing_edit_and_its_auto_dump_are_one_undo() {
        let source = loop_file("timing-undo");
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        a.state.session.project.get_mut().ppq = 96;
        a.state.session.project.get_mut().tempo = Some(120.0);
        a.state.session.plugins.available = crate::plugins::builtin();
        let row = crate::projects::add_plugin_channel(a.state.session.project.get_mut(), LEMON_SLICER);
        a.sync_slicer();
        let mut loop_state = State::parse(&state_for(&source)).unwrap();
        loop_state.set_switch(lemon_slicer::state::T_AUTO_FIT, false);
        let set_state = |a: &App, loop_state: &State| {
            let blob = plugin_state(&a.state.session.settings, &loop_state.to_bytes());
            assert!(a.state.session.plugins.set_state(row, &blob));
        };
        let notes = |a: &App| {
            let channel = a.state.session.project.channels[row].index;
            crate::piano::notes(&a.state.session).iter().filter(|n| n.channel == channel)
                .map(|n| (n.key, n.position, n.length)).collect::<Vec<_>>()
        };
        set_state(&a, &loop_state);
        a.notes_from_plugin(row, &lemon_slicer::dump::automatic(&loop_state, 44100));
        let original_notes = notes(&a);
        assert_eq!(original_notes, [(60, 0, 96), (61, 96, 96)]);
        let area = 0x5eed_736c;
        let peer = os_hostlink::Peer::register(area, vec![os_hostlink::PageIcon::Sample], (100, 100), || {});
        a.state.editor_host.editors.entry(row).or_default().link = os_hostlink::Link::connect(area as isize);
        a.state.editor_host.refresh_known(&a.state.session.plugins, a.state.session.history.changes());
        let previous_raw = loop_state.to_bytes();
        let onset = |a: &App| {
            let session = &a.state.session;
            let mut library = os_engine::SampleLibrary::new(None);
            let mut engine = os_engine::Engine::with_instruments(
                &session.project, &mut library, 48000, os_engine::PlayMode::Pattern(session.pattern()), &session.plugins.instruments(),
            );
            engine.render_all(480).chunks_exact(2).position(|sample| sample[0].abs() > 0.1).unwrap()
        };
        assert!((24000..24100).contains(&onset(&a)));

        loop_state.set_f32(H_BEATS, 4.0);
        loop_state.set_f32(H_BPM, 240.0);
        set_state(&a, &loop_state);
        let next = lemon_slicer::dump::automatic(&loop_state, 44100);
        let token = os_hostlink::post_note_batch(os_hostlink::NoteBatch { notes: next.clone(), editor_edit: true });
        a.notes_from_plugin_batch(row, os_hostlink::take_note_batch(token).unwrap());
        assert_eq!(notes(&a), [(60, 0, 192), (61, 192, 192)]);
        crate::history_ui::undo(&mut a.state);
        a.host_commands();
        assert_eq!(a.state.session.plugins.slicer_file_state(row), Some(previous_raw));
        assert_eq!(notes(&a), original_notes, "undo restores the score together with the loop timing");
        let undone = onset(&a);
        crate::history_ui::redo(&mut a.state);
        a.host_commands();
        assert_eq!(a.state.session.plugins.slicer_file_state(row), Some(loop_state.to_bytes()));
        assert_eq!(notes(&a), [(60, 0, 192), (61, 192, 192)]);
        let redone = onset(&a);
        let native = source.with_extension("lemon");
        a.save_to(native.clone());
        let mut reopened = App::new(None);
        reopened.state.session.plugins.available = crate::plugins::builtin();
        reopened.open(native.clone());
        reopened.sync_slicer();
        assert_eq!(reopened.state.session.plugins.slicer_file_state(row), Some(loop_state.to_bytes()));
        assert_eq!(notes(&reopened), notes(&a));
        let saved = onset(&reopened);
        eprintln!("Slicer Auto Dump tone onset: undo {undone}, redo {redone}, reopen {saved}");
        assert!((24000..24100).contains(&undone));
        assert!((48000..48100).contains(&redone));
        assert_eq!(saved, redone);

        // Undo also removes a pattern created solely for the automatic dump.
        let previous = a.state.session.plugins.state(row).unwrap();
        a.state.session.set_pattern(7);
        assert!(a.state.session.project.pattern(7).is_none());
        a.notes_from_plugin_edit(row, &next, crate::presets::WindowEdit::From(previous));
        assert!(a.state.session.project.pattern(7).is_some());
        crate::history_ui::undo(&mut a.state);
        a.host_commands();
        assert!(a.state.session.project.pattern(7).is_none());
        peer.unregister();
        std::fs::remove_file(native).unwrap();
        std::fs::remove_file(source).unwrap();
    }

    /// The dump replaces the channel's notes in the current pattern (the other channels' stay), in ticks, as one undo
    /// step.
    #[test]
    fn dumped_notes_replace_the_channels_notes() {
        let mut a = App::new(None);
        a.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel(a.state.session.project.get_mut(), LEMON_SLICER);
        let ch = a.state.session.project.channels[row].index;
        let other = a.state.session.project.channels[0].index;
        a.state.session.project.get_mut().ppq = 96;
        let p = crate::piano::pattern_mut(&mut a.state.session);
        p.notes = vec![Note::step(ch, 0), Note::step(other, 48)];
        let notes: Vec<os_hostlink::NoteOut> = [(0.0, 0.5625, 60), (0.5625, 1.125, 61)]
            .into_iter()
            .map(|(start, end, key)| os_hostlink::NoteOut { start, end, key, velocity: 100, ..Default::default() })
            .collect();
        a.notes_from_plugin(row, &notes);
        let got: Vec<(u16, u32, u32, u16)> = crate::piano::notes(&a.state.session).iter().map(|n| (n.channel, n.position, n.length, n.key)).collect();
        assert_eq!(got, [(ch, 0, 54, 60), (other, 48, 0, 60), (ch, 54, 54, 61)]);
        assert!(crate::piano::undo(&mut a.state));
        assert_eq!(crate::piano::notes(&a.state.session).len(), 2);
        // An effect's notes (Tesla's Convert to score, from a mixer slot) go to the selected channel.
        a.state.selected_channel = 0;
        a.notes_from_plugin(crate::plugins::fx_key(0, 3), &notes[..1]);
        let mut got: Vec<(u16, u32, u16)> = crate::piano::notes(&a.state.session).iter().map(|n| (n.channel, n.position, n.key)).collect();
        got.sort();
        let mut want = vec![(ch, 0, 60), (other, 0, 60)];
        want.sort();
        assert_eq!(got, want);
    }

}
