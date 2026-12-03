// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The input ports of the hosted effects in the mixer's slots, as the project saves them, and attaching the effects to
//! an engine with them (spec: audio/sidechain.md "Hosted plugins' input buses").

use os_engine::effects::limiter::Limiter;
use os_flp::wrapper::{self, WRAPPER};
use os_model::Project;

/// The plugin name a project file stores for Vocodex (file-format identifier, kept for interop): slots with it are
/// played and edited by Lemon Vocoder (spec: plugins/lemon-vocoder.md §6).
pub const VOCODEX_FILE_NAME: &str = "Vocodex";
const LIMITER_FILE_NAME: &str = "Fruity Limiter";
const LEMON_LIMITER: &str = "Lemon Limiter";

/// The input ports a mixer slot's wrapped plugin is saved with: its main and first auxiliary input bus, each the number
/// of a track's input counted from 1, 0 for none (spec: audio/sidechain.md "Hosted plugins' input buses"). Vocodex
/// slots use the inputs identified by their modulator and carrier selectors.
pub fn slot_ports(project: &Project, track: usize, slot: usize) -> (usize, usize) {
    let (main, key, _) = slot_input_ports(project, track, slot);
    (main, key)
}

/// The main, first key, and higher input assignments, in physical bus order. Zero is unassigned.
pub fn slot_input_ports(project: &Project, track: usize, slot: usize) -> (usize, usize, Vec<usize>) {
    let Some(s) = project.mixer.iter().find(|m| usize::from(m.index) == track).and_then(|m| m.slots.get(slot)?.as_ref()) else {
        return (0, 0, Vec::new());
    };
    if s.name.eq_ignore_ascii_case(VOCODEX_FILE_NAME) {
        let (main, key) = vocoder_ports(&s.state);
        return (main, key, Vec::new());
    }
    if s.name.eq_ignore_ascii_case(LIMITER_FILE_NAME) {
        // Native slots fall back to the last available cable when a numbered input disappeared.
        let inputs = project.mixer.iter().filter(|m| {
            m.index != 0 && usize::from(m.index) != track && m.routes.iter().any(|&dest| usize::from(dest) == track)
        }).count();
        return (0, Limiter::sidechain_input(&s.state).min(inputs), Vec::new());
    }
    if s.name == crate::container::CONTAINER
        && crate::container::version(&s.state).is_some_and(|version| version >= crate::container::AUX_INPUTS)
        && let Ok(track) = u16::try_from(track)
        && let Some((_, wiring)) = crate::container::decode_routed(&s.state)
        && !wiring.slot_inputs.is_empty()
    {
        let inputs = crate::edit::mixer::inputs_in(project, track);
        let port = |bus| {
            let id = *wiring.slot_inputs.get(&bus)?;
            let from = project.mixer.iter().find(|m| m.id.0 == id)?.index;
            if !valid_output(project, from, track) {
                return None;
            }
            inputs.binary_search(&from).ok().map(|i| i + 1)
        };
        let mut aux = Vec::new();
        for bus in wiring.connected_inputs().filter(|&n| n > 0) {
            if let Some(port) = port(bus + 1) {
                aux.resize(aux.len().max(usize::from(bus)), 0);
                aux[usize::from(bus) - 1] = port;
            }
        }
        return (port(0).unwrap_or(0), port(1).unwrap_or(0), aux);
    }
    if s.name != WRAPPER {
        return (0, 0, Vec::new());
    }
    let mut ports = wrapper::input_ports(&s.state).into_iter().map(|port| port.max(0) as usize);
    (ports.next().unwrap_or(0), ports.next().unwrap_or(0), ports.take(os_engine::MAX_HOSTED_AUX_INPUTS - 1).collect())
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
        if crate::container::is_container_channel(ch) {
            let state = ch.plugin_state.as_deref().unwrap_or_default();
            if crate::container::version(state).is_some_and(|v| v >= crate::container::CHANNEL_OUTPUTS)
                && let Some((_, wiring)) = crate::container::decode_routed(state)
            {
                let mut tracks = vec![None; wiring.output_buses()];
                let last = crate::edit::mixer::max_insert(project);
                for bus in wiring.connected_outputs() {
                    if let Some(id) = wiring.channel_outputs.get(&bus)
                        && let Some(dest) = project.mixer.iter().find(|m| m.id.0 == *id && m.index <= last)
                    {
                        tracks[usize::from(bus)] = Some(usize::from(dest.index));
                    }
                }
                e.set_channel_output_tracks(c, tracks);
            }
            continue;
        }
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
        let limiter = current.name.eq_ignore_ascii_case(LIMITER_FILE_NAME);
        let expected = if limiter {
            LEMON_LIMITER
        } else if current.name.eq_ignore_ascii_case(VOCODEX_FILE_NAME) {
            crate::plugins::LEMON_VOCODER
        } else {
            return;
        };
        let Some(desc) = ses.plugins.descriptor(key).filter(crate::project_plugins::is_builtin) else { return };
        if desc.name != expected {
            return;
        }
        let Some(blob) = ses.plugins.state(key) else { return };
        let Some(now) = crate::plugins::fl_from_recreation_state(expected, &blob) else { return };
        let same = if limiter {
            Limiter::sidechain_input(&current.state) == Limiter::sidechain_input(&now)
        } else {
            if let Some(contour) = lemon_small_fx::vocoder::contour_from_plugin_state(&blob) {
                if contour.packed() == 0 {
                    ses.vocoder_contour.remove(&current.id.0);
                } else {
                    ses.vocoder_contour.insert(current.id.0, contour.packed());
                }
            }
            vocoder_ports(&current.state) == vocoder_ports(&now)
        };
        if same {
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
        let (main, key, aux) = slot_input_ports(project, t, s);
        e.set_effect_ports(t, s, main, key);
        e.set_effect_aux_inputs(t, s, &aux);
        for (bus, destination) in slot_output_routes(project, t, s) {
            e.set_effect_output_bus(t, s, bus, Some(destination));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "stock-vocoder")]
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

    #[cfg(feature = "stock-vocoder")]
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
        tone_amplitudes(out[17640..35280].iter().step_by(2))
    }

    fn tone_amplitudes<'a>(range: impl ExactSizeIterator<Item = &'a f32> + Clone) -> [f64; 3] {
        TONES.map(|hz| {
            let (real, imag) = range.clone().enumerate().fold((0.0, 0.0), |(real, imag), (i, &value)| {
                let (sin, cos) = (std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin_cos();
                (real + f64::from(value) * cos, imag + f64::from(value) * sin)
            });
            real.hypot(imag) * 2.0 / range.len() as f64
        })
    }

    #[test]
    #[cfg(feature = "stock-limiter")]
    fn an_imported_limiter_ducks_to_the_saved_source_and_keeps_ratio_automation() {
        use crate::{project_io, project_plugins, session::Session, settings_file::SettingsStore, transport::Transport};
        use crate::control::{By, Command, apply_in, command::ControlIn, host::host_commands, run_in};
        use os_engine::effects::dynamics::{COMP_RATIO, COMP_REL, COMP_THRES, LIM_ATT};
        use lemon_limiter::params::{self as limiter, SIDECHAIN_BYTE};
        use os_model::target;

        let (dir, mut project) = input_wavs("imported-limiter");
        project.mixer.push(os_model::MixerTrack::new(4));
        project.mixer[4].routes.clear();
        let source = dir.join("Kick.wav");
        let wave: Vec<_> = (0..RATE).flat_map(|n| {
            let v = if n < RATE / 2 { (n as f32 * 0.15).sin() * 0.9 } else { 0.0 };
            [v, v]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&source).unwrap(), RATE, &wave).unwrap();
        project.channels[1].sample_path = Some(source.to_string_lossy().into_owned());
        let silence = dir.join("Silence.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&silence).unwrap(), RATE, &vec![0.0; wave.len()]).unwrap();
        project.channels[2].sample_path = Some(silence.to_string_lossy().into_owned());
        let mut input_state = limiter::default_state();
        for (param, value) in [(COMP_THRES, 170), (COMP_RATIO, 1000), (COMP_REL, 2500), (LIM_ATT, 0)] {
            limiter::set_field(&mut input_state, param + 1, value);
        }
        input_state[SIDECHAIN_BYTE] = 1;
        input_state[160] = 73;
        project.mixer[1].slots[0] = Some(SlotPlugin { id: Id::NONE, name: "Fruity Limiter".into(), state: input_state.clone() });
        let make_session = |project| {
            let mut s = Session::new(project, Transport::new(None), SettingsStore::memory());
            s.plugins = crate::plugins::Plugins::builtins();
            s.plugins.set_rate(RATE);
            s
        };
        let render = |s: &Session| {
            let mut e = Engine::new(&s.project, &mut SampleLibrary::new(None), RATE, PlayMode::Pattern(1));
            attach_effects(&mut e, &s.project, s.plugins.effects());
            e.render_all(512)
        };
        let rms = |out: &[f32], from: usize, to: usize| {
            (out[from * 2..to * 2].chunks_exact(2).map(|f| f[0] * f[0]).sum::<f32>() / (to - from) as f32).sqrt()
        };
        let reference = render(&Session::new(project.clone(), Transport::new(None), SettingsStore::memory()));
        let mut s = make_session(project);
        crate::control::settle_in(&mut s);
        project_plugins::sync_effects(&mut s);
        assert_eq!(s.plugins.descriptor(crate::plugins::fx_key(1, 0)).unwrap().name, "Lemon Limiter");
        let before = render(&s);
        let levels = |out: &[f32]| (rms(out, 4000, 8000), rms(out, 27000, 35000));
        let (ref_ducked, ref_open) = levels(&reference);
        assert!(ref_open > 2.0 * ref_ducked, "native {:.6} ducked, {:.6} open", ref_ducked, ref_open);
        let (ducked, open) = levels(&before);
        assert!((ducked - ref_ducked).abs() < 1e-4 && (open - ref_open).abs() < 1e-4,
            "hosted {:?}, native {:?}", (ducked, open), (ref_ducked, ref_open));
        let mut another_input = input_state.clone();
        another_input[SIDECHAIN_BYTE] = 2;
        let owner = s.project.mixer[1].slots[0].as_ref().unwrap().id.0;
        apply_in(&mut s, &By::User, None, vec![Command::SetPluginState { owner, state: limiter::plugin_state_from_fl(&another_input) }]).unwrap();
        host_commands(&mut s);
        assert_eq!(slot_ports(&s.project, 1, 0), (0, 2));
        assert!(levels(&render(&s)).0 > 2.0 * ducked);
        crate::history::undo_in(&mut s).unwrap();
        host_commands(&mut s);
        assert_eq!(slot_ports(&s.project, 1, 0), (0, 1));
        assert!((levels(&render(&s)).0 - ducked).abs() < 1e-4);

        let ratio = target::slot_param(1, 0, COMP_RATIO as u16);
        let pattern = s.project.patterns[0].id.0;
        run_in(&mut s, vec![Command::SetControls { pattern, controls: vec![ControlIn {
            position: 48, kind: Some(ratio), value: target::plugin_point_value(-1000.0, 1000.0, 0.5), channel: None, param: None, id: None,
        }] }]).unwrap();
        let file = dir.join("Ducking.lemon");
        let (saved, message) = project_io::save(&mut s, &file);
        assert!(saved.is_ok(), "{message}");
        let mut reopened = make_session(Project::default());
        project_io::open_headless(&mut reopened, &file).unwrap();
        let slot = reopened.project.mixer[1].slots[0].as_ref().unwrap();
        assert_eq!(slot.name, "Fruity Limiter");
        assert_eq!(slot.state, input_state);
        assert_eq!(reopened.project.patterns[0].controls[0].kind, ratio);
        project_plugins::sync_effects(&mut reopened);
        let automated = render(&reopened);
        assert!((rms(&automated, 4000, 8000) - ducked).abs() < 1e-4);
        let while_kick_is_playing = rms(&automated, 14000, 18000);
        assert!(while_kick_is_playing > 2.0 * ducked && while_kick_is_playing > open * 0.95,
            "ratio automation should stop the ducking while the sidechain is still loud: {while_kick_is_playing}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "requires the installed aux-only CLAP fixture"]
    fn an_installed_aux_only_effect_routes_both_inputs_after_reopen() {
        use crate::control::{Command, run_in, settle_in};
        use crate::plugins::{Available, fx_key};
        use crate::{project_io, project_plugins, session::Session, settings_file::SettingsStore, transport::{Export, Transport}};
        use std::time::{Duration, Instant};

        let path = std::env::var_os("OS_CLAP_AUX_ONLY_FIXTURE").expect("set OS_CLAP_AUX_ONLY_FIXTURE to Aux Only Fixture.clap");
        let library = crate::plugins::load_file(std::path::Path::new(&path), os_host::Format::Clap).unwrap();
        let desc = library.plugins().iter().find(|d| d.id == "org.lemonstudio.test.aux-only").unwrap().clone();
        let session = |project| {
            let mut ses = Session::new(project, Transport::new(None), SettingsStore::memory());
            ses.plugins.effects.push(Available { lib: library.clone(), desc: desc.clone() });
            ses.plugins.set_rate(RATE);
            ses
        };
        let (dir, mut project) = input_wavs("installed-aux-only");
        let state = wrapper::encode(None, &project_plugins::plugin_ref(&desc, Vec::new()));
        project.mixer[1].slots[0] = Some(SlotPlugin { id: Id::NONE, name: WRAPPER.into(), state });
        let mut ses = session(project);
        settle_in(&mut ses);
        project_plugins::sync_wrapped(&mut ses);
        let track = ses.project.mixer[1].id.0;
        assert!(!project_plugins::slot_has_main_input(&ses.project, &ses.plugins, 1, 0));
        assert!(run_in(&mut ses, vec![Command::SetSlotMainInput { track, slot: 0, port: 1 }]).is_err());
        run_in(&mut ses, vec![
            Command::SetSlot { track, slot: 0, enabled: None, mix: None, name: None, color: None, sidechain: Some(1), auto_bypass: None, threaded: None },
            Command::SetSlotAuxInput { track, slot: 0, bus: 2, port: 2 },
        ]).unwrap();

        let file = dir.join("Inputs.lemon");
        let (result, message) = project_io::save(&mut ses, &file);
        assert!(result.is_ok(), "{message}");
        let mut opened = session(Project::default());
        project_io::open_headless(&mut opened, &file).unwrap();
        project_plugins::sync_wrapped(&mut opened);
        assert_eq!(opened.plugins.descriptor(fx_key(1, 0)).unwrap().id, desc.id);
        assert_eq!(slot_input_ports(&opened.project, 1, 0), (0, 1, vec![2]));

        let output = dir.join("Rendered.wav");
        opened.plugins.set_offline(true);
        let project = crate::edit::rack::play_project_in(&opened);
        opened.transport.export(&project, PlayMode::Pattern(1), RATE, crate::export::Job::wav(&output));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Export::Done(result) = opened.transport.export_status() {
                result.unwrap();
                break;
            }
            assert!(Instant::now() < deadline, "aux-only export did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
        opened.plugins.set_offline(false);
        let audio = os_engine::sample::load(&output).unwrap();
        let [own, source, room] = tone_amplitudes(audio.left[8820..17640].iter());
        assert!(own < 0.001 && source > 0.05 && (source / room - 2.0).abs() < 0.02,
            "the two aux signals mix 2:1, with the main signal absent: {own} / {source} / {room}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "requires the installed multi-bus CLAP fixture"]
    fn an_installed_effect_routes_higher_input_buses_through_save_and_reopen() {
        let path = std::env::var_os("OS_CLAP_AUX_INPUT_FIXTURE").expect("set OS_CLAP_AUX_INPUT_FIXTURE to the installed Multi Input Fixture.clap");
        use crate::control::{Command, run_in, settle_in, take_back_in};
        use crate::plugins::{Available, fx_key};
        let library = crate::plugins::load_file(std::path::Path::new(&path), os_host::Format::Clap).unwrap();
        let desc = library.plugins().iter().find(|d| d.is_effect()).unwrap().clone();
        let session = |p| {
            let mut ses = crate::session::Session::new(p, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            ses.plugins.effects.push(Available { lib: library.clone(), desc: desc.clone() });
            ses.plugins.set_rate(RATE);
            ses
        };
        let (dir, mut project) = input_wavs("installed-aux-inputs");
        project.mixer.extend([os_model::MixerTrack::new(4), os_model::MixerTrack::new(5)]);
        for track in &mut project.mixer[4..] {
            track.routes.clear();
        }
        project.mixer[1].routes.push(4);
        project.mixer[1].send_levels.push((4, 0.0));
        const EXTRA_RECORD: u32 = 128;
        let opaque = vec![9, 32, 77, 121];
        let previous = vec![1, 3, 5, 7];
        let base = wrapper::encode(None, &crate::project_plugins::plugin_ref(&desc, previous.clone()));
        let mut records = wrapper::Records::parse(&base).unwrap();
        records.set(EXTRA_RECORD, opaque.clone());
        let state = wrapper::set_input_port(&records.to_bytes(), 1, 1).unwrap();
        project.mixer[1].slots[0] = Some(SlotPlugin { id: Id::NONE, name: WRAPPER.into(), state });
        let mut saved = session(project);
        settle_in(&mut saved);
        let track = saved.project.mixer[1].id.0;
        crate::project_plugins::sync_wrapped(&mut saved);
        assert_eq!(saved.plugins.descriptor(fx_key(1, 0)).unwrap().name, desc.name);
        assert!(saved.plugins.state(fx_key(1, 0)).is_none(), "this fixture does not expose current state");
        let choose = |bus, port| Command::SetSlotAuxInput { track, slot: 0, bus, port };
        assert!(run_in(&mut saved, vec![choose(2, 2)]).is_err(), "the middle input is disabled");
        assert!(run_in(&mut saved, vec![choose(3, 3)]).is_err(), "the cable does not exist");
        let (_, undo) = run_in(&mut saved, vec![choose(3, 2)]).unwrap();
        assert_eq!(slot_input_ports(&saved.project, 1, 0), (0, 1, vec![0, 2]));
        let redo = take_back_in(&mut saved, undo);
        assert_eq!(slot_input_ports(&saved.project, 1, 0), (0, 1, Vec::new()));
        take_back_in(&mut saved, redo);
        let destination = saved.project.mixer[4].id.0;
        run_in(&mut saved, vec![Command::SetSlotOutput { track, slot: 0, bus: 0, destination: Some(destination) }]).unwrap();

        let render = |ses: &crate::session::Session| {
            let mut engine = Engine::new(&ses.project, &mut SampleLibrary::new(None), RATE, PlayMode::Pattern(1));
            attach_effects(&mut engine, &ses.project, ses.plugins.effects());
            engine
        };
        let [own, key, room] = amplitudes(render(&saved));
        assert!(own > 0.05 && key > 0.02 && room > 1.7 * key, "own {own}, key {key}, room {room}");
        let before_save = saved.project.mixer[1].slots[0].as_ref().unwrap().state.clone();
        let file = dir.join("Inputs.lemon");
        let (result, message) = crate::project_io::save(&mut saved, &file);
        assert!(result.is_ok(), "{message}");
        assert!(message.contains(&format!("Kept previous settings for {}", desc.name)), "{message}");
        let mut opened = session(Project::default());
        crate::project_io::open_headless(&mut opened, &file).unwrap();
        crate::project_plugins::sync_wrapped(&mut opened);
        assert_eq!(opened.plugins.descriptor(fx_key(1, 0)).unwrap().name, desc.name);
        assert_eq!(slot_input_ports(&opened.project, 1, 0), (0, 1, vec![0, 2]));
        let slot = opened.project.mixer[1].slots[0].as_ref().unwrap();
        assert_eq!(slot.state, before_save);
        assert_eq!(wrapper::decode(&slot.state).unwrap().state, previous);
        assert_eq!(wrapper::Records::parse(&slot.state).unwrap().get(EXTRA_RECORD), Some(opaque.as_slice()));
        let after = amplitudes(render(&opened));
        assert!(after.iter().zip([own, key, room]).all(|(a, b)| (a - b).abs() < 1e-5));
        let mut stems = render(&opened);
        stems.set_track_capture(true);
        stems.render_ticks(20, &mut Vec::new());
        let outs = stems.take_track_audio();
        assert!(outs[4].chunks_exact(2).any(|f| f[0] > 0.05 && f[1] < -0.05), "extra output survives alongside both inputs");
        run_in(&mut opened, vec![choose(3, 0)]).unwrap();
        let [_, still_key, no_room] = amplitudes(render(&opened));
        assert!((still_key - key).abs() < 1e-5 && no_room < 1e-4);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(feature = "stock-vocoder")]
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
    #[cfg(feature = "stock-vocoder")]
    fn wrapped_vocoder_main_and_sidechain_choices_survive_save_and_reopen() {
        use crate::control::{By, Command, apply_in, host::host_commands, run_in, settle_in};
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
        let owner = s.project.mixer[1].slots[0].as_ref().unwrap().id.0;
        let before = s.plugins.state(key).unwrap();
        let blob = crate::plugins::recreation_state_from_fl(LEMON_VOCODER, &vocoder_state(0, 1)).unwrap();
        apply_in(&mut s, &By::User, None, vec![Command::SetPluginState { owner, state: blob }]).unwrap();
        host_commands(&mut s);
        let edited = s.plugins.state(key).unwrap();
        assert_ne!(edited, before);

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
        assert!(!message.contains("Kept previous settings"), "{message}");
        let mut reopened = new_session(Project::default());
        project_io::open_headless(&mut reopened, &path).unwrap();
        project_plugins::sync_wrapped(&mut reopened);
        assert_eq!(slot_ports(&reopened.project, 1, 0), (1, 2));
        assert_eq!(reopened.plugins.descriptor(key).unwrap().name, LEMON_VOCODER);
        assert_eq!(reopened.plugins.state(key).as_deref(), Some(edited.as_slice()));
        let mut engine = Engine::new(&reopened.project, &mut SampleLibrary::new(None), RATE, PlayMode::Pattern(1));
        attach_effects(&mut engine, &reopened.project, reopened.plugins.effects());
        let [own, voice, carrier] = amplitudes(engine);
        assert!(own < 1e-4 && carrier > 0.02 && voice > 2.0 * carrier, "own {own}, voice {voice}, carrier {carrier}");
        crate::history::undo_in(&mut s).unwrap();
        host_commands(&mut s);
        assert_eq!(s.plugins.state(key).as_deref(), Some(before.as_slice()));
        let undo_path = dir.join("Undone.lemon");
        let (saved, message) = project_io::save(&mut s, &undo_path);
        assert!(saved.is_ok(), "{message}");
        let (_, undo_project, _) = project_io::read(&undo_path).unwrap();
        let restored = project_plugins::wrapped_slot(undo_project.mixer[1].slots[0].as_ref().unwrap()).unwrap();
        assert_eq!(restored.state, before);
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

    #[cfg(feature = "stock-stereo-shaper")]
    #[test]
    fn saving_immediately_commits_the_mixers_latest_parameter_edit() {
        use crate::control::{host::host_commands, take_back_in};
        let session = |p| {
            let mut session = Session::new(p, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
            session.plugins.effects = crate::plugins::builtin_effects();
            session.plugins.set_rate(48_000);
            session
        };
        let mut s = session(crate::projects::test_project());
        settle_in(&mut s);
        let track = s.project.mixer[1].id.0;
        let (added, _) = run_in(&mut s, vec![Command::AddEffect { track, slot: Some(0), plugin: "Lemon Stereo Shaper".into() }]).unwrap();
        let owner = added[0]["slot"].as_u64().unwrap() as u32;
        host_commands(&mut s);
        let key = fx_key(1, 0);
        let read = |s: &Session| {
            let param = s.plugins.param_infos(key).into_iter().find(|p| p.name == "Left").expect("hosted Stereo Shaper Left parameter");
            (param.id, s.plugins.param_value(key, param.id).unwrap())
        };
        let (param, value) = read(&s);
        assert_eq!(value, 0.75);
        let (_, undo) = run_in(&mut s, vec![Command::SetParam { owner, param, value: 0.5, from: Some(value) }]).unwrap();
        host_commands(&mut s);
        assert_eq!(read(&s).1, 0.5);

        let dir = tempfile::tempdir().unwrap();
        let reopened = |s: &mut Session, file: &str| {
            let file = dir.path().join(file);
            let (saved, message) = crate::project_io::save(s, &file);
            assert!(saved.is_ok(), "{message}");
            let mut fresh = session(Project::default());
            crate::project_io::open_headless(&mut fresh, &file).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !fresh.plugins.hosted.contains_key(&key) && std::time::Instant::now() < deadline {
                crate::project_io::host_tick(&mut fresh);
                std::thread::yield_now();
            }
            read(&fresh).1
        };
        assert_eq!(reopened(&mut s, "Edited.lemon"), 0.5, "save requires no audio or idle delay");
        take_back_in(&mut s, undo);
        host_commands(&mut s);
        assert_eq!(reopened(&mut s, "Undone.lemon"), 0.75);
    }
    struct AuxEffect(Descriptor, Option<Vec<u8>>);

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
        fn save_state(&self) -> Option<Vec<u8>> { self.1.clone() }
        fn load_state(&mut self, _: &[u8]) -> bool { false }
        fn extra_output_names(&self) -> Vec<String> { vec!["First".into(), "Second".into()] }
    }

    #[test]
    fn unavailable_state_keeps_the_wrapper_and_a_valid_empty_state_replaces_it() {
        use crate::project_plugins::{plugin_ref, store_hosted_for_save};

        let original = Descriptor {
            format: Format::Vst3, id: "00112233445566778899AABBCCDDEEFF".into(), name: "Aux Effect".into(), vendor: String::new(),
            version: String::new(), kind: Kind::Effect, features: Vec::new(), path: "Original.vst3".into(),
        };
        let mut current = original.clone();
        current.format = Format::Clap;
        current.path = "Current.clap".into();
        let mut project = crate::projects::test_project();
        let previous = wrapper::encode(None, &plugin_ref(&original, vec![8, 13, 21]));
        let mut saved = wrapper::Records::parse(&previous).unwrap();
        saved.set(127, vec![6, 11, 4]);
        let previous = saved.to_bytes();
        project.channels[0].kind = os_model::ChannelKind::Plugin;
        project.channels[0].plugin = Some(WRAPPER.into());
        project.channels[0].plugin_state = Some(previous.clone());
        project.mixer[1].slots[0] = Some(SlotPlugin { id: Id::NONE, name: WRAPPER.into(), state: previous.clone() });
        let mut plugins = crate::plugins::Plugins::builtins();
        for key in [0, fx_key(1, 0)] {
            plugins.hosted.insert(key, Hosted::new(Arc::new(Mutex::new(AuxEffect(current.clone(), None)))));
        }
        let mut programs = crate::vst2_programs::Programs::default();
        assert_eq!(store_hosted_for_save(&mut project, &plugins, &mut programs).as_deref(), Some("Aux Effect"));
        assert_eq!(project.channels[0].plugin_state.as_deref(), Some(previous.as_slice()));
        assert_eq!(project.mixer[1].slots[0].as_ref().unwrap().state, previous);

        for key in [0, fx_key(1, 0)] {
            plugins.hosted.insert(key, Hosted::new(Arc::new(Mutex::new(AuxEffect(current.clone(), Some(Vec::new()))))));
        }
        assert_eq!(store_hosted_for_save(&mut project, &plugins, &mut programs), None);
        for raw in [project.channels[0].plugin_state.as_deref().unwrap(), &project.mixer[1].slots[0].as_ref().unwrap().state] {
            let file = wrapper::decode(raw).unwrap();
            assert_eq!(file.format, "clap");
            assert!(file.state.is_empty());
            assert_eq!(wrapper::Records::parse(raw).unwrap().get(127), Some(&[6, 11, 4][..]));
        }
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
        }, None)))));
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
