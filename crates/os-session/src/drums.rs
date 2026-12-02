// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Drum Sampler in Lemon Studio: compiled in like Citrus, it plays every FPC channel of a project (started from
//! the state the file holds, its layers' samples opened from the stored paths) and every one added from the picker;
//! saving writes the state it plays back into the channel byte for byte, so the file keeps its own plugin with its
//! pads and samples.
//!
// spec: plugins/lemon-drum-sampler.md §4 (app integration); plugins/fpc.md §1

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use os_model::{Channel, ChannelKind, Project};

use crate::plugins::{Plugins, FX_KEY};

/// The built-in plugin's name (picker, window title).
pub const LEMON_DRUMS: &str = "Lemon Drum Sampler";
/// The plugin id project files store for it (event 201).
pub const FILE_NAME: &str = "FPC";

/// Whether file id `id` names the original's drum sampler (any case).
pub fn is_file_name(id: &str) -> bool {
    id.eq_ignore_ascii_case(FILE_NAME)
}

/// Whether a channel holds the file's FPC.
pub fn is_fpc(ch: &Channel) -> bool {
    ch.kind == ChannelKind::Plugin && ch.plugin.as_deref().is_some_and(is_file_name)
}

impl Plugins {
    /// The FPC state the Lemon Drum Sampler on rack row `row` plays, `None` when the row hosts something else.
    pub fn drums_file_state(&self, row: usize) -> Option<Vec<u8>> {
        #[cfg(feature = "stock-drum-sampler")]
        {
            let h = self.hosted.get(&row)?;
            let p = h.lock_for_state()?;
            if p.desc().name != LEMON_DRUMS || !crate::project_plugins::is_builtin(p.desc()) {
                return None;
            }
            lemon_drum_sampler::params::fl_from_plugin_state(&p.save_state()?)
        }
        #[cfg(not(feature = "stock-drum-sampler"))]
        {
            let _ = (self, row);
            None
        }
    }
}

/// Before a save: every hosted Lemon Drum Sampler writes the state it plays into its channel as the file's FPC (a
/// channel keeps its own spelling of the id).
pub fn store(proj: &mut Project, plugins: &Plugins) {
    for row in plugins.hosted.range(..FX_KEY).map(|(&k, _)| k).collect::<Vec<_>>() {
        let Some(st) = plugins.drums_file_state(row) else { continue };
        if let Some(ch) = proj.channels.get_mut(row).filter(|c| c.kind == ChannelKind::Plugin) {
            if !ch.plugin.as_deref().is_some_and(is_file_name) {
                ch.plugin = Some(FILE_NAME.into());
            }
            ch.plugin_state = Some(st);
        }
    }
}

/// The plugin state for a channel's FPC state: every layer's stored sample path resolved for the plugin to open (FL's
/// placeholders made real), the stored paths kept in the state.
pub fn plugin_state(st: &crate::settings_file::SettingsStore, fl: &[u8]) -> Vec<u8> {
    #[cfg(feature = "stock-drum-sampler")]
    {
        let paths: Vec<String> = lemon_drum_sampler::params::stored_paths(fl).iter().map(|p| crate::plugins::resolve_sample(st, p)).collect();
        lemon_drum_sampler::params::plugin_state_from_fl(fl, &paths)
    }
    #[cfg(not(feature = "stock-drum-sampler"))]
    {
        let _ = st;
        fl.to_vec()
    }
}

/// Hosts Lemon Drum Sampler on every FPC channel without an instance, started from the channel's saved state (a new
/// instance's when it has none). A row waiting for the picker's own instance is left to it; a row whose instance
/// failed is not tried again.
pub fn sync_drums(s: &mut crate::session::Session) {
    if crate::project_plugins::native_first() {
        return;
    }
    let Some(index) = s.plugins.index_of(LEMON_DRUMS) else { return };
    let pending = s.pending_plugin.map(|(r, _)| r);
    let rows: Vec<usize> = (0..s.project.channels.len())
        .filter(|&r| is_fpc(&s.project.channels[r]))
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
                s.touched.views.push(crate::session::View::Message(format!("{LEMON_DRUMS}: {e}")));
            }
        }
    }
    if added {
        s.transport.set_instruments(s.plugins.instruments());
        s.dirty = true;
    }
    s.touched.repaint = true;
}

#[cfg(all(test, feature = "stock-drum-sampler"))]
mod tests {
    use super::*;
    use lemon_drum_sampler::state::State;
    use os_engine::SharedInstrument;

    /// An FPC state with `path` on pad 2 (key 36).
    fn state_for(path: &std::path::Path) -> Vec<u8> {
        let mut s = State::default();
        s.set_sample(1, &path.to_string_lossy());
        s.to_bytes()
    }

