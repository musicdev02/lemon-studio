// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Slicer in Lemon Studio: compiled in like Citrus, it plays every Fruity Slicer channel of a project (started
//! from the state the file holds, its loop opened from the stored path) and every one added from the picker; saving
//! writes the state it plays back into the channel, so the file keeps its own plugin with its loop and slices. The
//! dump to the piano roll arrives through the host link (`Notes`) and replaces the channel's notes in the current
//! pattern.
//!
// spec: plugins/lemon-slicer.md §4 (dump), §6 (app integration); plugins/fruity-slicer.md §1

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use os_model::{Channel, ChannelKind, Project};

use crate::plugins::{Plugins, FX_KEY};
#[cfg(feature = "stock-slicer")]
use os_flp::wrapper;

/// The built-in plugin's name (picker, window title).
pub const LEMON_SLICER: &str = "Lemon Slicer";
/// The plugin id project files store for it (event 201); FL's own demos also store "Fruity slicer".
pub const FILE_NAME: &str = "Fruity Slicer";

/// Whether file id `id` names the original's slicer (any case).
pub fn is_file_name(id: &str) -> bool {
    id.eq_ignore_ascii_case(FILE_NAME)
}

/// Whether a channel holds the file's Fruity Slicer.
pub fn is_slicer(ch: &Channel) -> bool {
    ch.kind == ChannelKind::Plugin && ch.plugin.as_deref().is_some_and(is_file_name)
}

/// Enabled Slicex channels for which no instrument is playing.
pub fn recoverable_slicex(s: &crate::session::Session) -> impl Iterator<Item = (usize, &Channel)> {
    let available = cfg!(feature = "stock-slicer") && !crate::project_plugins::native_first()
        && recovery_slicer(&s.plugins).is_some();
    s.project.channels.iter().enumerate().filter(move |(row, ch)| {
        available && ch.enabled && ch.kind == ChannelKind::Plugin
            && ch.plugin.as_deref().is_some_and(|name| name.eq_ignore_ascii_case("Slicex"))
            && !s.hosted_rows.contains(row)
    })
}

fn recovery_slicer(plugins: &Plugins) -> Option<usize> {
    plugins.available.iter().position(|p| p.desc.name == LEMON_SLICER && crate::project_plugins::is_builtin(&p.desc))
}

/// Recover the notes with cuts from a user's marked loop. Preserve the original Slicex state on its muted channel.
#[cfg(feature = "stock-slicer")]
pub fn recover_slicex(s: &mut crate::session::Session, owner: u32, path: &std::path::Path) -> Result<usize, String> {
    use crate::control::command::{Command, Region, Taken};
    let (source, original) = recoverable_slicex(s).find(|(_, ch)| ch.id.0 == owner)
        .ok_or("This Slicex channel is no longer available to recover")?;
    let channel = original.index;
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let path = path.to_str().filter(|path| path.len() <= u8::MAX as usize)
        .ok_or("Choose a loop whose path fits in the Slicer preset")?;
    let (state, _) = lemon_slicer::marked_file_state(path)?;
    for note in s.project.patterns.iter().flat_map(|p| &p.notes).filter(|n| n.channel == channel) {
        if note.key >= 128 || state.slice_for(i32::from(note.key)).is_none() {
            return Err(format!("The loop has no marked slice on note key {}. The first slice maps to C5 (key 60).", note.key));
        }
    }
    let raw = state.to_bytes();
    let plugin_index = recovery_slicer(&s.plugins).ok_or("Lemon Slicer is not available")?;
    let (plugin, _) = s.plugins.instantiate(plugin_index, Some(&plugin_state(&s.settings, &raw)))?;
    let accepted = plugin.lock().ok().and_then(|p| p.save_state())
        .and_then(|saved| lemon_slicer::params::fl_from_plugin_state(&saved));
    if accepted.as_deref() != Some(&raw) {
        return Err("Lemon Slicer could not load the marked loop".into());
    }
    crate::history::settle(s);
    let before = Taken::of(s, Region::Project).ok_or("Could not start project edit")?;
    s.link_moves.clear();
    let row = crate::edit::rack::clone_channel_in(s, source, true);
    let project = s.project.get_mut();
    let destination = &mut project.channels[row];
    destination.name = destination.name.take().map(|name| format!("{name} (Lemon Slicer)"));
    destination.plugin = Some(FILE_NAME.into());
    destination.plugin_state = Some(raw);
    destination.sample_path = None;
    let new_index = destination.index;
    project.channels[source].enabled = false;
    for pattern in &mut project.patterns {
        let notes: Vec<_> = pattern.notes.iter().filter(|n| n.channel == channel)
            .map(|n| os_model::Note { id: os_model::Id::NONE, channel: new_index, ..*n }).collect();
        pattern.notes.extend(notes);
    }
    s.touched.notes = true;
    s.plugins.hosted.insert(row, crate::plugins::Hosted::new(plugin));
    s.hosted_rows.push(row);
    s.transport.set_instruments(s.plugins.instruments());
    s.dirty = true;
    // Project edits preserve the current mute lights, so the original channel's mute has its own undo command.
    crate::history::record(s, "Recover Slicex notes", crate::history::Snap::Commands(vec![
        Command::Put(Box::new(before)), Command::Put(Box::new(Taken::Mutes(vec![(owner, true)]))),
    ]));
    crate::history::done_with(s);
    Ok(row)
}

pub struct LoadedLoop {
    pub state: Vec<u8>,
    pub slices: usize,
    pub notes: Vec<os_hostlink::NoteOut>,
}

impl Plugins {
    #[cfg(feature = "stock-slicer")]
    pub(crate) fn slicer_native_state(&self, row: usize) -> Option<Vec<u8>> {
        let h = self.hosted.get(&row)?;
        let p = h.lock_for_state()?;
        (p.desc().name == LEMON_SLICER && crate::project_plugins::is_builtin(p.desc()))
            .then(|| p.save_state()).flatten()
    }

    /// The Fruity Slicer state the Lemon Slicer on rack row `row` plays, `None` when the row hosts something else.
    pub fn slicer_file_state(&self, row: usize) -> Option<Vec<u8>> {
        #[cfg(feature = "stock-slicer")]
        {
            lemon_slicer::params::fl_from_plugin_state(&self.slicer_native_state(row)?)
        }
        #[cfg(not(feature = "stock-slicer"))]
        {
            let _ = (self, row);
            None
        }
    }

