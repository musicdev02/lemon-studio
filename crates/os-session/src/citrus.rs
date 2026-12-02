// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Citrus in Lemon Studio: compiled in like Lemon Trio, it plays every Sytrus channel of a project (started from the
//! state the file holds) and every one added from the picker, the browser or the channel rack; saving writes the
//! Sytrus state it plays back into the channel byte for byte, so the file keeps its own plugin. FL's Sytrus factory
//! presets (`.fst`), when FL is installed, are listed with Citrus's own presets.
//!
// spec: plugins/citrus.md (app integration, presets)

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use std::path::{Path, PathBuf};

use os_model::{Channel, ChannelKind, Project};

use crate::plugins::{Plugins, FX_KEY};

/// The built-in plugin's name (picker, window title).
pub const CITRUS: &str = "Citrus";

/// A Sytrus channel's automation clips target its Modulation X and Y as parameters 18 and 19; they are Citrus's parameters 0
/// and 1 (spec: plugins/plugin-parameters.md section 3).
pub const SYTRUS_PARAMS: &[(u32, u32)] = &[(18, 0), (19, 1)];

/// The plugin id project files store for it (event 201).
pub const FILE_NAME: &str = "Sytrus";

/// Whether a channel holds the file's Sytrus.
pub fn is_sytrus(ch: &Channel) -> bool {
    ch.kind == ChannelKind::Plugin && ch.plugin.as_deref() == Some(FILE_NAME)
}

impl Plugins {
    /// The Sytrus state the Citrus on rack row `row` plays (empty while it plays its default patch), `None` when the
    /// row hosts something else.
    pub fn sytrus_file_state(&self, row: usize) -> Option<Vec<u8>> {
        #[cfg(feature = "stock-citrus")]
        {
            let h = self.hosted.get(&row)?;
            let p = h.lock_for_state()?;
            if p.desc().name != CITRUS || !crate::project_plugins::is_builtin(p.desc()) {
                return None;
            }
            citrus::fl_from_plugin_state(&p.save_state()?)
        }
        #[cfg(not(feature = "stock-citrus"))]
        {
            let _ = (self, row);
            None
        }
    }
}

/// Before a save: every hosted Citrus writes the state it plays into its channel as the file's Sytrus. One that plays
/// its default patch stores none (FL starts such a channel with its own default patch).
pub fn store(proj: &mut Project, plugins: &Plugins) {
    for row in plugins.hosted.range(..FX_KEY).map(|(&k, _)| k).collect::<Vec<_>>() {
        let Some(st) = plugins.sytrus_file_state(row) else { continue };
        if let Some(ch) = proj.channels.get_mut(row).filter(|c| c.kind == ChannelKind::Plugin) {
            ch.plugin = Some(FILE_NAME.into());
            ch.plugin_state = (!st.is_empty()).then_some(st);
        }
    }
}

/// FL's Sytrus factory presets, when FL is installed.
fn factory_dir(st: &crate::settings_file::SettingsStore) -> PathBuf {
    let fl = crate::factory_folder::dir(st).unwrap_or_else(os_paths::default_fl_dir);
    fl.join("Data").join("Patches").join("Plugin presets").join("Generators").join("Sytrus")
}

/// The `.fst` presets under `dir` (any depth), shown as "Folder - Sub/Name" (one submenu per folder path; the ones at
/// the top by their name alone) and sorted by that name. No source is named.
pub fn fst_presets_in(dir: &Path) -> Vec<crate::presets::Preset> {
    fn walk(dir: &Path, rel: &mut Vec<String>, out: &mut Vec<crate::presets::Preset>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                rel.push(p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
                walk(&p, rel, out);
                rel.pop();
            } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("fst")) {
                let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let name = if rel.is_empty() { stem } else { format!("{}/{stem}", rel.join(" - ")) };
                out.push(crate::presets::Preset { name, path: p, factory: false });
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut Vec::new(), &mut out);
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

/// Citrus's presets beyond its own folder: FL's factory ones.
pub fn more_presets(st: &crate::settings_file::SettingsStore, plugin: &str) -> Vec<crate::presets::Preset> {
    if plugin == CITRUS { fst_presets_in(&factory_dir(st)) } else { Vec::new() }
}

/// The plugin state of an FL preset file for Citrus; `None` when `path` is not an `.fst` file, an error text when it
/// holds no Sytrus state.
pub fn fst_state(path: &Path) -> Option<Result<Vec<u8>, String>> {
    #[cfg(feature = "stock-citrus")]
    {
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("fst")) {
            return None;
        }
        Some(
            std::fs::read(path)
                .map_err(|e| format!("{}: {e}", path.display()))
                .and_then(|b| citrus::preset::state_from_fst(&b).ok_or_else(|| format!("{} holds no patch Citrus can read", path.display())))
                .map(|fl| citrus::plugin_state_from_fl(&fl)),
        )
    }
    #[cfg(not(feature = "stock-citrus"))]
    {
        let _ = path;
        None
    }
}

