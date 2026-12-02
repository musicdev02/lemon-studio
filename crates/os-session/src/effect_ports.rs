// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The input ports of the hosted effects in the mixer's slots, as the project saves them, and attaching the effects to
//! an engine with them (spec: audio/sidechain.md "Hosted plugins' input buses").

use os_flp::wrapper::{self, WRAPPER};
use os_model::Project;

/// The plugin name a project file stores for Vocodex (file-format identifier, kept for interop): slots with it are
/// played and edited by Lemon Vocoder (spec: plugins/lemon-vocoder.md §6).
pub const VOCODEX_FILE_NAME: &str = "Vocodex";

/// The input ports a mixer slot's wrapped plugin is saved with: its main and first auxiliary input bus, each the number
/// of a track's input counted from 1, 0 for none (spec: audio/sidechain.md "Hosted plugins' input buses"). Vocodex
/// slots use the inputs identified by their modulator and carrier selectors.
pub fn slot_ports(project: &Project, track: usize, slot: usize) -> (usize, usize) {
    let Some(s) = project.mixer.iter().find(|m| usize::from(m.index) == track).and_then(|m| m.slots.get(slot)?.as_ref()) else {
        return (0, 0);
    };
    if s.name.eq_ignore_ascii_case(VOCODEX_FILE_NAME) {
        return vocoder_ports(&s.state);
    }
    if s.name != WRAPPER {
        return (0, 0);
    }
    let ports = wrapper::input_ports(&s.state);
    let port = |b: usize| ports.get(b).map_or(0, |&p| p.max(0) as usize);
    (port(0), port(1))
}

fn vocoder_ports(raw: &[u8]) -> (usize, usize) {
    use os_engine::effects::vocoder::{Routing, Settings};
    Routing::from_state(raw).unwrap_or_else(|| Settings::default().routing()).input_ports()
}