    /// The state of the Lemon Slicer on rack row `row` with loop file `path` loaded as its own Load does (a file dropped
    /// on its window): the file's beats, tempo and slices, the settings kept. The state, in the plugin's own form, and
    /// slice count and any automatic dump, or why the file was not taken; `None` when the row hosts no Lemon Slicer.
    pub fn slicer_loop_state(&self, row: usize, path: &str) -> Option<Result<LoadedLoop, String>> {
        #[cfg(feature = "stock-slicer")]
        {
            let previous = self.slicer_native_state(row)?;
            let st = lemon_slicer::state::State::parse(&lemon_slicer::params::fl_from_plugin_state(&previous)?)?;
            let (st, sample) = match lemon_slicer::file_state(path, st) {
                Ok(loop_data) => loop_data,
                Err(e) => return Some(Err(e)),
            };
            let state = lemon_slicer::params::plugin_state_from_fl(&st.to_bytes());
            let state = crate::plugins::with_sample_path(&state, path).unwrap_or(state);
            let (state, notes) = match lemon_slicer::params::second_from_plugin_state(&previous) {
                Some((path, raw)) => (lemon_slicer::params::with_second_source(&state, &path, &raw)?, Vec::new()),
                None => (state, lemon_slicer::dump::automatic(&st, sample.frames())),
            };
            Some(Ok(LoadedLoop { state, slices: st.slices.len(), notes }))
        }
        #[cfg(not(feature = "stock-slicer"))]
        {
            let _ = (self, row, path);
            None
        }
    }
}

/// Saves the original Fruity Slicer stream for single-source channels. A Lemon native wrapper carries the optional
/// second source, retaining the channel's wrapper records once it uses that representation.
pub fn store(proj: &mut Project, plugins: &Plugins) {
    #[cfg(feature = "stock-slicer")]
    for row in plugins.hosted.range(..FX_KEY).map(|(&k, _)| k) {
        let Some(native) = plugins.slicer_native_state(row) else { continue };
        let Some(ch) = proj.channels.get_mut(row).filter(|c| c.kind == ChannelKind::Plugin) else { continue };
        let base = ch.plugin_state.as_deref().filter(|raw| wrapped_native(ch, raw).is_some());
        if base.is_some() || lemon_slicer::params::second_from_plugin_state(&native).is_some() {
            let file = format!("{LEMON_SLICER}.clap");
            let path = os_clap::standard_dirs().first().map_or_else(|| file.clone().into(), |dir| dir.join(&file));
            let plugin = os_model::PluginRef {
                format: "clap".into(),
                id: String::new(),
                name: LEMON_SLICER.into(),
                vendor: "Lemon Studio".into(),
                path: path.to_string_lossy().into_owned(),
                state: native,
            };
            ch.plugin_state = Some(wrapper::encode(base, &plugin));
            ch.plugin = Some(wrapper::WRAPPER.into());
        } else if let Some(fl) = lemon_slicer::params::fl_from_plugin_state(&native) {
            if !ch.plugin.as_deref().is_some_and(is_file_name) {
                ch.plugin = Some(FILE_NAME.into());
            }
            ch.plugin_state = Some(fl);
        }
    }
    #[cfg(not(feature = "stock-slicer"))]
    let _ = (proj, plugins, FX_KEY);
}

#[cfg(feature = "stock-slicer")]
pub(crate) fn wrapped_native(ch: &Channel, raw: &[u8]) -> Option<os_model::PluginRef> {
    if ch.kind != ChannelKind::Plugin || ch.plugin.as_deref() != Some(wrapper::WRAPPER) {
        return None;
    }
    wrapper::decode(raw).filter(|desc| desc.format == "clap" && desc.name == LEMON_SLICER && desc.vendor == "Lemon Studio")
}

/// The plugin state for a channel's Fruity Slicer state: its loop's stored path resolved for the plugin to open
/// (FL's placeholders made real), the stored path kept in the state.
pub fn plugin_state(settings: &crate::settings_file::SettingsStore, fl: &[u8]) -> Vec<u8> {
    #[cfg(feature = "stock-slicer")]
    {
        let st = lemon_slicer::params::plugin_state_from_fl(fl);
        let stored = lemon_slicer::state::State::parse(fl).map(|s| s.path()).unwrap_or_default();
        let sample = crate::plugins::resolve_sample(settings, &stored);
        if sample.is_empty() {
            return st;
        }
        crate::plugins::with_sample_path(&st, &sample).unwrap_or(st)
    }
    #[cfg(not(feature = "stock-slicer"))]
    {
        let _ = settings;
        fl.to_vec()
    }
}

/// Hosts Lemon Slicer on every Fruity Slicer channel without an instance, started from the channel's saved state
/// (a new instance's when it has none). A row waiting for the picker's own instance is left to it; a row whose
/// instance failed is not tried again.
pub fn sync_slicer(s: &mut crate::session::Session) {
    if crate::project_plugins::native_first() {
        return;
    }
    let Some(index) = s.plugins.index_of(LEMON_SLICER) else { return };
    let pending = s.pending_plugin.map(|(r, _)| r);
    let rows: Vec<usize> = (0..s.project.channels.len())
        .filter(|&r| is_slicer(&s.project.channels[r]))
        .filter(|&r| !s.hosted_rows.contains(&r) && !s.plugins.wrap_failed.contains(&r) && Some(r) != pending)
        .collect();
    if rows.is_empty() {
        return;
    }
    let mut added = false;
    for row in rows {
        if s.plugins.past_deadline() {
            break;
        }
        let fl = s.project.channels[row].plugin_state.clone().unwrap_or_default();
        match s.plugins.create_with(row, index, Some(&plugin_state(&s.settings, &fl))) {
            Ok(_) => {
                s.hosted_rows.push(row);
                added = true;
            }
            Err(e) => {
                s.plugins.wrap_failed.push(row);
                s.touched.views.push(crate::session::View::Message(format!("{LEMON_SLICER}: {e}")));
            }
        }
    }
    if added {
        s.transport.set_instruments(s.plugins.instruments());
        s.dirty = true;
    }
    s.touched.repaint = true;
}

#[cfg(all(test, feature = "stock-slicer"))]
mod tests {
    use super::*;
    use lemon_slicer::state::{Slice, State, H_BEATS, H_BPM};
    use os_engine::SharedInstrument;

