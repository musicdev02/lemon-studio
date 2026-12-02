// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Song context for playlist renders. A zero-send sidechain or a dedicated controller bus can still process audio
//! while its normal signal stays out of the master mix. A dedicated donor's direct master send can be cut in the
//! render snapshot. Other audible paths need finer isolation when their clips share a channel or insert.

use std::collections::BTreeSet;

use os_model::{target, ChannelKind, Clip, ClipSource, Project};

pub(super) fn isolate(project: &mut Project, selected: impl Fn(&Clip) -> bool) {
    let Some(arrangement) = project.arrangement() else { return };
    let clips: Vec<Clip> = arrangement.clips.iter().copied().filter(|clip| {
        !clip.muted && arrangement.tracks.get(usize::from(clip.track)).is_none_or(|t| t.enabled)
    }).collect();
    let (opened, rerouted) = routing_targets(project);
    let controllers = controller_tracks(project);
    let (main, keys) = effect_inputs(project);
    suppress_direct_donors(project, clips.iter().filter(|c| selected(c)), &opened, &rerouted, &controllers, &keys);

    let (audible, auxiliary) = routing_context(project, &opened, &controllers, &main, &keys);
    let keep = clips.into_iter().filter(|c| {
        selected(c)
            || matches!(c.source, ClipSource::Channel(ch) if project.automation(ch).is_some())
            || clip_tracks(project, c, &rerouted).is_some_and(|tracks| {
                tracks.iter().all(|&t| !audible[t]) && tracks.iter().any(|&t| auxiliary[t])
            })
    }).collect();
    if let Some(arrangement) = project.arrangement_mut() {
        arrangement.clips = keep;
    }
}

fn routing_targets(project: &Project) -> (BTreeSet<(u16, u16)>, BTreeSet<u16>) {
    use target::Target::{ChannelMixerTrack, MixerSend};
    let mut opened = BTreeSet::new();
    let mut rerouted = BTreeSet::new();
    for address in project.patterns.iter().flat_map(|p| p.controls.iter().map(|p| p.kind))
        .chain(project.automations.iter().flat_map(|a| a.targets.iter().copied()))
        .chain(project.init_controls.iter().map(|c| c.target))
        .chain(project.controller_links.iter().map(|c| c.target()))
    {
        match target::decode(address) {
            MixerSend(track, destination) => { opened.insert((track, destination)); }
            ChannelMixerTrack(channel) => { rerouted.insert(channel); }
            _ => {}
        }
    }
    (opened, rerouted)
}

fn controller_tracks(project: &Project) -> BTreeSet<usize> {
    project.controller_links.iter().filter_map(|link| {
        let (track, _) = link.source_slot()?;
        (!matches!(target::decode(link.target()), target::Target::Other(_))).then_some(usize::from(track))
    }).collect()
}