/// Hosts Citrus on every Sytrus channel without an instance, started from the channel's saved state (the default
/// patch when the channel has none). A row waiting for the picker's own instance is left to it; a row whose
/// instance failed is not tried again.
pub fn sync_citrus(s: &mut crate::session::Session) {
    #[cfg(feature = "stock-citrus")]
    {
        // The installed Sytrus plays these channels instead (`host_native`).
        if crate::project_plugins::native_first() {
            return;
        }
        let Some(index) = s.plugins.index_of(CITRUS) else { return };
        let pending = s.pending_plugin.map(|(r, _)| r);
        let rows: Vec<usize> = (0..s.project.channels.len())
            .filter(|&r| is_sytrus(&s.project.channels[r]))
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
            let st = citrus::plugin_state_from_fl(&fl);
            match s.plugins.create_with(row, index, Some(&st)) {
                Ok(_) => {
                    s.hosted_rows.push(row);
                    added = true;
                }
                Err(e) => {
                    s.plugins.wrap_failed.push(row);
                    s.touched.views.push(crate::session::View::Message(format!("{CITRUS}: {e}")));
                }
            }
        }
        if added {
            s.transport.set_instruments(s.plugins.instruments());
            s.dirty = true;
        }
        s.touched.repaint = true;
    }
    #[cfg(not(feature = "stock-citrus"))]
    {
        let _ = s;
    }
}

#[cfg(all(test, feature = "stock-citrus"))]
mod tests {
    use super::*;
    use os_engine::SharedInstrument;

    /// A Sytrus state: operator 1 as a saw (harmonic levels `1 / h`) to the output, made from Citrus's default patch.
    fn saw_state() -> Vec<u8> {
        citrus::preset::test_state(&(1..=24).map(|h| 1.0 / h as f32).collect::<Vec<_>>())
    }