/// The output ports a channel's wrapped plugin is saved with, past its main output: for each extra output, the number
/// of mixer tracks after the channel's own that it plays into, 0 for none (spec: audio/multi-output.md). Empty for a
/// channel that sets none.
pub fn channel_outputs(ch: &os_model::Channel) -> Vec<usize> {
    if ch.kind != os_model::ChannelKind::Plugin || ch.plugin.as_deref() != Some(WRAPPER) {
        return Vec::new();
    }
    let ports = ch.plugin_state.as_deref().map(wrapper::output_ports).unwrap_or_default();
    let mut out: Vec<usize> = ports.iter().skip(1).map(|&p| usize::try_from(p).unwrap_or(0)).collect();
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

/// Gives `e` every channel's output ports from `project` (`channel_outputs`).
pub fn attach_outputs(e: &mut os_engine::Engine, project: &Project) {
    #[cfg(feature = "stock-drum-sampler")]
    let highest_track = project.mixer.iter().map(|t| usize::from(t.index)).max().unwrap_or(0);
    for (c, ch) in project.channels.iter().enumerate() {
        #[cfg(feature = "stock-drum-sampler")]
        if crate::drums::is_fpc(ch) && !crate::project_plugins::native_first() {
            // Each stock pad chooses the bus matching its offset. Route the existing mixer tracks so an editor
            // can change the pad's offset at once, without a project or transport rebuild.
            let max = highest_track.min(lemon_drum_sampler::state::OUTPUT_OFFSETS);
            e.set_channel_outputs(c, (1..=max).collect());
            continue;
        }
        #[cfg(feature = "stock-soundfont")]
        if crate::soundfont::is_soundfont(ch) && !crate::project_plugins::native_first() {
            let sends = soundfont_sends(ch.plugin_state.as_deref().unwrap_or_default());
            e.set_channel_output_tracks(c, sends.to_vec());
            continue;
        }
        let ports = channel_outputs(ch);
        if !ports.is_empty() {
            e.set_channel_outputs(c, ports);
        }
    }
}

#[cfg(feature = "stock-soundfont")]
fn soundfont_sends(raw: &[u8]) -> [Option<usize>; 2] {
    let Some(state) = lemon_soundfont::state::State::parse(raw) else { return [None, None] };
    state.send_tracks().map(|track| track.map(usize::from))
}

/// Sends edited stock-plugin routes to playback on the same host tick as the editor or undo.
#[allow(deprecated)] // Synchronizes the stored route for an existing plugin edit.
pub(crate) fn refresh_port_state(ses: &mut crate::session::Session, key: usize) {
    let changed = if let Some((track, slot)) = crate::plugins::fx_of(key) {
        let Some(current) = ses.project.mixer.iter().find(|m| m.index == track).and_then(|m| m.slots[usize::from(slot)].as_ref()) else { return };
        if !current.name.eq_ignore_ascii_case(VOCODEX_FILE_NAME) {
            return;
        }
        let Some(desc) = ses.plugins.descriptor(key).filter(crate::project_plugins::is_builtin) else { return };
        if desc.name != crate::plugins::LEMON_VOCODER {
            return;
        }
        let Some(blob) = ses.plugins.state(key) else { return };
        let Some(now) = crate::plugins::fl_from_recreation_state(crate::plugins::LEMON_VOCODER, &blob) else { return };
        if let Some(contour) = lemon_small_fx::vocoder::contour_from_plugin_state(&blob) {
            if contour.packed() == 0 {
                ses.vocoder_contour.remove(&current.id.0);
            } else {
                ses.vocoder_contour.insert(current.id.0, contour.packed());
            }
        }
        if vocoder_ports(&current.state) == vocoder_ports(&now) {
            return;
        }
        ses.project.write_if(|project| {
            let Some(slot) = project.mixer.iter_mut().find(|m| m.index == track).and_then(|m| m.slots[usize::from(slot)].as_mut()) else { return false };
            slot.state = now;
            true
        })
    } else {
        #[cfg(feature = "stock-soundfont")]
        {
            let Some(channel) = ses.project.channels.get(key).filter(|ch| crate::soundfont::is_soundfont(ch)) else { return };
            let Some(desc) = ses.plugins.descriptor(key).filter(crate::project_plugins::is_builtin) else { return };
            if desc.name != crate::soundfont::LEMON_SOUNDFONT {
                return;
            }
            let Some(blob) = ses.plugins.state(key) else { return };
            let Some(now) = lemon_soundfont::params::fl_from_plugin_state(&blob) else { return };
            if let Some(quality) = lemon_soundfont::params::quality_from_plugin_state(&blob) {
                ses.soundfont_quality.insert(channel.id.0, quality);
            } else {
                ses.soundfont_quality.remove(&channel.id.0);
            }
            if soundfont_sends(channel.plugin_state.as_deref().unwrap_or_default()) == soundfont_sends(&now) {
                return;
            }
            ses.project.write_if(|project| {
                project.channels[key].plugin_state = Some(now);
                true
            })
        }
        #[cfg(not(feature = "stock-soundfont"))]
        false
    };
    if changed {
        ses.transport.update(&ses.project);
    }
}

/// An effect output can use an existing cable, including one at zero send gain. Feedback cables are excluded.
pub fn valid_output(project: &Project, source: u16, dest: u16) -> bool {
    source != 0 && source != dest
        && project.mixer.iter().any(|m| m.index == source && m.routes.contains(&dest))
        && project.mixer.iter().any(|m| m.index == dest)
        && !crate::edit::mixer::reach_in(project, dest, true).contains(&source)
}

/// The selected destination of an auxiliary bus, when its cable can still carry it.
pub fn slot_output(project: &Project, track: usize, slot: usize, bus: u8) -> Option<usize> {
    slot_output_routes(project, track, slot).find_map(|(k, dest)| (k == bus).then_some(dest))
}

pub fn slot_output_routes(project: &Project, track: usize, slot: usize) -> impl Iterator<Item = (u8, usize)> + '_ {
    let source = project.mixer.iter().find(|m| usize::from(m.index) == track)
        .and_then(|m| Some((m.index, m.slots.get(slot)?.as_ref()?.id.0)));
    project.effect_outputs.iter().filter_map(move |route| {
        let (track, slot_id) = source?;
        if route.slot_id != slot_id {
            return None;
        }
        let dest = project.mixer.iter().find(|m| m.id.0 == route.destination_id)?.index;
        valid_output(project, track, dest).then_some((route.bus, usize::from(dest)))
    })
}

/// Attaches hosted effects to `e` with the input and auxiliary output routes their slots use in `project`.
pub fn attach_effects(e: &mut os_engine::Engine, project: &Project, fx: impl IntoIterator<Item = (usize, usize, os_engine::SharedEffect)>) {
    for (t, s, f) in fx {
        e.set_effect(t, s, f);
        let (main, aux) = slot_ports(project, t, s);
        e.set_effect_ports(t, s, main, aux);
        for (bus, destination) in slot_output_routes(project, t, s) {
            e.set_effect_output_bus(t, s, bus, Some(destination));
        }
    }
}