    #[test]
    fn recover_slicex_copies_notes_to_marked_audio_and_preserves_the_original() {
        use crate::{history, plugins::Plugins, project_io, session::Session, settings_file::SettingsStore, transport::Transport};
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::{Id, Note, Pattern};

        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("Slicex.flp");
        let wave = dir.path().join("Marked.wav");
        let unmarked = dir.path().join("No cues.wav");
        let native = dir.path().join("Recovered.lemon");
        let mut wav = Vec::new();
        let pcm: Vec<_> = [0.4, 0.0].repeat(4000).into_iter().chain([0.0, -0.3].repeat(4000)).collect();
        os_engine::wav::write_f32_stereo(&mut wav, 48000, &pcm).unwrap();
        std::fs::write(&unmarked, &wav).unwrap();
        wav.extend(b"cue ");
        wav.extend(52u32.to_le_bytes());
        wav.extend(2u32.to_le_bytes());
        for (id, offset) in [(1u32, 0u32), (2, 4000)] {
            wav.extend(id.to_le_bytes());
            wav.extend(offset.to_le_bytes());
            wav.extend(b"data");
            wav.extend([0; 8]);
            wav.extend(offset.to_le_bytes());
        }
        let riff_size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&riff_size.to_le_bytes());
        std::fs::write(&wave, &wav).unwrap();

        let mut p = crate::projects::test_project();
        p.channels.truncate(1);
        p.arrangements.push(os_flp::project::default_arrangement());
        let opaque = vec![0xef, 0x00, 0x42, 0xec, 0x09];
        p.channels[0].kind = ChannelKind::Plugin;
        p.channels[0].plugin = Some("Slicex".into());
        p.channels[0].plugin_state = Some(opaque.clone());
        p.patterns = [60, 61].into_iter().enumerate().map(|(i, key)| Pattern {
            number: i as u16 + 1, notes: vec![Note { key, length: 48, ..Note::step(0, 0) }],
            ..Pattern::default()
        }).collect();
        let file = os_flp::project::create(&p).unwrap().to_bytes().unwrap();
        std::fs::write(&input, &file).unwrap();
        let open = |path: &std::path::Path| {
            let mut s = Session::new(Project::default(), Transport::new(None), SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            project_io::open_headless(&mut s, path).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while crate::loading::tick(&mut s, false) == Some(false) {
                assert!(std::time::Instant::now() < deadline, "loading did not complete");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            s
        };
        let render = |s: &Session, pattern| Engine::with_instruments(
            &s.project, &mut SampleLibrary::default(), 48000, PlayMode::Pattern(pattern), &s.plugins.instruments()
        ).render_all(512);
        let mut s = open(&input);
        assert!(render(&s, 1).iter().all(|v| *v == 0.0));
        let (row, channel) = recoverable_slicex(&s).next().unwrap();
        assert_eq!(row, 0);
        let owner = channel.id.0;
        let before = s.project.clone();
        assert!(recover_slicex(&mut s, owner, &unmarked).unwrap_err().contains("cue markers"));
        s.project.get_mut().patterns[1].notes[0].key = 62;
        assert!(recover_slicex(&mut s, owner, &wave).unwrap_err().contains("note key 62"));
        s.project.get_mut().patterns[1].notes[0].key = 61;
        assert!(s.project.clone() == before, "rejecting a source must leave the project untouched");
        assert_eq!(s.history.done(), 0);
        assert_eq!(recover_slicex(&mut s, owner, &wave).unwrap(), 1);
        assert_eq!(s.history.done(), 1);
        assert!(recoverable_slicex(&s).next().is_none());
        let compare = |s: &Session| {
            let original = &s.project.channels[0];
            assert_eq!(original.plugin_state.as_ref(), Some(&opaque));
            assert!(!original.enabled);
            assert_eq!(s.project.channels[1].mixer_track, original.mixer_track);
            for (i, pattern) in s.project.patterns.iter().enumerate() {
                let source = *pattern.notes.iter().find(|n| n.channel == 0).unwrap();
                let clone = *pattern.notes.iter().find(|n| n.channel == 1).unwrap();
                assert_eq!(source, before.patterns[i].notes[0]);
                assert_eq!(Note { id: source.id, channel: 0, ..clone }, source);
                assert!(clone.id == Id::NONE || clone.id != source.id);
            }
        };
        compare(&s);
        let pcm = [render(&s, 1), render(&s, 2)];
        assert!(pcm[0][400] > 0.05 && pcm[0][401].abs() < 1e-6);
        assert!(pcm[1][400].abs() < 1e-6 && pcm[1][401] < -0.05);
        assert_eq!(history::undo_in(&mut s).as_deref(), Some("Recover Slicex notes"));
        assert!(s.project.clone() == before, "Undo must restore the original project and mute state");
        assert_eq!(history::redo_in(&mut s).as_deref(), Some("Recover Slicex notes"));
        sync_slicer(&mut s);
        compare(&s);
        let (saved, msg) = project_io::save(&mut s, &native);
        assert!(saved.is_ok(), "{msg}");
        let reopened = open(&native);
        compare(&reopened);
        assert_eq!([render(&reopened, 1), render(&reopened, 2)], pcm);
        assert_eq!(std::fs::read(input).unwrap(), file);
        assert!(std::fs::read(wave).unwrap() == wav, "recovery must preserve the chosen source bytes");
    }

    #[test]
    fn two_sources_play_separate_keys_and_reopen_from_native_project() {
        use crate::{project_io, session::Session, settings_file::SettingsStore, transport::Transport};
        use lemon_slicer::{params, Shared, Source};

        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("First.wav");
        let second = dir.path().join("Second.wav");
        let replacement = dir.path().join("Replacement.wav");
        for (path, rate, left, right) in [
            (&first, 44_100, 0.25, -0.125),
            (&second, 32_000, -0.5, 0.375),
            (&replacement, 44_100, 0.125, 0.25),
        ] {
            let interleaved: Vec<_> = [left, right].into_iter().cycle().take(8192).collect();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), rate, &interleaved).unwrap();
        }
        let initialization = params::SlicerParams::default();
        let shared = Shared::default();
        shared.load_source(Source::A, first.to_str().unwrap(), &initialization).unwrap();
        shared.load_source(Source::B, second.to_str().unwrap(), &initialization).unwrap();
        let raw = initialization.second_state().unwrap().to_bytes();
        let initial = params::plugin_state_from_fl(&initialization.raw_copy());
        let initial = params::with_second_source(&initial, second.to_str().unwrap(), &raw).unwrap();
        let make_session = |project| {
            let mut s = Session::new(project, Transport::new(None), SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(44_100);
            s
        };
        let mut project = crate::projects::test_project();
        project.channels.truncate(1);
        project.channels[0].kind = ChannelKind::Plugin;
        project.channels[0].plugin = Some(FILE_NAME.into());
        let mut session = make_session(project);
        let index = session.plugins.index_of(LEMON_SLICER).unwrap();
        session.plugins.create_with(0, index, Some(&initial)).unwrap();
        session.hosted_rows.push(0);
        let render = |session: &Session, keys: &[u8]| {
            let mut p = session.plugins.hosted[&0].plugin.lock().unwrap();
            p.reset();
            for &key in keys {
                p.note_on(0, key, 1.0);
            }
            let (mut left, mut right) = ([0.0; 512], [0.0; 512]);
            p.process(44_100, &mut left, &mut right);
            (left[300], right[300])
        };
        assert_eq!(render(&session, &[60]), (0.25, -0.125));
        assert_eq!(render(&session, &[0]), (-0.5, 0.375));
        assert_eq!(render(&session, &[60, 0]), (-0.25, 0.25));
        assert_eq!(render(&session, &[1, 61]), (0.0, 0.0));

        let replacement = session.plugins.slicer_loop_state(0, replacement.to_str().unwrap()).unwrap().unwrap();
        assert!(replacement.notes.is_empty());
        assert!(session.plugins.set_state(0, &replacement.state));
        assert_eq!(render(&session, &[60]), (0.125, 0.25));
        assert_eq!(render(&session, &[0]), (-0.5, 0.375));
        let expected = render(&session, &[60, 0]);
        let project_path = dir.path().join("Two sources.lemon");
        let (saved, notice) = project_io::save(&mut session, &project_path);
        assert!(saved.is_ok(), "{notice}");
        let mut reopened = make_session(Project::default());
        project_io::open_headless(&mut reopened, &project_path).unwrap();
        crate::project_plugins::sync_wrapped(&mut reopened);
        let channel = &reopened.project.channels[0];
        let saved = wrapped_native(channel, channel.plugin_state.as_ref().unwrap()).unwrap();
        assert_eq!(params::second_from_plugin_state(&saved.state), Some((second.to_str().unwrap().into(), raw)));
        assert_eq!(render(&reopened, &[60, 0]), expected);

        // Normal media visitors used by ZIP and Save As can save two independent portable paths.
        let mut project = reopened.project.clone();
        let mut pack = crate::zipped::Pack { project: "Portable.flp".into(), ..Default::default() };
        pack.gather(&reopened.settings, &mut project).unwrap();
        let names: Vec<_> = pack.files.iter().map(|(_, name)| name.as_str()).collect();
        assert!(names.contains(&"Replacement.wav") && names.contains(&"Second.wav"));
        let ch = &project.channels[0];
        let portable = wrapped_native(ch, ch.plugin_state.as_ref().unwrap()).unwrap();
        assert_eq!(crate::plugins::sample_path_of(&portable.state).as_deref(), Some("./Replacement.wav"));
        assert_eq!(params::second_from_plugin_state(&portable.state).unwrap().0, "./Second.wav");

        let bytes = os_flp::project::create(&project).unwrap().to_bytes().unwrap();
        let zip = dir.path().join("Portable.zip");
        let (done, total) = (std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0));
        crate::zipped::write_zip(&zip, &bytes, &pack, &done, &total).unwrap();
        std::fs::remove_file(&second).unwrap();
        let mut incomplete = make_session(Project::default());
        project_io::open_headless(&mut incomplete, &project_path).unwrap();
        crate::project_plugins::sync_wrapped(&mut incomplete);
        assert_eq!(render(&incomplete, &[60, 0]), (0.125, 0.25), "a missing B does not stop A");