/// The sources of saved audio and key inputs, in the engine's mixer-input order. A native Limiter or Vocodex
/// uses the final cable when its index is beyond the list. Hosted wrapper ports have no fallback.
fn effect_inputs(project: &Project) -> (Vec<BTreeSet<usize>>, Vec<BTreeSet<usize>>) {
    let mut main_inputs = vec![BTreeSet::new(); project.mixer.len().max(1)];
    let mut key_inputs = main_inputs.clone();
    for (t, track) in project.mixer.iter().enumerate().filter(|(_, t)| t.slots.iter().any(Option::is_some)) {
        let incoming: Vec<usize> = project.mixer.iter().enumerate().skip(1).filter_map(|(i, source)| {
            (i != t && source.routes.contains(&(t as u16))).then_some(i)
        }).collect();
        for (slot, effect) in track.slots.iter().enumerate().filter_map(|(i, s)| Some((i, s.as_ref()?))) {
            let (main, key, aux) = crate::effect_ports::slot_input_ports(project, t, slot);
            let limiter = effect.name == "Fruity Limiter";
            let vocoder = effect.name.eq_ignore_ascii_case(crate::effect_ports::VOCODEX_FILE_NAME);
            let key = if limiter {
                os_engine::effects::limiter::Limiter::from_state(&effect.state, 44_100)
                    .map_or(0, |limiter| os_engine::effects::Effect::key_input(&limiter))
            } else {
                key
            };
            let input = |port: usize| {
                let index = port.checked_sub(1)?;
                incoming.get(index).or_else(|| incoming.last().filter(|_| limiter || vocoder)).copied()
            };
            main_inputs[t].extend(input(main));
            // Higher auxiliary buses can contribute audio in their own right. Keep unselected donor clips out of
            // a stem when an assigned cable can send them directly into the effect.
            main_inputs[t].extend(aux.into_iter().filter_map(input).filter(|&source| {
                crate::effect_ports::valid_output(project, project.mixer[source].index, track.index)
            }));
            if let Some(source) = input(key) {
                // Vocodex can mix the carrier or modulator directly into its output, including from a zero-level send.
                let wrapped_vocoder = crate::project_plugins::wrapped_slot(effect)
                    .is_some_and(|plugin| plugin.name == crate::plugins::LEMON_VOCODER);
                if vocoder || wrapped_vocoder {
                    main_inputs[t].insert(source);
                } else {
                    key_inputs[t].insert(source);
                }
            }
        }
    }
    (main_inputs, key_inputs)
}

fn extra_output(track: &os_model::MixerTrack) -> bool {
    // Native Stereo Shaper's difference output follows a cable independently of its ordinary send level.
    track.slots.iter().flatten().any(|slot| slot.name == "Fruity Stereo Shaper")
}

fn effect_output_to(project: &Project, track: &os_model::MixerTrack, index: usize, dest: u16) -> bool {
    !project.effect_outputs.is_empty() && track.slots.iter().enumerate().any(|(slot, _)| {
        crate::effect_ports::slot_output_routes(project, index, slot).any(|(_, track)| track == usize::from(dest))
    })
}

fn passes(project: &Project, track: &os_model::MixerTrack, index: usize, destination: u16, opened: &BTreeSet<(u16, u16)>) -> bool {
    opened.contains(&(index as u16, destination))
        || track.send_levels.iter().find(|(dest, _)| *dest == destination).is_none_or(|(_, level)| *level != 0.0)
        || effect_output_to(project, track, index, destination)
}

/// Cut only a dedicated donor's ordinary direct master send in the snapshot. No selected source or send may reach
/// that insert, and every other output must already be sidechain-only. Keep the master cable for its numbered inputs.
fn suppress_direct_donors<'a>(
    project: &mut Project,
    selected: impl IntoIterator<Item = &'a Clip>,
    opened: &BTreeSet<(u16, u16)>,
    rerouted: &BTreeSet<u16>,
    controllers: &BTreeSet<usize>,
    keys: &[BTreeSet<usize>],
) {
    let mut protected = BTreeSet::new();
    for clip in selected {
        let Some(tracks) = clip_tracks(project, clip, rerouted) else { return };
        protected.extend(tracks);
    }
    if protected.is_empty() {
        return;
    }
    let mut pending: Vec<usize> = protected.iter().copied().collect();
    while let Some(index) = pending.pop() {
        // Master has no mixer outputs.
        if index == 0 {
            continue;
        }
        for &next in &project.mixer[index].routes {
            let next = usize::from(next);
            if next < project.mixer.len() && protected.insert(next) {
                pending.push(next);
            }
        }
    }
    let donors: Vec<usize> = project.mixer.iter().enumerate().skip(1).filter_map(|(index, track)| {
        if protected.contains(&index) || !track.routes.contains(&0) || extra_output(track)
            || effect_output_to(project, track, index, 0)
            || opened.contains(&(index as u16, 0))
            || track.routes.iter().any(|&d| d != 0 && passes(project, track, index, d, opened))
        {
            return None;
        }
        let key = protected.iter().any(|&t| t != 0 && keys[t].contains(&index));
        (key || controllers.contains(&index)).then_some(index)
    }).collect();
    for index in donors {
        let levels = &mut project.mixer[index].send_levels;
        if let Some((_, level)) = levels.iter_mut().find(|(destination, _)| *destination == 0) {
            *level = 0.0;
        } else {
            levels.push((0, 0.0));
        }
    }
}