#[cfg(all(test, feature = "stock-vocoder"))]
mod tests {
    use super::*;
    use os_engine::effects::vocoder as dsp;
    use os_engine::{Engine, PlayMode, SampleLibrary};
    use os_model::{Id, Note, SlotPlugin};

    const RATE: u32 = 44100;
    const TONES: [f64; 3] = [250.0, 1000.0, 3200.0];

    fn input_wavs(name: &str) -> (std::path::PathBuf, Project) {
        let dir = std::env::temp_dir().join(format!("lemon-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut project = crate::projects::test_project();
        project.channels.truncate(3);
        project.mixer.truncate(4);
        for (i, hz) in TONES.into_iter().enumerate() {
            let path = dir.join(["Own.wav", "Modulator.wav", "Carrier.wav"][i]);
            let wave: Vec<_> = (0..RATE).flat_map(|n| {
                let value = (0.4 * (std::f64::consts::TAU * hz * f64::from(n) / f64::from(RATE)).sin()) as f32;
                [value, value]
            }).collect();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), RATE, &wave).unwrap();
            project.channels[i].sample_path = Some(path.to_string_lossy().into_owned());
            project.patterns[0].notes.push(Note { length: 192, ..Note::step(i as u16, 0) });
        }
        for track in &mut project.mixer[2..4] {
            track.routes = vec![1];
            track.send_levels = vec![(1, 0.0)];
        }
        (dir, project)
    }

    fn vocoder_state(modulator: i32, carrier: i32) -> Vec<u8> {
        let mut raw = dsp::default_state();
        let at = dsp::settings_at(&raw).unwrap();
        for (id, value) in [(dsp::MOD_INPUT, modulator), (dsp::CAR_INPUT, carrier), (dsp::WET, 0), (dsp::MOD, 12800),
            (dsp::CAR, 6400), (dsp::MOD_HP, 0), (dsp::CAR_LP, 65536)]
        {
            raw[at + 4 * id..at + 4 * id + 4].copy_from_slice(&value.to_le_bytes());
        }
        raw
    }