        let portable = crate::zipped::unzip(&zip, None, &done, &total).unwrap();
        let mut unpacked = make_session(Project::default());
        project_io::open_headless(&mut unpacked, &portable).unwrap();
        crate::project_plugins::sync_wrapped(&mut unpacked);
        assert_eq!(render(&unpacked, &[60, 0]), expected);
    }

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

    /// The built-in Lemon Slicer starts from a channel's state, opens its loop, plays slice 2 on C#5 and gives the
    /// same bytes back.
    #[test]
    fn builtin_slicer_takes_and_gives_the_file_state() {
        let st = &crate::settings_file::SettingsStore::memory();
        let path = loop_file("plays");
        let mut pl = Plugins::default();
        pl.available = crate::plugins::builtin();
        pl.set_rate(48000);
        let index = pl.index_of(LEMON_SLICER).expect("built-in Lemon Slicer");
        assert!(crate::project_plugins::is_builtin(&pl.available[index].desc));
        let fl = state_for(&path);
        pl.create_with(1, index, Some(&plugin_state(st, &fl))).unwrap();
        assert_eq!(pl.slicer_file_state(1), Some(fl.clone()));
        let inst = pl.hosted[&1].plugin.clone() as SharedInstrument;
        let mut i = inst.lock().unwrap();
        let peak = |i: &mut dyn os_engine::Instrument| {
            let (mut l, mut r) = (vec![0.0f32; 2400], vec![0.0f32; 2400]);
            i.process(48000, &mut l, &mut r);
            l.iter().fold(0.0f32, |m, v| m.max(v.abs()))
        };
        i.note_on(0, 60, 100.0 / 128.0);
        assert!(peak(&mut *i) < 1e-4, "slice 1 is silence");
        i.note_off(0, 60);
        i.note_on(0, 61, 100.0 / 128.0);
        let p = peak(&mut *i);
        assert!(p > 0.2 && p < 1.0, "slice 2 sounds: {p}");
        i.note_off(0, 61);
        drop(i);
        assert_eq!(pl.slicer_file_state(99), None);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn hosted_slicer_chokes_only_the_addressed_voice_at_its_offset() {
        let settings = crate::settings_file::SettingsStore::memory();
        let path = loop_file("addressed-choke");
        let mut plugins = Plugins::builtins();
        plugins.set_rate(44100);
        let index = plugins.index_of(LEMON_SLICER).unwrap();
        plugins.create_with(1, index, Some(&plugin_state(&settings, &state_for(&path)))).unwrap();

        let (single, cut) = {
            let mut instrument = plugins.hosted[&1].plugin.lock().unwrap();
            let render = |instrument: &mut dyn os_engine::Instrument| {
                let (mut left, mut right) = ([0.0; 256], [0.0; 256]);
                instrument.process(44100, &mut left, &mut right);
                left
            };
            instrument.scheduled_note_start(5, 61, 0.5, 0.0, Default::default(), 10);
            let single = render(&mut *instrument);
            instrument.reset();

            for id in [20, 21] {
                instrument.scheduled_note_start(5, 61, 0.5, 0.0, Default::default(), id);
            }
            instrument.voice_choke(37, 61, 20);
            (single, render(&mut *instrument))
        };
        drop(plugins);
        crate::plugins::sweep_retired();
        std::fs::remove_file(path).unwrap();
        eprintln!("Slicer single / gated around sample 37: {:?} / {:?}", &single[35..40], &cut[35..40]);
        assert!(single[5..37].iter().any(|sample| sample.abs() > 0.05));
        assert!(single[37..].iter().any(|sample| sample.abs() > 0.05));
        assert_eq!(&cut[..5], &[0.0; 5]);
        assert!(cut[5..37].iter().zip(&single[5..37]).all(|(played, one)| (*played - 2.0 * one).abs() < 1e-6));
        assert!(cut[37..].iter().zip(&single[37..]).all(|(played, one)| (*played - one).abs() < 1e-6));
    }

    #[test]
    fn reopened_slicer_recovers_its_loop_on_preset_and_rate_reactivation() {
        use crate::{project_io, session::Session};

        let dir = std::env::temp_dir().join(format!("lemon-slicer-loop-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("Returned loop.wav");
        assert!(!missing.exists());

        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let bytes = state_for(&missing);
        let mut saved = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut saved, FILE_NAME, "Returned loop".into(), bytes.clone());
        let native = dir.join("Returned loop.lemon");
        let snapshot = saved.project.clone();
        project_io::write_in(&mut saved, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, project, _) = project_io::read(&native).unwrap();
        let mut reapplied = session(project.clone());
        let mut rate_changed = session(project);
        for s in [&mut reapplied, &mut rate_changed] {
            sync_slicer(s);
            assert_eq!(s.plugins.slicer_file_state(row), Some(bytes.clone()));
        }

        let render = |s: &Session, rate| {
            let mut player = s.plugins.hosted[&row].plugin.lock().unwrap();
            let (mut left, mut right) = ([0.0; 4096], [0.0; 4096]);
            player.note_on(0, 61, 0.75);
            player.process(rate, &mut left, &mut right);
            player.reset();
            let peak = left[512..].iter().fold(0.0f32, |p, v| p.max(v.abs()));
            let crossings: Vec<_> = left[512..].windows(2).enumerate().filter_map(|(i, v)| {
                (v[0] < 0.0 && v[1] >= 0.0).then(|| i as f32 - v[0] / (v[1] - v[0]))
            }).collect();
            let hz = if crossings.len() >= 2 {
                rate as f32 * (crossings.len() - 1) as f32 / (crossings.last().unwrap() - crossings[0])
            } else {
                0.0
            };
            (peak, hz)
        };
        assert_eq!(render(&reapplied, 48000), (0.0, 0.0));
        assert_eq!(render(&rate_changed, 48000), (0.0, 0.0));
        std::fs::rename(loop_file("restored-source"), &missing).unwrap();

        let state = reapplied.plugins.state(row).unwrap();
        assert!(reapplied.plugins.set_state(row, &state));
        rate_changed.plugins.set_rate(44100);
        let by_preset = render(&reapplied, 48000);
        let by_rate = render(&rate_changed, 44100);
        for s in [&reapplied, &rate_changed] {
            assert_eq!(s.plugins.slicer_file_state(row), Some(bytes.clone()));
        }
        drop(reapplied);
        drop(rate_changed);
        drop(saved);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("Returned Slicer loop peak and frequency: preset {by_preset:?}, rate {by_rate:?}");
        for (peak, hz) in [by_preset, by_rate] {
            assert!((0.3..0.4).contains(&peak) && (350.8..351.1).contains(&hz));
        }
    }

    #[test]
    fn reopened_slicer_plays_the_last_frame_before_each_imported_marker() {
        use crate::{project_io, session::Session};
        use lemon_slicer::state::{H_DECAY, T_AUTO_FIT, T_DECLICK};

        let dir = std::env::temp_dir().join(format!("lemon-slicer-marker-edge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wave = dir.join("Marker edges.wav");
        let mut pcm = [0.0f32; 128];
        pcm[62..68].copy_from_slice(&[0.25, -0.5, -0.375, 0.625, 0.75, 0.875]);
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo(&mut wav, 48000, &pcm).unwrap();
        wav.extend(b"cue ");
        wav.extend((4u32 + 3 * 24).to_le_bytes());
        wav.extend(3u32.to_le_bytes());
        for (id, (frame, playlist_position)) in [(0u32, 32u32), (32, 31), (33, 0)].into_iter().enumerate() {
            wav.extend((id as u32).to_le_bytes());
            wav.extend(playlist_position.to_le_bytes());
            wav.extend(b"data");
            wav.extend([0; 8]);
            wav.extend(frame.to_le_bytes());
        }
        // Playback order differs from the location of each cue in the decoded source.
        wav.extend(b"plst");
        wav.extend(40u32.to_le_bytes());
        for value in [3u32, 2, 31, 0, 1, 1, 0, 0, 32, 0] {
            wav.extend(value.to_le_bytes());
        }
        let riff_size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&riff_size.to_le_bytes());
        std::fs::write(&wave, wav).unwrap();
        let before = dir.join("Previous loop.wav");
        std::fs::rename(loop_file("before-marker-edges"), &before).unwrap();
        let mut state = State::parse(&state_for(&before)).unwrap();
        state.set_i32(H_DECAY, 0);
        state.set_switch(T_DECLICK, false);
        state.set_switch(T_AUTO_FIT, false);

        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut original = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut original, FILE_NAME, "Marker edges".into(), state.to_bytes());
        sync_slicer(&mut original);
        assert_eq!(original.plugins.slicer_file_state(row), Some(state.to_bytes()));
        let replacement = original.plugins.slicer_loop_state(row, wave.to_str().unwrap()).unwrap().unwrap();
        assert_eq!(replacement.slices, 3);
        assert!(original.plugins.set_state(row, &replacement.state));
        let mut state = State::parse(&original.plugins.slicer_file_state(row).unwrap()).unwrap();
        assert_eq!(state.path(), wave.to_string_lossy());
        assert_eq!(state.slices.iter().map(|slice| slice.start).collect::<Vec<_>>(), [0, 32, 33]);
        assert_eq!(state.i32(H_DECAY), 0);
        assert!(!state.switch(T_DECLICK) && !state.switch(T_AUTO_FIT));
        state.slices[2].flags |= 1;
        let data = state.to_bytes();
        assert!(original.plugins.set_state(row, &plugin_state(&original.settings, &data)));
        let native = dir.join("Marker edges.lemon");
        let snapshot = original.project.clone();
        project_io::write_in(&mut original, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, project, _) = project_io::read(&native).unwrap();
        let mut reopened = session(project);
        sync_slicer(&mut reopened);
        let reopened_state = reopened.plugins.slicer_file_state(row).unwrap();
        assert_eq!(reopened_state, data);
        let reopened_state = State::parse(&reopened_state).unwrap();

        let notes = {
            let mut player = reopened.plugins.hosted[&row].plugin.lock().unwrap();
            [60, 61, 62].map(|key| {
                let (mut left, mut right) = ([0.0; 40], [0.0; 40]);
                player.scheduled_note_start(0, key, 1.0, 0.0, Default::default(), u32::from(key));
                player.process(48000, &mut left, &mut right);
                left.into_iter().zip(right).enumerate().filter_map(|(frame, (l, r))| {
                    (l != 0.0 || r != 0.0).then_some((frame, l, r))
                }).collect::<Vec<_>>()
            })
        };
        let source = os_engine::sample::load_shared(&wave).unwrap();
        let exported = dir.join("Reversed slice.wav");
        lemon_slicer::dsp::write_slice_wav(&mut std::fs::File::create(&exported).unwrap(), &source, &reopened_state, 2).unwrap();
        let exported = os_engine::sample::load_shared(&exported).unwrap();
        assert_eq!((exported.frames(), exported.rate), (31, 48000));
        let nonzero: Vec<_> = exported.left.iter().copied().zip(exported.right.iter().copied()).enumerate()
            .filter_map(|(frame, (l, r))| (l != 0.0 || r != 0.0).then_some((frame, l, r))).collect();
        drop(reopened);
        drop(original);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
        eprintln!("Hosted marker-defined stereo frames: {notes:?}, exported reversed slice: {nonzero:?}");
        assert_eq!(notes, [vec![(31, 0.25, -0.5)], vec![(0, -0.375, 0.625)], vec![(30, 0.75, 0.875)]]);
        assert_eq!(nonzero, notes[2]);
    }

    #[test]
    fn slicer_auto_fit_uses_a_tempo_only_wave_tag_after_reopen() {
        use crate::{project_io, session::Session, settings_file::SettingsStore};
        use lemon_slicer::state::{H_DECAY, T_AUTO_FIT, T_DECLICK};

        let dir = tempfile::tempdir().unwrap();
        let wave = dir.path().join("Tempo only.wav");
        let stereo = (0.25, -0.125);
        let pcm = [stereo.0, stereo.1].repeat(48_000);
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo(&mut wav, 48000, &pcm).unwrap();
        wav.extend(b"acid");
        wav.extend(24u32.to_le_bytes());
        wav.extend([0; 20]); // Loop flag clear, beat count unspecified.
        wav.extend(90.0f32.to_le_bytes());
        let riff_size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&riff_size.to_le_bytes());
        std::fs::write(&wave, &wav).unwrap();

        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut measured = Vec::new();
        for fit in [false, true] {
            let mut project = crate::projects::test_project();
            project.tempo = Some(180.0);
            let mut initial = State::default();
            initial.set_switch(T_AUTO_FIT, fit);
            initial.set_switch(T_DECLICK, false);
            initial.set_i32(H_DECAY, 0);
            let mut original = session(project);
            let row = crate::projects::add_plugin_channel_in(&mut original, FILE_NAME, "Tempo only".into(), initial.to_bytes());
            sync_slicer(&mut original);
            let loaded = original.plugins.slicer_loop_state(row, wave.to_str().unwrap()).unwrap().unwrap();
            assert_eq!(loaded.slices, 1);
            assert!(original.plugins.set_state(row, &loaded.state));
            let stored = original.plugins.slicer_file_state(row).unwrap();

            let native = dir.path().join(format!("Auto-fit {fit}.lemon"));
            let snapshot = original.project.clone();
            project_io::write_in(&mut original, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
            let (_, model, _) = project_io::read(&native).unwrap();
            let tempo = model.tempo.unwrap();
            let mut reopened = session(model);
            sync_slicer(&mut reopened);
            assert_eq!(reopened.plugins.slicer_file_state(row).unwrap(), stored);
            let state = State::parse(&stored).unwrap();
            assert_eq!(state.switch(T_AUTO_FIT), fit);

            let frames = {
                let mut player = reopened.plugins.hosted[&row].plugin.lock().unwrap();
                let (mut left, mut right) = (vec![0.0; 50_000], vec![0.0; 50_000]);
                player.transport(&os_engine::TransportInfo {
                    playing: true, tempo, frame: 0, beats: 0.0, bar_start: 0.0, bar: 0, numerator: 4, denominator: 4, looping: None,
                });
                player.scheduled_note_start(0, 60, 1.0, 0.0, Default::default(), 1);
                player.process(48000, &mut left, &mut right);
                assert!((left[1024] - stereo.0).abs() < 1e-6 && (right[1024] - stereo.1).abs() < 1e-6);
                left.into_iter().zip(right).rposition(|(left, right)| left.abs() > 0.01 && right.abs() > 0.01).unwrap() + 1
            };
            measured.push((state.beats(), state.bpm(), frames));
            drop(reopened);
            drop(original);
            crate::plugins::sweep_retired();
        }
        eprintln!("Reopened Slicer BPM-only tag, Auto-fit off/on (beats, BPM, stereo frames): {measured:?}");
        assert_eq!(measured, [(1.5, 90.0, 48_000), (1.5, 90.0, 24_000)]);
        assert_eq!(std::fs::read(wave).unwrap(), wav);
    }

    #[test]
    fn reopened_slicer_keeps_the_intro_and_first_nonzero_cue() {
        use crate::{project_io, session::Session, settings_file::SettingsStore};
        use lemon_slicer::state::{H_DECAY, T_AUTO_FIT, T_DECLICK};

        let dir = tempfile::tempdir().unwrap();
        let wave = dir.path().join("Intro before the first cue.wav");
        let stereo = |frame: usize| ((frame + 1) as f32 / 64.0, -((frame + 1) as f32) / 128.0);
        let pcm: Vec<_> = (0..16).flat_map(|frame| {
            let (left, right) = stereo(frame);
            [left, right]
        }).collect();
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo(&mut wav, 48000, &pcm).unwrap();
        wav.extend(b"cue ");
        wav.extend(52u32.to_le_bytes());
        wav.extend(2u32.to_le_bytes());
        for (id, frame) in [(1u32, 4u32), (2, 10)] {
            wav.extend(id.to_le_bytes());
            wav.extend(frame.to_le_bytes());
            wav.extend(b"data");
            wav.extend([0; 8]);
            wav.extend(frame.to_le_bytes());
        }
        let riff_size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&riff_size.to_le_bytes());
        std::fs::write(&wave, &wav).unwrap();

        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut original = session(crate::projects::test_project());
        let mut initial = State::default();
        initial.set_switch(T_AUTO_FIT, false);
        initial.set_switch(T_DECLICK, false);
        initial.set_i32(H_DECAY, 0);
        let row = crate::projects::add_plugin_channel_in(&mut original, FILE_NAME, "Intro and cues".into(), initial.to_bytes());
        sync_slicer(&mut original);
        let loaded = original.plugins.slicer_loop_state(row, wave.to_str().unwrap()).unwrap().unwrap();
        assert!(original.plugins.set_state(row, &loaded.state));
        let stored = original.plugins.slicer_file_state(row).unwrap();
        let native = dir.path().join("Intro and cues.lemon");
        let snapshot = original.project.clone();
        project_io::write_in(&mut original, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, model, _) = project_io::read(&native).unwrap();
        let mut reopened = session(model);
        sync_slicer(&mut reopened);
        assert_eq!(reopened.plugins.slicer_file_state(row).unwrap(), stored);
        let state = State::parse(&stored).unwrap();
        let starts: Vec<_> = state.slices.iter().map(|s| s.start).collect();

        let audio = {
            let mut player = reopened.plugins.hosted[&row].plugin.lock().unwrap();
            [60, 61, 62].map(|key| {
                let (mut left, mut right) = ([0.0; 20], [0.0; 20]);
                player.scheduled_note_start(0, key, 1.0, 0.0, Default::default(), u32::from(key));
                player.process(48000, &mut left, &mut right);
                left.into_iter().zip(right).take_while(|&(left, _)| left != 0.0).collect::<Vec<_>>()
            })
        };
        let source = os_engine::sample::load_shared(&wave).unwrap();
        let exported = dir.path().join("First cue range.wav");
        lemon_slicer::dsp::write_slice_wav(&mut std::fs::File::create(&exported).unwrap(), &source, &state, 1).unwrap();
        let exported = os_engine::sample::load_shared(&exported).unwrap();
        let exported_audio: Vec<_> = exported.left.iter().copied().zip(exported.right.iter().copied()).collect();
        drop(reopened);
        drop(original);
        crate::plugins::sweep_retired();
        eprintln!("Reopened Slicer cue starts {starts:?}, hosted stereo {audio:?}, export {exported_audio:?}");
        assert_eq!(starts, [0, 4, 10]);
        assert_eq!(audio, [0..4, 4..10, 10..16].map(|frames| frames.map(stereo).collect::<Vec<_>>()));
        assert_eq!(exported_audio, audio[1]);
        assert_eq!(std::fs::read(wave).unwrap(), wav);
    }

    #[test]
    fn reopened_slicer_time_stretch_keeps_fade_times_in_milliseconds() {
        use crate::{project_io, session::Session, settings_file::SettingsStore};
        use lemon_slicer::state::{H_ATTACK, H_DECAY, H_STRETCH, T_AUTO_FIT, T_DECLICK};

        let dir = tempfile::tempdir().unwrap();
        let wave = dir.path().join("Slicer fade timing.wav");
        let pcm = [0.25, -0.125].repeat(1024);
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo(&mut wav, 48000, &pcm).unwrap();
        std::fs::write(&wave, &wav).unwrap();
        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };

        let mut measured = Vec::new();
        for (stretch, frames) in [(-1200, 512), (0, 1024), (1200, 2048)] {
            let mut state = State::default();
            state.set_path(wave.to_str().unwrap());
            state.slices = vec![Slice::at(0)];
            state.set_switch(T_AUTO_FIT, false);
            state.set_switch(T_DECLICK, false);
            state.set_i32(H_ATTACK, 2);
            state.set_i32(H_DECAY, 2);
            state.set_i32(H_STRETCH, stretch);
            let stored = state.to_bytes();
            let mut original = session(crate::projects::test_project());
            let row = crate::projects::add_plugin_channel_in(&mut original, FILE_NAME, "Fixed fade".into(), stored.clone());
            sync_slicer(&mut original);
            let native = dir.path().join(format!("Slicer fade {stretch}.lemon"));
            let snapshot = original.project.clone();
            project_io::write_in(&mut original, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
            let (_, model, _) = project_io::read(&native).unwrap();
            let mut reopened = session(model);
            sync_slicer(&mut reopened);
            assert_eq!(reopened.plugins.slicer_file_state(row).unwrap(), stored);
            let points = {
                let mut player = reopened.plugins.hosted[&row].plugin.lock().unwrap();
                let (mut left, mut right) = (vec![0.0; frames + 1], vec![0.0; frames + 1]);
                player.scheduled_note_start(0, 60, 1.0, 0.0, Default::default(), 1);
                player.process(48000, &mut left, &mut right);
                [0, 48, 96, frames - 96, frames - 48, frames].map(|i| (left[i], right[i]))
            };
            measured.push(points);
            drop(reopened);
            drop(original);
            crate::plugins::sweep_retired();
        }
        eprintln!("Reopened Slicer 2 ms fades, stereo at six frame offsets for 50/100/200%: {measured:?}");
        let expected = [(0.0, 0.0), (0.125, -0.0625), (0.25, -0.125), (0.25, -0.125), (0.125, -0.0625), (0.0, 0.0)];
        for points in measured {
            for ((left, right), (l, r)) in points.into_iter().zip(expected) {
                assert!((left - l).abs() < 1e-6 && (right - r).abs() < 1e-6, "{points:?}");
            }
        }
        assert_eq!(std::fs::read(wave).unwrap(), wav);
    }

    #[test]
    fn exported_slicer_slice_keeps_its_mapped_pitch_in_a_reopened_sampler() {
        use crate::{control, control::command::Command, project_io, session::Session, settings_file::SettingsStore};
        use lemon_slicer::state::{H_DECAY, T_AUTO_FIT, T_DECLICK};

        let dir = tempfile::tempdir().unwrap();
        let wave = dir.path().join("Mapped slice source.wav");
        let stereo = |i| ((i as f32 + 1.0) / 128.0, -(i as f32 + 1.0) / 256.0);
        let pcm: Vec<_> = (0..64).flat_map(|i| { let (l, r) = stereo(i); [l, r] }).collect();
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo(&mut wav, 48000, &pcm).unwrap();
        std::fs::write(&wave, &wav).unwrap();

        let session = |project| {
            let settings = SettingsStore::memory();
            settings.set_check(&crate::prefs::READ_ROOT_NOTE, true);
            let mut s = Session::new(project, crate::transport::Transport::new(None), settings);
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut original = session(crate::projects::test_project());
        let mut state = State::default();
        state.set_path(wave.to_str().unwrap());
        state.slices = vec![Slice::at(0), Slice { root: 72, ..Slice::at(16) }];
        state.set_switch(T_AUTO_FIT, false);
        state.set_switch(T_DECLICK, false);
        state.set_i32(H_DECAY, 0);
        let row = crate::projects::add_plugin_channel_in(&mut original, FILE_NAME, "Mapped slice".into(), state.to_bytes());
        sync_slicer(&mut original);
        let data = original.plugins.slicer_file_state(row).unwrap();

        let exported = dir.path().join("Mapped slice.wav");
        let source = os_engine::sample::load_shared(&wave).unwrap();
        lemon_slicer::dsp::write_slice_wav(&mut std::fs::File::create(&exported).unwrap(), &source, &State::parse(&data).unwrap(), 1).unwrap();
        let tag = os_engine::sample::wav_tags(&exported).unity_note;
        control::settle_in(&mut original);
        let channel = original.project.channels[0].id.0;
        let before = original.project.channels[0].clone();
        control::apply_in(&mut original, &control::By::User, None, vec![Command::LoadSample {
            channel, path: exported.to_string_lossy().into_owned(),
        }]).unwrap();
        assert_eq!(crate::history::undo_in(&mut original).as_deref(), Some(crate::history::LOAD_SAMPLE));
        assert_eq!(original.project.channels[0], before);
        assert_eq!(crate::history::redo_in(&mut original).as_deref(), Some(crate::history::LOAD_SAMPLE));

        let native = dir.path().join("Slicer into Sampler.lemon");
        let snapshot = original.project.clone();
        project_io::write_in(&mut original, &native, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, model, _) = project_io::read(&native).unwrap();
        let root = model.channels[0].misc.root;
        let mut reopened = session(model);
        sync_slicer(&mut reopened);
        crate::loading::sync_samplers(&mut reopened, None);
        assert_eq!(reopened.plugins.slicer_file_state(row).unwrap(), data);
        let playback = |row, velocity| {
            let mut player = reopened.plugins.hosted[&row].plugin.lock().unwrap();
            let (mut left, mut right) = ([0.0; 8], [0.0; 8]);
            player.scheduled_note_start(0, 72, velocity, 0.0, Default::default(), 1);
            player.process(48000, &mut left, &mut right);
            left.into_iter().zip(right).collect::<Vec<_>>()
        };
        let slicer = playback(row, 1.0);
        let sampler = playback(0, 100.0 / 128.0);
        drop(reopened);
        drop(original);
        crate::plugins::sweep_retired();
        eprintln!("Exported Slicer tag {tag:?}, reopened Sampler root {root}, stereo Slicer/Sampler: {slicer:?}/{sampler:?}");
        assert_eq!(slicer, (16..24).map(stereo).collect::<Vec<_>>());
        assert_eq!((tag, root, sampler), (Some(72), 72, slicer));
        assert_eq!(std::fs::read(wave).unwrap(), wav);
    }

    /// `OS_SLICER_FLP=<a.flp>;<b.flp> cargo test -p os-session corpus_slicer -- --ignored`: every Fruity Slicer channel of
    /// the projects comes back byte for byte through Lemon Slicer, and its loop is found.
    #[test]
    #[ignore]
    fn corpus_slicer_states_round_trip() {
        let st = &crate::settings_file::SettingsStore::memory();
        let Ok(list) = std::env::var("OS_SLICER_FLP") else { return };
        let mut seen = 0;
        for f in list.split(';').filter(|f| !f.is_empty()) {
            let Ok(p) = os_flp::project::load(&os_flp::FlpFile::parse(&std::fs::read(f).unwrap()).unwrap()) else { eprintln!("{f}: not read"); continue };
            for ch in p.channels.iter().filter(|c| is_slicer(c)) {
                let fl = ch.plugin_state.clone().unwrap_or_default();
                let st = State::parse(&fl).unwrap_or_else(|| panic!("{f}: {:?} does not parse", ch.name));
                assert_eq!(st.to_bytes(), fl, "{f}: {:?}", ch.name);
                assert_eq!(lemon_slicer::params::fl_from_plugin_state(&plugin_state(&crate::settings_file::SettingsStore::memory(), &fl)), Some(fl.clone()));
                let sample = crate::plugins::resolve_sample(&crate::settings_file::SettingsStore::memory(), &st.path());
                eprintln!("{f}: {:?} ({}), {} slices, {:.3} beats at {:.3} BPM, {sample} found: {}", ch.name, ch.plugin.as_deref().unwrap_or(""), st.slices.len(), st.beats(), st.bpm(), std::path::Path::new(&sample).exists());
                seen += 1;
            }
        }
        assert!(seen > 0);
    }
}