    /// The built-in Citrus starts from a project file's Sytrus state, plays it, and gives the same bytes back.
    #[test]
    fn builtin_citrus_takes_and_gives_the_file_state() {
        let mut pl = Plugins::default();
        pl.available = crate::plugins::builtin();
        pl.set_rate(48000);
        let index = pl.index_of(CITRUS).expect("built-in Citrus");
        assert!(crate::project_plugins::is_builtin(&pl.available[index].desc));
        let fl = saw_state();
        pl.create_with(2, index, Some(&citrus::plugin_state_from_fl(&fl))).unwrap();
        assert_eq!(pl.sytrus_file_state(2), Some(fl.clone()));
        // It sounds: key 69 at 440 Hz (key 60 plays C5 at 523.25 Hz in Sytrus's pitch, so 69 is 880 Hz), counted at
        // 48 kHz.
        let inst = pl.hosted[&2].plugin.clone() as SharedInstrument;
        let mut i = inst.lock().unwrap();
        i.note_on(0, 69, 100.0 / 128.0);
        let (mut l, mut r) = (vec![0.0f32; 4800], vec![0.0f32; 4800]);
        i.process(48000, &mut l, &mut r);
        let peak = l.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak > 0.05 && peak < 1.5, "peak {peak}");
        let crossings = l[480..].windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((35..=45).contains(&crossings) || (75..=85).contains(&crossings), "{crossings} rising crossings in 4320 samples");
        i.note_off(0, 69);
        drop(i);
        assert_eq!(pl.sytrus_file_state(99), None);
    }

    fn portamento_patch() -> Vec<u8> {
        use citrus::state::OP_PITCH;
        use os_dsp::curve::Point;

        let mut patch = citrus::preset::default_patch();
        patch.switches[4] = 1; // Pitch-envelope portamento.
        patch.switches[5] = 0; // Fixed glide time.
        let art = &mut patch.modules[0].arts[OP_PITCH];
        art.env_amount = 1.0;
        let pitch = &mut art.env;
        pitch.enabled = true;
        pitch.decay = 1;
        pitch.points = vec![
            Point { level: 0.5, ..Point::default() },
            Point { dist: 0.45, level: 0.5, ..Point::default() },
        ];
        pitch.keep_sytrus();
        patch.to_bytes(None)
    }

    fn session_at_48k(project: Project) -> crate::session::Session {
        let mut s = crate::session::Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
        s.plugins = Plugins::builtins();
        s.plugins.set_rate(48000);
        s
    }

    fn render_pattern(s: &crate::session::Session) -> Vec<f32> {
        use os_engine::{Engine, PlayMode, SampleLibrary};

        let mut engine = Engine::with_instruments(&s.project, &mut SampleLibrary::default(), 48000,
            PlayMode::Pattern(1), &s.plugins.instruments());
        engine.render_all(512)
    }

    fn frequency(out: &[f32], frame: usize) -> f32 {
        let samples: Vec<_> = out.chunks_exact(2).skip(frame + 128).take(2048).map(|x| x[0]).collect();
        assert!(samples.iter().any(|v| v.abs() > 0.01));
        let crossings: Vec<_> = samples.windows(2).enumerate().filter_map(|(i, v)| {
            (v[0] <= 0.0 && v[1] > 0.0).then(|| i as f32 - v[0] / (v[1] - v[0]))
        }).collect();
        48000.0 * (crossings.len() - 1) as f32 / (crossings.last().unwrap() - crossings[0])
    }

    #[test]
    fn citrus_portamento_starts_from_the_tuned_previous_note_after_native_reopen() {
        use crate::project_io;
        use crate::session::Session;
        use os_model::Note;

        let mut s = session_at_48k(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Citrus glide".into(), portamento_patch());
        s.project.get_mut().tempo = Some(120.0);
        s.project.get_mut().patterns[0].notes = vec![
            Note { key: 67, fine_pitch: 124, length: 24, ..Note::step(row as u16, 0) },
            Note { key: 72, length: 96, ..Note::step(row as u16, 96) },
        ];
        let render = |s: &mut Session| {
            sync_citrus(s);
            let out = render_pattern(s);
            [frequency(&out, 0), frequency(&out, 24000)]
        };

        // Compare the same phrase with 40 cents of per-note tuning on the first note.
        let mut reference = s.project.clone();
        reference.patterns[0].notes[0].fine_pitch = 120;
        let mut reference = session_at_48k(reference);
        let want = render(&mut reference);
        assert!((0.97..1.25).contains(&(want[1] / want[0])), "the reference glides from the previous tone: {want:?}");
        let path = std::env::temp_dir().join(format!("lemon-citrus-ported-{}.lemon", std::process::id()));
        let p = s.project.clone();
        project_io::write_in(&mut s, &path, p, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&path).unwrap();
        assert_eq!(reopened.patterns[0].notes[0].fine_pitch, 124);
        let mut loaded = session_at_48k(reopened);
        let got = render(&mut loaded);
        let pitch_difference = got[0] - want[0];
        assert!(pitch_difference > 7.0, "the first note should be fine tuned: {want:?}, {got:?}");
        assert!((0.6..1.25).contains(&((got[1] - want[1]) / pitch_difference)),
            "the reopened glide should start from the tuned note: {want:?}, {got:?}");
        drop(loaded);
        drop(reference);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn citrus_portamento_history_ends_on_host_reset_and_preset_load() {
        use crate::project_io;
        use os_model::Note;

        let mut s = session_at_48k(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Citrus restart".into(), portamento_patch());
        s.project.get_mut().tempo = Some(120.0);
        s.project.get_mut().patterns[0].notes = vec![
            Note { key: 60, length: 24, ..Note::step(row as u16, 0) },
            Note { key: 72, length: 96, ..Note::step(row as u16, 96) },
        ];
        let path = std::env::temp_dir().join(format!("lemon-citrus-restart-{}.lemon", std::process::id()));
        let p = s.project.clone();
        project_io::write_in(&mut s, &path, p, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let mut loaded = session_at_48k(reopened);
        sync_citrus(&mut loaded);

        let cold = render_pattern(&loaded);
        let first = frequency(&cold, 0);
        let glide = frequency(&cold, 24000);
        let target = frequency(&cold, 38000);
        // The transport calls this entry when starting playback with a fresh instrument.
        let host = loaded.plugins.hosted[&row].plugin.clone() as SharedInstrument;
        host.lock().unwrap().reset();
        let reset = frequency(&render_pattern(&loaded), 0);
        let state = loaded.plugins.state(row).unwrap();
        assert!(loaded.plugins.set_state(row, &state));
        let preset = frequency(&render_pattern(&loaded), 0);

        drop(host);
        drop(loaded);
        drop(s);
        crate::plugins::sweep_retired();
        eprintln!("cold {first:.3} Hz, second-note glide {glide:.3} Hz to {target:.3} Hz, reset {reset:.3} Hz, preset {preset:.3} Hz");
        assert!((260.0..264.0).contains(&first), "cold note {first:.3} Hz");
        assert!((1.02..1.22).contains(&(glide / first)) && (1.98..2.02).contains(&(target / first)),
            "phrase starts at {first:.3} Hz, glides through {glide:.3} Hz, and settles at {target:.3} Hz");
        assert!((reset - first).abs() < 1.0 && (preset - first).abs() < 1.0,
            "first note {first:.3} Hz cold, {reset:.3} Hz after host reset, {preset:.3} Hz after preset load");
    }

    #[test]
    fn a_hosted_citrus_mod_knob_moves_held_notes_with_their_own_offsets() {
        use citrus::state::{MAP_X, OP_PAN};
        use os_dsp::curve::Point;
        use os_engine::NoteLevels;

        let mut patch = citrus::preset::default_patch();
        patch.s[25] = 256;
        let pan = &mut patch.modules[0].arts[OP_PAN].maps[MAP_X];
        pan.points = vec![Point { level: 0.0, ..Point::default() }, Point { dist: 1.0, level: 1.0, ..Point::default() }];
        pan.keep_sytrus();
        let bytes = patch.to_bytes(None);
        let mut s = session_at_48k(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Citrus pan map".into(), bytes.clone());
        sync_citrus(&mut s);
        assert_eq!(s.plugins.sytrus_file_state(row), Some(bytes));
        let param = s.plugins.param_infos(row).into_iter().find(|p| p.name == "Mod A").unwrap().id;
        let host = s.plugins.hosted[&row].plugin.clone() as SharedInstrument;
        let balance = || {
            let (mut l, mut r) = (vec![0.0f32; 8192], vec![0.0f32; 8192]);
            host.lock().unwrap().process(48000, &mut l, &mut r);
            let [left, right] = [&l[4096..], &r[4096..]].map(|side| side.iter().map(|v| v * v).sum::<f32>());
            assert!(left + right > 0.1, "held note sounds");
            (right - left) / (left + right)
        };
        let measure = |id, mod_x| {
            assert!(s.plugins.hosted[&row].plugin.lock().unwrap().set_param(param, 0.5));
            host.lock().unwrap().scheduled_note_start(0, 60, 100.0 / 128.0, 0.0, NoteLevels { mod_x, ..Default::default() }, id);
            let before = balance();
            assert!(s.plugins.hosted[&row].plugin.lock().unwrap().set_param(param, 0.75));
            let after = balance();
            host.lock().unwrap().reset();
            (before, after)
        };
        let plain = measure(1, 0.0);
        let offset = measure(2, -0.5);
        drop(host);
        drop(s);
        crate::plugins::sweep_retired();
        eprintln!("held-note stereo balance with global Mod A 0.0 → 0.5, plain {plain:?}, offset {offset:?}");
        assert!(plain.0.abs() < 0.01 && plain.1 > 0.5, "plain held note should move from centre to right: {plain:?}");
        assert!(offset.0 < -0.5 && offset.1.abs() < 0.01, "offset held note should move from left to centre: {offset:?}");
    }

    #[test]
    fn global_citrus_operator_envelopes_retrigger_held_notes() {
        use citrus::state::OP_VOLUME;
        use os_dsp::curve::{GLOBAL, Point};
        use os_engine::NoteLevels;

        let run = |global| {
            let mut patch = citrus::preset::default_patch();
            // Match the local envelope's master attack and release scales to the global envelope's.
            (patch.s[0], patch.s[3]) = (128, 128);
            let art = &mut patch.modules[0].arts[OP_VOLUME];
            art.env_amount = 1.0;
            art.env.enabled = true;
            art.env.flags = if global { GLOBAL } else { 0 };
            art.env.decay = 1;
            art.env.sustain = 1;
            art.env.points = vec![
                Point { level: 0.0, ..Point::default() },
                Point { dist: 0.45, level: 1.0, ..Point::default() },
                Point { dist: 0.2, level: 0.0, ..Point::default() },
            ];
            art.env.keep_sytrus();
            let mut s = session_at_48k(crate::projects::test_project());
            let bytes = patch.to_bytes(None);
            let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Citrus gated sine".into(), bytes.clone());
            sync_citrus(&mut s);
            assert_eq!(s.plugins.sytrus_file_state(row), Some(bytes));
            let host = s.plugins.hosted[&row].plugin.clone() as SharedInstrument;
            let attack = |id, pan| {
                host.lock().unwrap().scheduled_note_start(0, 60, 100.0 / 128.0, 0.0, NoteLevels { pan, ..Default::default() }, id);
            };
            let peak = |frames| {
                let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
                host.lock().unwrap().process(48000, &mut l, &mut r);
                [&l[frames - 1024..], &r[frames - 1024..]].map(|side| side.iter().fold(0.0f32, |p, v| p.max(v.abs())))
            };

            attack(1, -1.0);
            let held = peak(14000);
            attack(2, 1.0);
            let overlap = peak(2048);
            let settled = peak(14000);
            host.lock().unwrap().scheduled_note_off(0, 60, None, 1);
            attack(3, 1.0);
            let after_release = peak(8000);
            eprintln!("Citrus with shared envelopes {global}: held {held:?}, reattacked {overlap:?}, sustained {settled:?}, released left {after_release:?}");
            assert!(after_release[0] < 0.01 && after_release[1] > 0.1, "release should finish under the next attack: {after_release:?}");
            drop(host);
            drop(s);
            crate::plugins::sweep_retired();
            (held, overlap, settled)
        };
        let (held, local, local_sustain) = run(false);
        let (global_held, global, global_sustain) = run(true);
        assert!(held[0] > 0.1 && held[1] < 1e-5 && (held[0] - global_held[0]).abs() < 0.01);
        assert!(local[0] > held[0] * 0.95 && (0.02..0.4).contains(&(local[1] / held[0])) && local_sustain[1] > held[0] * 0.95);
        assert!(global[0] < global_held[0] * 0.4 && (global[1] - global[0]).abs() < global_held[0] * 0.04,
            "held notes should share the second attack: {global:?} after {global_held:?}");
        assert!(global_sustain.iter().all(|p| *p > held[0] * 0.95), "both notes should reach sustain: {global_sustain:?}");
    }

    /// A state Citrus cannot read is played as the default patch and still saved as it came.
    #[test]
    fn unreadable_sytrus_states_are_kept() {
        let mut pl = Plugins::default();
        pl.available = crate::plugins::builtin();
        let index = pl.index_of(CITRUS).unwrap();
        pl.create_with(0, index, Some(&citrus::plugin_state_from_fl(&[4, 5, 6]))).unwrap();
        assert_eq!(pl.sytrus_file_state(0), Some(vec![4, 5, 6]));
    }

    /// `.fst` files are listed at any depth with their folder path, and one is read into a Citrus plugin state.
    #[test]
    fn fst_presets_are_listed_and_read() {
        let dir = std::env::temp_dir().join(format!("openstudio-citrus-fst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Bass").join("Deep")).unwrap();
        let fl = saw_state();
        let fst = citrus::preset::test_fst(&fl);
        std::fs::write(dir.join("Default.fst"), &fst).unwrap();
        std::fs::write(dir.join("Bass").join("Deep").join("Sub.fst"), &fst).unwrap();
        std::fs::write(dir.join("Bass").join("notes.txt"), b"x").unwrap();
        let l = fst_presets_in(&dir);
        let names: Vec<&str> = l.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["Bass - Deep/Sub", "Default"]);
        let st = fst_state(&l[0].path).unwrap().unwrap();
        assert_eq!(citrus::fl_from_plugin_state(&st), Some(fl));
        assert!(fst_state(&dir.join("Bass").join("notes.txt")).is_none());
        std::fs::write(dir.join("Bad.fst"), b"nope").unwrap();
        assert!(fst_state(&dir.join("Bad.fst")).unwrap().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