    fn amplitudes(mut engine: Engine) -> [f64; 3] {
        let out = engine.render_all(512);
        let range = out[17640..35280].iter().step_by(2);
        TONES.map(|hz| {
            let (real, imag) = range.clone().enumerate().fold((0.0, 0.0), |(real, imag), (i, &value)| {
                let (sin, cos) = (std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin_cos();
                (real + f64::from(value) * cos, imag + f64::from(value) * sin)
            });
            real.hypot(imag) * 2.0 / range.len() as f64
        })
    }

    #[test]
    fn vocodex_routes_two_external_wavs_without_replacing_the_dry_track() {
        let (dir, project) = input_wavs("dual-vocoder");

        let render = |modulator: i32, carrier: i32, mix, hosted| {
            let raw = vocoder_state(modulator, carrier);
            let mut project = project.clone();
            project.mixer[1].slots[0] = Some(SlotPlugin { id: Id::NONE, name: VOCODEX_FILE_NAME.into(), state: raw.clone() });
            project.mixer[1].slot_mix[0] = mix;
            assert_eq!(slot_ports(&project, 1, 0), (modulator as usize, carrier as usize));
            let mut engine = Engine::new(&project, &mut SampleLibrary::new(None), RATE, PlayMode::Pattern(1));
            if hosted {
                let mut plugins = crate::plugins::Plugins::builtins();
                plugins.set_rate(RATE);
                let index = plugins.effect_index(crate::plugins::LEMON_VOCODER).unwrap();
                let state = crate::plugins::recreation_state_from_fl(crate::plugins::LEMON_VOCODER, &raw).unwrap();
                plugins.create_effect(1, 0, index, Some(&state)).unwrap();
                assert_eq!(plugins.recreation_file_state(crate::plugins::fx_key(1, 0), VOCODEX_FILE_NAME), Some(raw));
                attach_effects(&mut engine, &project, plugins.effects());
            }
            amplitudes(engine)
        };

        for hosted in [false, true] {
            let [own, voice, carrier] = render(1, 2, 1.0, hosted);
            assert!(own < 1e-4 && carrier > 0.02 && voice > 2.0 * carrier, "hosted {hosted}, own {own}, voice {voice}, carrier {carrier}");
            let [own, voice, carrier] = render(2, 1, 1.0, hosted);
            assert!(own < 1e-4 && voice > 0.02 && carrier > 2.0 * voice, "swapped, hosted {hosted}, own {own}, voice {voice}, carrier {carrier}");
            assert!(render(1, 2, 0.5, hosted)[0] > 0.07, "the original track remains in the mix control's dry path");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wrapped_vocoder_main_and_sidechain_choices_survive_save_and_reopen() {
        use crate::control::{Command, host::host_commands, run_in, settle_in};
        use crate::plugins::{LEMON_VOCODER, Plugins, fx_key};
        use crate::{project_io, project_plugins, session::Session, settings_file::SettingsStore, transport::Transport};

        let new_session = |project| {
            let mut s = Session::new(project, Transport::new(None), SettingsStore::memory());
            s.plugins = Plugins::builtins();
            s.plugins.set_rate(RATE);
            s
        };
        let (dir, project) = input_wavs("wrapped-vocoder");
        let mut s = new_session(project);
        settle_in(&mut s);
        let track = s.project.mixer[1].id.0;
        run_in(&mut s, vec![Command::AddEffect { track, slot: Some(0), plugin: LEMON_VOCODER.into() }]).unwrap();
        host_commands(&mut s);
        let key = fx_key(1, 0);
        let blob = crate::plugins::recreation_state_from_fl(LEMON_VOCODER, &vocoder_state(0, 1)).unwrap();
        assert!(s.plugins.set_state(key, &blob));

        let main = |port| Command::SetSlotMainInput { track, slot: 0, port };
        let sidechain = |port| Command::SetSlot { track, slot: 0, enabled: None, mix: None, name: None, color: None,
            sidechain: Some(port), auto_bypass: None, threaded: None };
        let (_, undo) = run_in(&mut s, vec![sidechain(2), main(1)]).unwrap();
        assert_eq!(slot_ports(&s.project, 1, 0), (1, 2));
        run_in(&mut s, undo).unwrap();
        assert_eq!(slot_ports(&s.project, 1, 0), (0, 0));
        run_in(&mut s, vec![main(1), sidechain(0)]).unwrap();
        assert_eq!(slot_ports(&s.project, 1, 0), (1, 0));
        run_in(&mut s, vec![sidechain(2), main(0)]).unwrap();
        assert_eq!(slot_ports(&s.project, 1, 0), (0, 2));
        run_in(&mut s, vec![main(1)]).unwrap();

        let path = dir.join("vocoding.lemon");
        let (saved, message) = project_io::save(&mut s, &path);
        assert!(saved.is_ok(), "{message}");
        let mut reopened = new_session(Project::default());
        project_io::open_headless(&mut reopened, &path).unwrap();
        project_plugins::sync_wrapped(&mut reopened);
        assert_eq!(slot_ports(&reopened.project, 1, 0), (1, 2));
        assert_eq!(reopened.plugins.descriptor(key).unwrap().name, LEMON_VOCODER);
        let mut engine = Engine::new(&reopened.project, &mut SampleLibrary::new(None), RATE, PlayMode::Pattern(1));
        attach_effects(&mut engine, &reopened.project, reopened.plugins.effects());
        let [own, voice, carrier] = amplitudes(engine);
        assert!(own < 1e-4 && carrier > 0.02 && voice > 2.0 * carrier, "own {own}, voice {voice}, carrier {carrier}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;
    use crate::control::{Command, run_in, settle_in};
    use crate::plugins::{Hosted, fx_key};
    use crate::session::Session;
    use os_host::{Descriptor, Format, Kind, Plugin};
    use os_model::{Id, SlotPlugin};
    use std::sync::{Arc, Mutex};

    struct AuxEffect(Descriptor);

    impl os_engine::Instrument for AuxEffect {
        fn note_on(&mut self, _: u32, _: u8, _: f32) {}
        fn note_off(&mut self, _: u32, _: u8) {}
        fn process(&mut self, _: u32, _: &mut [f32], _: &mut [f32]) {}
    }

    impl os_engine::HostedEffect for AuxEffect {
        fn process_fx(&mut self, _: u32, _: &mut [f32], _: &mut [f32]) {}
    }

    impl Plugin for AuxEffect {
        fn desc(&self) -> &Descriptor { &self.0 }
        fn activate(&mut self, _: u32) -> bool { true }
        fn idle(&mut self) {}
        fn has_editor(&self) -> bool { false }
        fn editor_open(&self) -> bool { false }
        fn open_editor(&mut self, _: *mut std::ffi::c_void, _: f32) -> Result<(u32, u32), String> { Err("Test effect has no editor".into()) }
        fn editor_size(&self) -> Option<(u32, u32)> { None }
        fn close_editor(&mut self) {}
        fn save_state(&self) -> Option<Vec<u8>> { None }
        fn load_state(&mut self, _: &[u8]) -> bool { false }
        fn extra_output_names(&self) -> Vec<String> { vec!["First".into(), "Second".into()] }
    }

    #[test]
    fn effect_output_assignment_survives_undo_slot_move_and_native_reopen() {
        let session = |p| Session::new(p, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
        let mut p = crate::projects::test_project();
        let opaque = vec![11, 29, 47, 113];
        p.mixer[1].slots[0] = Some(SlotPlugin { id: Id::NONE, name: "Aux Effect".into(), state: opaque.clone() });
        p.mixer[1].routes.extend([2, 3]);
        p.mixer[1].send_levels.push((2, 0.0));
        p.mixer[3].routes.push(1);
        let mut s = session(p);
        settle_in(&mut s);
        let tracks: Vec<_> = s.project.mixer.iter().map(|m| m.id.0).collect();
        let cmd = |bus, destination| Command::SetSlotOutput { track: tracks[1], slot: 0, bus, destination };
        assert!(run_in(&mut s, vec![cmd(0, Some(tracks[2]))]).is_err(), "the plugin's capabilities must be known");
        s.plugins.hosted.insert(fx_key(1, 0), Hosted::new(Arc::new(Mutex::new(AuxEffect(Descriptor {
            format: Format::Clap, id: "aux-effect".into(), name: "Aux Effect".into(), vendor: String::new(),
            version: String::new(), kind: Kind::Effect, features: Vec::new(), path: Default::default(),
        })))));
        for d in [1, 3, 4] {
            assert!(run_in(&mut s, vec![cmd(0, Some(tracks[d]))]).is_err());
        }
        run_in(&mut s, vec![Command::SetSend { from: tracks[1], to: tracks[4], level: Some(0.0) }]).unwrap();
        assert!(run_in(&mut s, vec![cmd(2, Some(tracks[4]))]).is_err());
        let first: Command = serde_json::from_value(serde_json::json!({
            "op":"set_slot_output", "track":tracks[1], "slot":0, "destination":tracks[2]
        })).unwrap();
        let (_, undo) = run_in(&mut s, vec![first, cmd(1, Some(tracks[4]))]).unwrap();
        assert_eq!(slot_output(&s.project, 1, 0, 0), Some(2));
        assert_eq!(slot_output(&s.project, 1, 0, 1), Some(4));
        let redo = crate::control::take_back_in(&mut s, undo);
        assert_eq!(slot_output(&s.project, 1, 0, 0), None);
        assert_eq!(slot_output(&s.project, 1, 0, 1), None);
        crate::control::take_back_in(&mut s, redo);
        assert_eq!(slot_output(&s.project, 1, 0, 0), Some(2));
        assert_eq!(slot_output(&s.project, 1, 0, 1), Some(4));

        run_in(&mut s, vec![Command::MoveEffect { track: tracks[1], slot: 0, to: 1 }]).unwrap();
        assert_eq!(slot_output(&s.project, 1, 1, 0), Some(2));
        assert_eq!(slot_output(&s.project, 1, 1, 1), Some(4));
        assert_eq!(slot_output(&s.project, 1, 0, 0), None);
        s.plugins.hosted.clear();
        let dir = std::env::temp_dir().join(format!("lemon-effect-output-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Route.lemon");
        let (_, message) = crate::project_io::save(&mut s, &path);
        let mut reopened = session(Project::default());
        crate::project_io::open_headless(&mut reopened, &path).unwrap_or_else(|e| panic!("{message}: {e}"));
        assert_eq!(slot_output(&reopened.project, 1, 1, 0), Some(2));
        assert_eq!(slot_output(&reopened.project, 1, 1, 1), Some(4));
        assert_eq!(reopened.project.mixer[1].slots[1].as_ref().unwrap().state, opaque);
        let (saved, message) = crate::project_io::save(&mut s, &dir.join("Route.flp"));
        assert!(saved.is_ok() && message.contains("hosted effect output routes"), "{message}");
        let disconnect = Command::SetSlotOutput { track: tracks[1], slot: 1, bus: 1, destination: None };
        assert!(run_in(&mut reopened, vec![disconnect]).is_ok());
        assert_eq!(slot_output(&reopened.project, 1, 1, 0), Some(2));
        assert_eq!(slot_output(&reopened.project, 1, 1, 1), None);
        let disconnect = Command::SetSlotOutput { track: tracks[1], slot: 1, bus: 0, destination: None };
        assert!(run_in(&mut reopened, vec![disconnect]).is_ok());
        assert!(reopened.project.effect_outputs.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