/// Potentially audible paths take account of send automation and controllers that can open a zero-level send.
fn routing_context(
    project: &Project,
    opened: &BTreeSet<(u16, u16)>,
    controllers: &BTreeSet<usize>,
    main: &[BTreeSet<usize>],
    keys: &[BTreeSet<usize>],
) -> (Vec<bool>, Vec<bool>) {
    let n = project.mixer.len().max(1);
    let mut audible = vec![false; n];
    audible[0] = true;
    loop {
        let mut changed = false;
        for (i, track) in project.mixer.iter().enumerate().skip(1) {
            if audible[i] {
                continue;
            }
            let extra = extra_output(track);
            if track.routes.iter().any(|&d| audible.get(usize::from(d)) == Some(&true)
                && (extra || main[usize::from(d)].contains(&i) || passes(project, track, i, d, opened)))
            {
                audible[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut auxiliary = vec![false; n];
    for &track in controllers {
        if let Some(flag) = auxiliary.get_mut(track) {
            *flag = !audible[track];
        }
    }
    // A silent track sending to a master-bound effect bus is a potential key. Follow incoming routes into those
    // key and controller buses too. Keeping the original routes preserves the plugins' numbered inputs.
    loop {
        let mut changed = false;
        for (i, track) in project.mixer.iter().enumerate().skip(1) {
            if audible[i] || auxiliary[i] {
                continue;
            }
            let extra = extra_output(track);
            if track.routes.iter().any(|&d| {
                let k = usize::from(d);
                (auxiliary.get(k) == Some(&true) && (extra || main[k].contains(&i) || passes(project, track, i, d, opened)))
                    || ((audible.get(k) == Some(&true) || auxiliary.get(k) == Some(&true)) && keys[k].contains(&i))
            }) {
                auxiliary[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (audible, auxiliary)
}

/// Every mixer output a clip can play. A pattern may mix several sources, layers expand to their children and
/// wrapped instruments can play extra buses. The dynamic destinations stay out of the isolation proof.
fn clip_tracks(project: &Project, clip: &Clip, rerouted: &BTreeSet<u16>) -> Option<BTreeSet<usize>> {
    let n = project.mixer.len().max(1);
    let mut channels: Vec<u16> = match clip.source {
        ClipSource::Pattern(n) => project.pattern(n).map_or_else(Vec::new, |p| p.notes.iter().map(|note| note.channel).collect()),
        ClipSource::Channel(ch) => vec![ch],
    };
    let mut seen = BTreeSet::new();
    let mut tracks = BTreeSet::new();
    while let Some(index) = channels.pop() {
        if !seen.insert(index) {
            continue;
        }
        let channel = project.channel(index)?;
        if channel.kind == ChannelKind::Layer {
            channels.extend(&channel.layer_children);
            continue;
        }
        if channel.kind == ChannelKind::Automation {
            continue;
        }
        if rerouted.contains(&index) || crate::drums::is_fpc(channel)
            || crate::soundfont::is_soundfont(channel)
            || channel.plugin.as_deref() == Some(crate::lemon_midi_out::LEMON_MIDI_OUT)
        {
            return None;
        }
        let track = usize::from(channel.mixer_track).min(n - 1);
        let outputs = crate::effect_ports::channel_outputs(channel);
        tracks.insert(track);
        tracks.extend(outputs.into_iter().filter_map(|offset| {
            (offset != 0 && offset < n - track).then(|| track + offset)
        }));
    }
    Some(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use os_model::{Arrangement, ControlPoint, Id, MixerTrack, Pattern, SlotPlugin};

    fn keyed_project() -> Project {
        let tracks = (0..3).map(MixerTrack::new).collect();
        let mut project = Project { mixer: tracks, ..Default::default() };
        let wrapped = os_flp::wrapper::encode(None, &os_model::PluginRef::default());
        let state = os_flp::wrapper::set_input_port(&wrapped, 1, 1).unwrap();
        project.mixer[1].slots[0] = Some(SlotPlugin { id: Id::NONE, name: os_flp::wrapper::WRAPPER.into(), state });
        project.mixer[2].routes = vec![1];
        project.mixer[2].send_levels = vec![(1, 0.0)];
        let mut channel = crate::edit::playlist::audio_clip_channel();
        channel.mixer_track = 2;
        project.channels = vec![channel];
        let clip = Clip::new(0, 96, 1, ClipSource::Channel(0));
        project.arrangements = vec![Arrangement { clips: vec![clip], ..Default::default() }];

        project
    }

    #[test]
    fn a_hosted_auxiliary_output_keeps_its_sources_out_of_other_stems() {
        let mut project = keyed_project();
        project.mixer[1].id = Id(11);
        project.mixer[2].slots[0] = Some(SlotPlugin { id: Id(12), name: "Test effect".into(), state: Vec::new() });
        let mut disconnected = project.clone();
        project.effect_outputs.push(os_model::EffectOutput { slot_id: 12, bus: 1, destination_id: 11 });
        isolate(&mut project, |_| false);
        assert!(project.arrangement().unwrap().clips.is_empty());

        isolate(&mut disconnected, |_| false);
        assert_eq!(disconnected.arrangement().unwrap().clips.len(), 1);
    }

    #[test]
    fn a_send_that_can_be_opened_keeps_its_clips_out_of_other_stems() {
        let mut project = keyed_project();
        let original = project.arrangement().unwrap().clips.clone();
        let mut bounce = project.clone();
        isolate(&mut bounce, |_| false);
        assert_eq!(bounce.arrangement().unwrap().clips, original);

        project.patterns = vec![Pattern {
            controls: vec![ControlPoint {
                kind: target::mixer(2, 64 + 1),
                id: Id::NONE,
                position: 0,
                value: 12_800,
            }],
            ..Default::default()
        }];
        isolate(&mut project, |_| false);
        assert!(project.arrangement().unwrap().clips.is_empty());
    }

    #[test]
    fn a_shared_insert_keeps_its_master_send_and_excludes_the_other_clip() {
        let mut project = keyed_project();
        project.mixer[1].routes.push(2);
        project.mixer[2].routes.push(0);
        let mut music = crate::edit::playlist::audio_clip_channel();
        music.index = 1;
        music.mixer_track = 1;
        project.channels.push(music);
        let selected = Clip::new(0, 96, 0, ClipSource::Channel(1));
        project.arrangement_mut().unwrap().clips.push(selected);

        isolate(&mut project, |clip| clip.track == 0);

        assert_eq!(project.arrangement().unwrap().clips, [selected]);
        assert_eq!(project.mixer[2].send_levels, [(1, 0.0)]);
    }

    #[test]
    fn a_vocodex_carrier_can_be_heard_from_a_zero_send() {
        let mut project = keyed_project();
        let slot = project.mixer[1].slots[0].as_mut().unwrap();
        slot.name = crate::effect_ports::VOCODEX_FILE_NAME.into();
        slot.state = os_engine::effects::vocoder::default_state();

        isolate(&mut project, |_| false);

        assert!(project.arrangement().unwrap().clips.is_empty());
    }

    #[test]
    fn native_vocodex_main_fallback_cannot_leak_an_unselected_key_into_a_stem() {
        use os_engine::effects::vocoder::{self, CAR, MOD, MOD_HP, MOD_INPUT, WET};

        let mut project = keyed_project();
        project.ppq = 96;
        project.tempo = Some(120.0);
        let key = project.mixer[1].slots[0].as_ref().unwrap();
        let state = os_flp::wrapper::set_input_port(&key.state, 1, 2).unwrap();
        project.mixer[1].slots[1] = Some(SlotPlugin { state, ..key.clone() });
        let mut state = vocoder::default_state();
        let at = vocoder::settings_at(&state).unwrap();
        for (field, value) in [(MOD_INPUT, 3i32), (MOD, 12800), (MOD_HP, 0), (CAR, 0), (WET, 0)] {
            state[at + 4 * field..at + 4 * field + 4].copy_from_slice(&value.to_le_bytes());
        }
        project.mixer[1].slots[0] = Some(SlotPlugin { id: Id::NONE, name: crate::effect_ports::VOCODEX_FILE_NAME.into(), state });
        project.mixer.push(os_model::MixerTrack { routes: vec![1], send_levels: vec![(1, 0.0)], ..MixerTrack::new(3) });
        let path = std::env::temp_dir().join(format!("lemon-vocoder-stem-{}.wav", std::process::id()));
        let mut file = std::fs::File::create(&path).unwrap();
        os_engine::wav::write_f32_stereo(&mut file, 44_100, &vec![0.3; 88_200]).unwrap();
        drop(file);
        project.channels.push(os_model::Channel { index: 1, mixer_track: 3, sample_path: Some(path.to_string_lossy().into_owned()), ..crate::edit::playlist::audio_clip_channel() });
        project.channels.push(os_model::Channel { index: 2, mixer_track: 1, ..crate::edit::playlist::audio_clip_channel() });
        let clips = &mut project.arrangement_mut().unwrap().clips;
        clips.push(Clip::new(0, 96, 2, ClipSource::Channel(1)));
        clips.push(Clip::new(0, 96, 0, ClipSource::Channel(2)));

        let render = |p: &Project| {
            let mut engine = os_engine::Engine::new(p, &mut os_engine::SampleLibrary::default(), 44_100, os_engine::PlayMode::Song);
            engine.render_all(512)
        };
        assert!(render(&project).iter().any(|s| s.abs() > 0.2), "native Vocodex plays the last cable as its main fallback");
        isolate(&mut project, |clip| clip.track == 0);
        let isolated = render(&project);
        let _ = std::fs::remove_file(path);
        assert!(isolated.iter().all(|s| s.abs() < 1e-5), "the stem played the unselected main input as a key source");
    }

    #[test]
    fn a_wrapped_lemon_vocoder_can_also_play_its_carrier() {
        let mut project = keyed_project();
        let slot = project.mixer[1].slots[0].as_mut().unwrap();
        let plugin = os_model::PluginRef { name: crate::plugins::LEMON_VOCODER.into(), ..Default::default() };
        let wrapped = os_flp::wrapper::encode(None, &plugin);
        slot.state = os_flp::wrapper::set_input_port(&wrapped, 1, 1).unwrap();

        isolate(&mut project, |_| false);

        assert!(project.arrangement().unwrap().clips.is_empty());
    }

    #[test]
    fn a_wrapped_main_input_can_play_even_when_its_send_is_zero() {
        let mut project = keyed_project();
        let slot = project.mixer[1].slots[0].as_mut().unwrap();
        slot.state = os_flp::wrapper::set_input_port(&slot.state, 0, 1).unwrap();

        isolate(&mut project, |_| false);

        assert!(project.arrangement().unwrap().clips.is_empty());
    }

    #[test]
    fn a_soundfont_may_play_on_other_inserts() {
        let mut project = keyed_project();
        let channel = &mut project.channels[0];
        channel.kind = ChannelKind::Plugin;
        channel.plugin = Some(crate::soundfont::FILE_NAME.into());

        isolate(&mut project, |_| false);

        assert!(project.arrangement().unwrap().clips.is_empty());
    }
}