    /// A 0.1 s stereo 16-bit WAV at 44.1 kHz: a tone.
    fn wav(name: &str) -> std::path::PathBuf {
        let frames = 4410usize;
        let mut data = Vec::new();
        for i in 0..frames {
            let v = ((i as f32 * 0.05).sin() * 16000.0) as i16;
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
        let p = std::env::temp_dir().join(format!("openstudio-drums-{}-{name}.wav", std::process::id()));
        std::fs::write(&p, f).unwrap();
        p
    }

    fn peak(i: &mut dyn os_engine::Instrument) -> f32 {
        let (mut l, mut r) = (vec![0.0f32; 2400], vec![0.0f32; 2400]);
        i.process(48000, &mut l, &mut r);
        l.iter().chain(&r).fold(0.0f32, |m, v| m.max(v.abs()))
    }

    #[test]
    fn a_hosted_pad_plays_into_its_offset_bus() {
        const FRAMES: usize = 2400;
        let path = wav("output-offset");
        let mut state = State::parse(&state_for(&path)).unwrap();
        state.set_pad(1, lemon_drum_sampler::state::PAD_OUTPUT, 2);
        let file_state = state.to_bytes();
        let mut plugins = Plugins::default();
        plugins.available = crate::plugins::builtin();
        plugins.set_rate(48000);
        let index = plugins.index_of(LEMON_DRUMS).unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        plugins.create_with(0, index, Some(&plugin_state(&settings, &file_state))).unwrap();
        let shared = plugins.hosted[&0].plugin.clone() as SharedInstrument;
        let mut instrument = shared.lock().unwrap();
        assert!(instrument.extra_outputs() >= 2);
        instrument.note_on(0, 36, 100.0 / 128.0);
        let (mut left, mut right) = (vec![0.0; FRAMES], vec![0.0; FRAMES]);
        let mut extra = vec![0.0; 4 * FRAMES];
        instrument.process_extra(48000, &mut left, &mut right, &mut extra);
        assert!(left.iter().chain(&right).all(|v| *v == 0.0));
        assert!(extra[..2 * FRAMES].iter().all(|v| *v == 0.0));
        assert!(extra[2 * FRAMES..].iter().any(|v| v.abs() > 0.2));
        drop(instrument);
        assert_eq!(plugins.drums_file_state(0), Some(file_state));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn addressed_chokes_keep_sibling_voices_and_pad_outputs_after_native_reopen() {
        use crate::{history, presets::{WindowEdit, window_edit_in}, project_io, session::Session};
        use lemon_drum_sampler::state::{L_PAN, PAD_OUTPUT};
        use os_engine::NoteLevels;

        const FRAMES: usize = 2048;
        let dir = std::env::temp_dir().join(format!("lemon-pad-chokes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Long test hit.wav");
        let audio: Vec<_> = (0..16000).flat_map(|frame| [(frame as f32 * 0.06).sin() * 0.4; 2]).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&file).unwrap(), 48000, &audio).unwrap();

        let mut kit = State::default();
        let sample = file.to_str().unwrap();
        assert!(kit.load_layer(1, 0, sample));
        assert!(kit.load_layer(1, 1, sample));
        assert!(kit.spread_even(1));
        kit.set_layer(1, 0, L_PAN, -128);
        kit.set_layer(1, 1, L_PAN, 128);
        assert!(kit.load_layer(2, 0, sample));
        kit.set_pad(2, PAD_OUTPUT, 2);

        let session = |project| {
            let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(48000);
            s
        };
        let mut s = session(crate::projects::test_project());
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Split hats".into(), kit.to_bytes());
        crate::control::settle_in(&mut s);
        sync_drums(&mut s);

        let check = |s: &Session, output: usize| {
            let mut instrument = s.plugins.hosted[&row].plugin.lock().unwrap();
            let mut left = [0.0f32; FRAMES];
            let mut right = [0.0; FRAMES];
            let mut aux = [0.0; 4 * FRAMES];
            let peak = |a: &[f32]| a.iter().fold(0.0f32, |max, &sample| max.max(sample.abs()));
            let bus = (output - 1) * FRAMES * 2..output * FRAMES * 2;
            let other_bus = (2 - output) * FRAMES * 2..(3 - output) * FRAMES * 2;
            for (key, velocity, id) in [(36, 40.0, 101), (36, 100.0, 102), (42, 100.0, 103)] {
                instrument.scheduled_note_start(0, key, velocity / 128.0, 0.0, NoteLevels::default(), id);
            }
            instrument.process_extra(48000, &mut left, &mut right, &mut aux);
            assert!(peak(&left) > 0.05 && peak(&right) > 0.05);
            assert!(peak(&aux[bus.clone()]) > 0.05);
            assert!(peak(&aux[other_bus]) < 1e-6);

            instrument.voice_choke(0, 36, 101);
            instrument.process_extra(48000, &mut left, &mut right, &mut aux);
            assert!(peak(&left[1024..]) < 1e-6, "addressed soft voice should stop");
            assert!(peak(&right[1024..]) > 0.05, "the other address on that pad should keep sounding");
            assert!(peak(&aux[bus.clone()]) > 0.05, "a different pad should keep sounding on its mixer output");

            instrument.choke(0, 36);
            instrument.process_extra(48000, &mut left, &mut right, &mut aux);
            assert!(peak(&right[1024..]) < 1e-6, "key choke should stop the other voice on that pad");
            assert!(peak(&aux[bus.clone()]) > 0.05);

            instrument.midi(0, [0xb0, 123, 0]);
            instrument.process_extra(48000, &mut left, &mut right, &mut aux);
            assert!(aux[bus].chunks_exact(FRAMES).all(|side| peak(&side[1024..]) < 1e-6),
                "global panic should still stop the other pad");
        };

        check(&s, 2);
        let before = s.plugins.state(row).unwrap();
        kit.set_pad(2, PAD_OUTPUT, 1);
        assert!(s.plugins.set_state(row, &plugin_state(&s.settings, &kit.to_bytes())));
        let steps = s.history.done;
        window_edit_in(&mut s, row, WindowEdit::From(before));
        assert_eq!(s.history.done, steps + 1);
        check(&s, 1);
        assert_eq!(history::undo_in(&mut s).as_deref(), Some("Plugin edit"));
        crate::control::host::host_commands(&mut s);
        check(&s, 2);
        assert_eq!(history::redo_in(&mut s).as_deref(), Some("Plugin edit"));
        crate::control::host::host_commands(&mut s);

        let path = dir.join("Split hats.lemon");
        let snapshot = s.project.clone();
        project_io::write_in(&mut s, &path, snapshot, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&path).unwrap();
        let reloaded = State::parse(reopened.channels[row].plugin_state.as_deref().unwrap()).unwrap();
        assert_eq!(reloaded.pad(2).unwrap().output, 1);
        let mut back = session(reopened);
        sync_drums(&mut back);
        check(&back, 1);
        drop(back);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn authored_pad_velocity_layers_follow_host_undo_and_native_reopen() {
        use crate::{history, presets::{WindowEdit, window_edit_in}, project_io, session::Session};
        use lemon_drum_sampler::state::{L_VEL_HI, L_VEL_LO};

        let dir = std::env::temp_dir().join(format!("lemon-pad-layers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<_> = [440.0f32, 660.0, 880.0].into_iter().enumerate().map(|(i, hz)| {
            let path = dir.join(format!("Take {i}.wav"));
            let audio: Vec<_> = (0..4096).flat_map(|frame| {
                let v = (std::f32::consts::TAU * hz * frame as f32 / 48000.0).sin() * 0.5;
                [v, v]
            }).collect();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), 48000, &audio).unwrap();
            path
        }).collect();
        let play = |s: &Session, row: usize, velocity: u8, want: Option<f32>| {
            let mut p = s.plugins.hosted[&row].plugin.lock().unwrap();
            let (mut left, mut right) = (vec![0.0; 4800], vec![0.0; 4800]);
            os_engine::Instrument::note_on(&mut *p, 0, 37, f32::from(velocity) / 128.0);
            os_engine::Instrument::process(&mut *p, 48000, &mut left, &mut right);
            if let Some(want) = want {
                let window = &left[512..3584];
                assert!(window.iter().any(|x| x.abs() > 0.03), "no pad output at velocity {velocity}");
                let cycles = window.windows(2).filter(|v| v[0] <= 0.0 && v[1] > 0.0).count();
                let actual = cycles as f32 * 48000.0 / window.len() as f32;
                assert!((want - actual).abs() < 18.0, "velocity {velocity}: wanted {want} Hz, heard {actual} Hz");
            } else {
                assert!(left.iter().chain(&right).all(|x| x.abs() < 1e-6), "velocity {velocity} should sit in the original gap");
            }
        };
        let settings = crate::settings_file::SettingsStore::memory();
        let mut state = State::default();
        assert!(state.load_layer(0, 0, files[0].to_str().unwrap()));
        assert!(state.load_layer(0, 1, files[1].to_str().unwrap()));
        state.set_layer(0, 0, L_VEL_HI, 63);
        state.set_layer(0, 1, L_VEL_LO, 64);
        let mut s = Session::new(crate::projects::test_project(), crate::transport::Transport::new(None), settings);
        s.plugins = Plugins::builtins();
        s.plugins.set_rate(48000);
        let row = crate::projects::add_plugin_channel_in(&mut s, FILE_NAME, "Velocity kit".into(), state.to_bytes());
        crate::control::settle_in(&mut s);
        sync_drums(&mut s);
        play(&s, row, 62, Some(440.0));
        play(&s, row, 63, None);
        play(&s, row, 64, Some(660.0));

        let initial = s.plugins.state(row).unwrap();
        assert!(state.load_layer(0, 1, files[2].to_str().unwrap()));
        assert!(s.plugins.set_state(row, &plugin_state(&s.settings, &state.to_bytes())));
        window_edit_in(&mut s, row, WindowEdit::From(initial));
        play(&s, row, 62, Some(440.0));
        play(&s, row, 64, Some(880.0));

        let before_spread = s.plugins.state(row).unwrap();
        let steps = s.history.done;
        assert!(state.spread_even(0));
        assert!(s.plugins.set_state(row, &plugin_state(&s.settings, &state.to_bytes())));
        window_edit_in(&mut s, row, WindowEdit::From(before_spread));
        assert_eq!(s.history.done, steps + 1);
        play(&s, row, 63, Some(440.0));
        play(&s, row, 64, Some(880.0));

        assert_eq!(history::undo_in(&mut s).as_deref(), Some("Plugin edit"));
        crate::control::host::host_commands(&mut s);
        play(&s, row, 63, None);
        play(&s, row, 64, Some(880.0));
        assert_eq!(history::undo_in(&mut s).as_deref(), Some("Plugin edit"));
        crate::control::host::host_commands(&mut s);
        play(&s, row, 64, Some(660.0));
        assert_eq!(history::redo_in(&mut s).as_deref(), Some("Plugin edit"));
        crate::control::host::host_commands(&mut s);
        play(&s, row, 64, Some(880.0));
        assert_eq!(history::redo_in(&mut s).as_deref(), Some("Plugin edit"));
        crate::control::host::host_commands(&mut s);

        let path = dir.join("Velocity kit.lemon");
        let p = s.project.clone();
        project_io::write_in(&mut s, &path, p, Vec::new(), project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = project_io::read(&path).unwrap();
        let restored = State::parse(reopened.channels[row].plugin_state.as_deref().unwrap()).unwrap();
        let pad = restored.pad(0).unwrap();
        assert_eq!(pad.layers.iter().map(|l| (l.path.as_str(), l.vel_lo, l.vel_hi)).collect::<Vec<_>>(), [
            (files[0].to_str().unwrap(), 0, 64), (files[2].to_str().unwrap(), 64, 127),
        ]);
        let mut loaded = Session::new(reopened, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
        loaded.plugins = Plugins::builtins();
        loaded.plugins.set_rate(48000);
        sync_drums(&mut loaded);
        play(&loaded, row, 63, Some(440.0));
        play(&loaded, row, 64, Some(880.0));
        drop(loaded);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The built-in Lemon Drum Sampler starts from a channel's state, opens its pad's sample, plays it on the pad's key
    /// (and nothing on another key) and gives the same bytes back.
    #[test]
    fn builtin_drums_take_and_give_the_file_state() {
        let st = &crate::settings_file::SettingsStore::memory();
        let path = wav("plays");
        let mut pl = Plugins::default();
        pl.available = crate::plugins::builtin();
        pl.set_rate(48000);
        let index = pl.index_of(LEMON_DRUMS).expect("built-in Lemon Drum Sampler");
        assert!(crate::project_plugins::is_builtin(&pl.available[index].desc));
        assert_eq!(crate::plugin_db::category(&pl.available[index].desc), "Sampler");
        let fl = state_for(&path);
        pl.create_with(1, index, Some(&plugin_state(st, &fl))).unwrap();
        assert_eq!(pl.drums_file_state(1), Some(fl.clone()));
        let inst = pl.hosted[&1].plugin.clone() as SharedInstrument;
        let mut i = inst.lock().unwrap();
        i.note_on(0, 60, 100.0 / 128.0);
        assert!(peak(&mut *i) == 0.0, "no pad on C5");
        i.note_on(0, 36, 100.0 / 128.0);
        let p = peak(&mut *i);
        assert!(p > 0.2 && p < 1.0, "the pad sounds: {p}");
        drop(i);
        assert_eq!(pl.drums_file_state(99), None);
        let _ = std::fs::remove_file(path);
    }

}
