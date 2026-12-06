// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Studio's own state saved in a `.lemon` file's `LMex` chunk, where an FLP has no place for it (Lemon Studio's
//! design, spec: flp/lemon-format.md "LMex"): the icons chosen with Change icon..., the effect slots' names and colours,
//! Performance mode's settings, the mixer's Plugin delay compensation ▸ Automatic and View ▸ checks, the plugin windows'
//! Scaling ▸, the channels' Show waveform preview and MIDI channel through checks, Set keyboard focus of all plugins
//! to ▸, the playlist tracks' locks to their clips, the Receive notes from ▸ locks, and the features the project uses
//! that a version without them cannot play (`FEATURES`: a version opening a file that names one it does not know
//! says which parts it does not play). Each kind is one event; its
//! payload starts with a layout version (1), and numbers are little-endian. Save writes them all (empty ones too, so a
//! file saved again holds no stale state); an FLP target drops them with the rest of `LMex`. Open reads them back from
//! a `.lemon` file only; an FLP's icons come from its icon numbers instead.

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use std::collections::BTreeSet;

use crate::plugins::Plugins;
use crate::icon::ICONS;
use os_flp::{Event, FlpFile, Value, lemon};

/// The payload layout written (the first byte of each event). A reader ignores an event with a layout it does not know.
pub const LAYOUT: u8 = 1;

/// Icon owner kinds in [`lemon::ICONS`].
const CHANNEL: u8 = 0;
const TRACK: u8 = 1;
const SLOT: u8 = 2;

/// Performance flags in [`lemon::PERFORMANCE`].
pub const CLIP_PROGRESS: u8 = 1;
pub const TRACK_PROGRESS: u8 = 2;
pub const PLUS_SCENE: u8 = 4;
pub const VELOCITY_SUBCLIPS: u8 = 8;

/// Mixer flags in [`lemon::MIXER`].
const PDC_AUTO: u8 = 1;
pub const WAVEFORMS: u8 = 2;
pub const EXTRA_PROPS: u8 = 4;

/// Channel flags in [`lemon::CHANNEL_CHECKS`].
pub const WAVE_PREVIEW: u8 = 1;
pub const MIDI_THROUGH: u8 = 2;

/// Clip sources in [`lemon::TRACK_LOCKS`].
const PATTERN: u8 = 0;
const CLIP_CHANNEL: u8 = 1;

/// The features a project can use that a Lemon Studio without them cannot play: one is named here when it is added,
/// and [`used`] names it for a project that uses it. A build that opens a file naming one it does not know says so
/// (`unknown_features`).
const CONTROL_SURFACE: &str = "Control Surface";
const CONTROL_SURFACE_LAYOUT: &str = "Control Surface layout";
const CONTROL_SURFACE_TYPES: &str = "Control Surface control types";
const CONTROL_SURFACE_MOMENTARY: &str = "Momentary Control Surface outputs";
const CONTROL_SURFACE_AUTOMATION: &str = "Control Surface automation";
const CONTROL_SURFACE_XY: &str = "X/Y Control Surface pads";
const CONTROL_SURFACE_EXPANDED: &str = "Expanded Control Surface layouts";
const CONTAINER_AUDIO_ROUTING: &str = "Container audio routing";
const CONTAINER_AUXILIARY_AUDIO: &str = "Container auxiliary audio routes";
const CONTAINER_AUXILIARY_OUTPUTS: &str = "Container auxiliary outputs";
const CONTAINER_OUTPUT_TRACKS: &str = "Container instrument output tracks";
const CONTAINER_INPUT_PORTS: &str = "Container mixer input ports";
const CONTAINER_NOTE_INPUTS: &str = "Container note inputs";
const CONTAINER_MACROS: &str = "Container macros";
const CONTAINER_EVENT_SOURCE_PORTS: &str = "Container event source ports";
const CONTAINER_NOTE_ROUTES: &str = "Container note routing";
const PROJECT_MIDI: &str = "Project MIDI links";
const PROJECT_EXPRESSIVE_MIDI: &str = "Project expressive MIDI links";
const PROJECT_NRPN: &str = "Project NRPN links";
const AUTOMATION_TEMPO_RANGE: &str = "Automation clip Tempo ranges";
const CHANNEL_PITCH_RANGE: &str = "Channel pitch ranges";
const MIDI_OUT_CONTROLLERS: &str = "MIDI Out controller pages";
const AUTOMATION_LFO_CONTINUATION: &str = "Automation LFO continuation";
pub const FEATURES: &[&str] = &[
    CONTROL_SURFACE, CONTROL_SURFACE_LAYOUT, CONTROL_SURFACE_TYPES, CONTROL_SURFACE_MOMENTARY, CONTROL_SURFACE_EXPANDED, CONTROL_SURFACE_XY,
    CONTROL_SURFACE_AUTOMATION, CONTAINER_AUDIO_ROUTING, CONTAINER_AUXILIARY_AUDIO, CONTAINER_AUXILIARY_OUTPUTS,
    CONTAINER_NOTE_INPUTS, CONTAINER_MACROS, CONTAINER_NOTE_ROUTES, CONTAINER_OUTPUT_TRACKS, CONTAINER_INPUT_PORTS, CONTAINER_EVENT_SOURCE_PORTS,
    PROJECT_MIDI, PROJECT_EXPRESSIVE_MIDI, PROJECT_NRPN, AUTOMATION_TEMPO_RANGE, CHANNEL_PITCH_RANGE, MIDI_OUT_CONTROLLERS, AUTOMATION_LFO_CONTINUATION,
];

/// The features of [`FEATURES`] that `s` uses.
fn used(s: &crate::session::Session) -> Vec<&'static str> {
    use os_engine::effects::control_surface::{self, has_dynamic_layout};

    let surfaces = || s.project.mixer.iter().flat_map(|track| track.slots.iter().flatten()).filter(|s| s.name == control_surface::NAME);
    let mut features = Vec::new();
    if surfaces().next().is_some() {
        features.push(CONTROL_SURFACE);
    }
    if surfaces().any(|s| has_dynamic_layout(&s.state)) {
        features.push(CONTROL_SURFACE_LAYOUT);
    }
    if surfaces().any(|s| control_surface::has_typed_controls(&s.state)) {
        features.push(CONTROL_SURFACE_TYPES);
    }
    if surfaces().any(|s| control_surface::Surface::from_state(&s.state).is_some_and(|surface|
        surface.controls().iter().any(|c| c.kind == control_surface::ControlKind::Momentary)
    )) {
        features.push(CONTROL_SURFACE_MOMENTARY);
    }
    if surfaces().any(|s| control_surface::has_expanded_layout(&s.state)) {
        features.push(CONTROL_SURFACE_EXPANDED);
    }
    if surfaces().any(|s| control_surface::has_xy_layout(&s.state)) {
        features.push(CONTROL_SURFACE_XY);
    }
    let p = &s.project;
    if p.automations.iter().any(|a| a.tempo_range != os_model::TempoRange::LEGACY) {
        features.push(AUTOMATION_TEMPO_RANGE);
    }
    if uses_automation_lfo_continuation(p) {
        features.push(AUTOMATION_LFO_CONTINUATION);
    }
    if p.channels.iter().any(|c| c.misc.pitch_range != 2) {
        features.push(CHANNEL_PITCH_RANGE);
    }
    if p.channels.iter().any(|c| os_model::midi_out::is_midi_out(c) && c.midi_out_controllers.is_some()) {
        features.push(MIDI_OUT_CONTROLLERS);
    }
    let surface_target = |target| {
        if let os_model::target::Target::SlotParam(track, slot, output) = os_model::target::decode(target) {
            crate::edit::automation::surface_input(p, track, slot, usize::from(output)).is_some()
        } else {
            false
        }
    };
    let surface_midi = |link: crate::remote::Link| match link.target {
        crate::typein::Target::Param(key, index) => crate::plugins::fx_of(key)
            .is_some_and(|(track, slot)| crate::edit::automation::surface_input(p, track, slot, index).is_some()),
        _ => false,
    };
    if surfaces().next().is_some()
        && (p.automations.iter().flat_map(|a| a.targets.iter().copied())
            .chain(p.patterns.iter().flat_map(|pattern| pattern.controls.iter().map(|point| point.kind)))
            .chain(p.controller_links.iter().map(os_model::ControllerLink::target))
            .any(surface_target)
            || crate::remote::project_links(s).any(surface_midi))
    {
        features.push(CONTROL_SURFACE_AUTOMATION);
    }
    let slots = p.mixer.iter().flat_map(|track| track.slots.iter().flatten())
        .filter(|slot| slot.name == crate::container::CONTAINER).map(|slot| slot.state.as_slice());
    let channels = p.channels.iter().filter(|ch| crate::container::is_container_channel(ch))
        .filter_map(|ch| ch.plugin_state.as_deref());
    let mut container_features = [false; 9];
    for bytes in slots.chain(channels).filter(|b| crate::container::version(b).is_some_and(|v| v >= 5)) {
        if let Some((_, wiring)) = crate::container::decode_routed(bytes) {
            container_features[0] |= wiring.audio.is_some();
            container_features[1] |= wiring.notes.is_some();
            container_features[2] |= !wiring.macros.is_empty();
            container_features[3] |= !wiring.note_routes.is_empty();
            container_features[4] |= wiring.uses_auxiliary_audio();
            container_features[5] |= wiring.output_buses() > 0;
            container_features[6] |= !wiring.channel_outputs.is_empty();
            container_features[7] |= wiring.uses_input_ports();
            container_features[8] |= wiring.note_routes.iter().any(|route| route.source_port.is_some());
        }
    }
    features.extend([CONTAINER_AUDIO_ROUTING, CONTAINER_NOTE_INPUTS, CONTAINER_MACROS, CONTAINER_NOTE_ROUTES,
        CONTAINER_AUXILIARY_AUDIO, CONTAINER_AUXILIARY_OUTPUTS, CONTAINER_OUTPUT_TRACKS, CONTAINER_INPUT_PORTS,
        CONTAINER_EVENT_SOURCE_PORTS]
        .into_iter().zip(container_features).filter_map(|(name, used)| used.then_some(name)));
    if crate::remote::project_links(s).next().is_some() {
        features.push(PROJECT_MIDI);
    }
    if crate::remote::project_links(s).any(|link| link.controller.kind() != crate::remote::InputKind::Cc7) {
        features.push(PROJECT_EXPRESSIVE_MIDI);
    }
    if crate::remote::project_links(s).any(|link| matches!(link.controller, crate::remote::Controller::Nrpn(_))) {
        features.push(PROJECT_NRPN);
    }
    features
}

/// The features `file` names that this version does not know: the parts of the project it does not play.
pub fn unknown_features(file: &os_flp::FlpFile) -> Vec<String> {
    let Some(d) = lemon::data(file, lemon::FEATURES).filter(|d| d.first() == Some(&LAYOUT)) else { return Vec::new() };
    let mut r = Reader(&d[1..]);
    let mut out = Vec::new();
    for _ in 0..r.u32().unwrap_or(0) {
        let Some(len) = r.u16() else { break };
        let Some(name) = r.take(usize::from(len)) else { break };
        let name = String::from_utf8_lossy(name).into_owned();
        if !FEATURES.contains(&name.as_str()) && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// [`lemon::FEATURES`]: a u32 count, then each name (u16 length, UTF-8). The features `s` uses, and those its file
/// names that this version does not know: their parts are kept through a save, so the names stay too.
fn features(s: &crate::session::Session) -> Event {
    let mut names: Vec<String> = used(s).into_iter().map(String::from).collect();
    if let Some(f) = &s.file {
        names.extend(unknown_features(f));
    }
    let mut b = start(names.len());
    for name in &names {
        let name = &name.as_bytes()[..name.len().min(usize::from(u16::MAX))];
        b.extend_from_slice(&(name.len() as u16).to_le_bytes());
        b.extend_from_slice(name);
    }
    Event::new(lemon::FEATURES, Value::var(b))
}

/// What of a `.lemon` file's own state is the interface's (`events_in`): its views' choices.
pub struct Looks<'a> {
    /// The mixer's View ▸ Waveforms and Extra properties.
    pub waveforms: bool,
    pub extra: bool,
    /// The channels (by id) that show a waveform preview, and those with MIDI channel through off.
    pub wave_preview: &'a BTreeSet<u32>,
    pub through_off: &'a BTreeSet<u32>,
    /// The playlist's Performance flags ([`lemon::PERFORMANCE`]).
    pub performance: u8,
    /// The rack's note locks (`rack::NoteSrc` order).
    pub note_lock: [Option<usize>; 2],
    /// TOOLS > Set keyboard focus of all plugins to ▸ (saved on Windows and macOS, where it applies).
    pub editor_keys: bool,
}

static NO_CHANNELS: BTreeSet<u32> = BTreeSet::new();

impl Looks<'static> {
    /// Without an interface (`--serve`): the choices an interface starts with.
    pub fn none() -> Looks<'static> {
        Looks { waveforms: false, extra: true, wave_preview: &NO_CHANNELS, through_off: &NO_CHANNELS, performance: CLIP_PROGRESS | VELOCITY_SUBCLIPS, note_lock: [None; 2], editor_keys: true }
    }
}

/// `events` on the session, with the interface's choices `looks`.
pub fn events_in(s: &crate::session::Session, plugins: &Plugins, looks: &Looks) -> Vec<Event> {
    let mut v = vec![icons(s), slot_names(s), slot_colors(s), performance(looks), mixer(s, looks), scaling(s, plugins), channel_checks(s, looks)];
    #[cfg(any(windows, target_os = "macos"))]
    v.push(Event::new(lemon::KEY_FOCUS, Value::var([LAYOUT, u8::from(looks.editor_keys)])));
    v.push(track_locks(s));
    v.push(note_locks(looks));
    v.push(features(s));
    v.push(lemon::full_porta_event(&s.project));
    v.push(playlist_heights(s));
    v.push(lemon::pattern_groups_event(&s.project));
    v.push(soundfont_quality(s));
    v.push(vocoder_contour(s));
    v.push(mixer_pdc(s));
    v
}

/// [`lemon::MIXER_PDC`]: per-track PDC flags (bit 0: !adjust_recorded, bit 1: !delay_output, bits 2..4: bypass mode).
fn mixer_pdc(s: &crate::session::Session) -> Event {
    let entries: Vec<(u16, u8)> = s.project.mixer.iter().filter_map(|m| {
        let mut flags = 0u8;
        if !m.pdc_adjust_recorded { flags |= 1; }
        if !m.pdc_delay_output { flags |= 2; }
        flags |= (m.pdc_bypass.min(os_model::PDC_BYPASS_REC_OR_STOP) & 0x03) << 2;
        (flags != 0).then_some((m.index, flags))
    }).collect();
    let mut b = start(entries.len());
    for (t, flags) in entries {
        b.extend_from_slice(&t.to_le_bytes());
        b.push(flags);
    }
    Event::new(lemon::MIXER_PDC, Value::var(b))
}

/// `saved_form` on the session, with the interface's choices `looks`.
pub fn saved_form_in(s: &crate::session::Session, plugins: &Plugins, looks: &Looks) -> Vec<u8> {
    let mut b = Vec::new();
    for e in events_in(s, plugins, looks).into_iter().chain(project_midi_links(s)).filter(|e| e.id != lemon::KEY_FOCUS) {
        b.push(e.id);
        b.extend_from_slice(e.data().unwrap_or_default());
    }
    b
}

/// Channel row (u16) and the packed Live/Render choices for each customized SoundFont player.
fn soundfont_quality(s: &crate::session::Session) -> Event {
    let entries: Vec<_> = s.project.channels.iter().enumerate().filter_map(|(row, channel)| {
        let value = s.soundfont_quality.get(&channel.id.0)?;
        crate::soundfont::is_soundfont(channel).then_some((u16::try_from(row).ok()?, *value))
    }).collect();
    let mut payload = start(entries.len());
    for (row, value) in entries {
        payload.extend_from_slice(&row.to_le_bytes());
        payload.push(value);
    }
    Event::new(lemon::SOUNDFONT_QUALITY, Value::var(payload))
}

/// Stable slot ID (u32) and that Vocodex slot's packed native Contour choices.
fn vocoder_contour(s: &crate::session::Session) -> Event {
    let entries = s.project.mixer.iter().flat_map(|track| track.slots.iter().flatten()).filter_map(|slot| {
        let value = s.vocoder_contour.get(&slot.id.0)?;
        slot.name.eq_ignore_ascii_case(crate::effect_ports::VOCODEX_FILE_NAME).then_some((slot.id.0, *value))
    }).collect::<Vec<_>>();
    let mut payload = start(entries.len());
    for (id, value) in entries {
        payload.extend_from_slice(&id.to_le_bytes());
        payload.push(value);
    }
    Event::new(lemon::VOCODER_CONTOUR, Value::var(payload))
}

/// Native effect output assignments, stored by slot and destination identities.
pub(crate) fn effect_outputs(p: &os_model::Project) -> Event {
    let valid: Vec<_> = p.effect_outputs.iter().filter(|route| {
        p.mixer.iter().any(|m| m.id.0 == route.destination_id)
            && p.mixer.iter().flat_map(|m| m.slots.iter().flatten()).any(|s| s.id.0 == route.slot_id)
    }).collect();
    let mut payload = start(valid.len());
    for route in valid {
        payload.extend(route.slot_id.to_le_bytes());
        payload.push(route.bus);
        payload.extend(route.destination_id.to_le_bytes());
    }
    Event::new(lemon::EFFECT_OUTPUTS, Value::var(payload))
}

fn read_effect_outputs(p: &mut os_model::Project, data: &[u8]) {
    let mut r = Reader(data);
    let count = r.u32().unwrap_or(0).min((data.len().saturating_sub(4) / 9) as u32);
    let mut routes = std::collections::BTreeMap::new();
    for _ in 0..count {
        let (Some(slot_id), Some(bus), Some(destination_id)) = (r.u32(), r.u8(), r.u32()) else { break };
        if slot_id != 0 && destination_id != 0 {
            routes.insert((slot_id, bus), destination_id);
        }
    }
    p.effect_outputs = routes.into_iter().map(|((slot_id, bus), destination_id)| os_model::EffectOutput { slot_id, bus, destination_id }).collect();
}

/// `apply`, the session's half: what of a `.lemon` file's own state belongs to the project and its plugins (plugin
/// delay compensation, the editors' scaling, the playlist tracks' locks, icons, slot names and colours), or for an FLP
/// the icons its numbers stand for.
pub fn apply_session(s: &mut crate::session::Session, file: &FlpFile) {
    if !lemon::is_lemon(file) {
        from_flp(s);
        return;
    }
    let read = |id| lemon::data(file, id).filter(|d| d.first() == Some(&LAYOUT));
    // Restore stable object ids first so downstream UI state and control-plane clients keep their references.
    if let Some(d) = read(lemon::OBJECT_IDS) {
        read_object_ids(s, &d[1..]);
    }
    if let Some(d) = read(lemon::EFFECT_OUTPUTS) {
        read_effect_outputs(s.project.get_mut(), &d[1..]);
    }
    if let Some(d) = read(lemon::RECORDING_TAKES) {
        read_recording_takes(s, &d[1..]);
    }
    s.project_midi_links.clear();
    for data in [lemon::PROJECT_MIDI_LINKS, lemon::PROJECT_EXPRESSIVE_MIDI_LINKS].into_iter().filter_map(read) {
        let mut input = Reader(&data[1..]);
        for _ in 0..input.u32().unwrap_or(0) {
            let Some(len) = input.u16() else { break };
            let Some(raw) = input.take(usize::from(len)) else { break };
            if let Some(link) = std::str::from_utf8(raw).ok().and_then(crate::remote::ProjectLink::parse) {
                s.project_midi_links.push(link);
            }
        }
    }
    if let Some(d) = read(lemon::CLIP_TIMELINE_LENGTHS) {
        read_clip_timeline_lengths(s, &d[1..]);
    }
    if let Some(d) = read(lemon::AUTOMATION_LFO_CONTINUATION) {
        read_automation_lfo_continuation(s, &d[1..]);
    }
    if let Some(data) = read(lemon::SOUNDFONT_QUALITY) {
        let mut input = Reader(&data[1..]);
        for _ in 0..input.u32().unwrap_or(0) {
            let (Some(row), Some(value)) = (input.u16(), input.u8()) else { break };
            if let Some(channel) = s.project.channels.get(usize::from(row)).filter(|c| crate::soundfont::is_soundfont(c))
                && (value & 0x0f) < 4 && (value >> 4) < 4
            {
                s.soundfont_quality.insert(channel.id.0, value);
            }
        }
    }
    if let Some(data) = read(lemon::VOCODER_CONTOUR) {
        let mut input = Reader(&data[1..]);
        let ids = s.project.mixer.iter().flat_map(|track| track.slots.iter().flatten())
            .filter(|slot| slot.name.eq_ignore_ascii_case(crate::effect_ports::VOCODEX_FILE_NAME))
            .map(|slot| slot.id.0).collect::<std::collections::BTreeSet<_>>();
        for _ in 0..input.u32().unwrap_or(0) {
            let (Some(id), Some(value)) = (input.u32(), input.u8()) else { break };
            if ids.contains(&id) && os_engine::effects::vocoder::Contour::from_packed(value).is_some() {
                s.vocoder_contour.insert(id, value);
            }
        }
    }
    if let Some(&flags) = read(lemon::MIXER).as_deref().and_then(|d| d.get(1)) {
        s.project.get_mut().pdc_off = flags & PDC_AUTO == 0;
    }
    if let Some(d) = read(lemon::MIXER_PDC) {
        let mut r = Reader(&d[1..]);
        for _ in 0..r.u32().unwrap_or(0) {
            let (Some(t), Some(flags)) = (r.u16(), r.u8()) else { break };
            if let Some(m) = s.project.get_mut().mixer.iter_mut().find(|m| m.index == t) {
                m.pdc_adjust_recorded = flags & 1 == 0;
                m.pdc_delay_output = flags & 2 == 0;
                m.pdc_bypass = ((flags >> 2) & 0x03).min(os_model::PDC_BYPASS_REC_OR_STOP);
            }
        }
    }
    if let Some(d) = read(lemon::SCALING) {
        let mut r = Reader(&d[1..]);
        for _ in 0..r.u32().unwrap_or(0) {
            let (Some(kind), Some(n), Some(k), Some(pct)) = (r.u8(), r.u16(), r.u8(), r.u16()) else { break };
            let key = match kind {
                CHANNEL => usize::from(n),
                SLOT => crate::plugins::fx_key(n, k),
                _ => continue,
            };
            if pct > 0 {
                s.plugins.editor_scales.insert(key, f32::from(pct) / 100.0);
            }
        }
    }
    if let Some(d) = read(lemon::PLAYLIST_HEIGHTS) {
        let mut r = Reader(&d[1..]);
        for _ in 0..r.u32().unwrap_or(0) {
            let (Some(a), Some(t), Some(height)) = (r.u16(), r.u16(), r.u16()) else { break };
            if let Some(track) = s.project.get_mut().arrangements.iter_mut()
                .find(|arr| arr.number == a).and_then(|arr| arr.tracks.get_mut(usize::from(t)))
            {
                use os_model::PlaylistTrack;
                if (PlaylistTrack::HEIGHT_MIN..=PlaylistTrack::HEIGHT_MAX).contains(&height) {
                    track.height = Some(height);
                }
            }
        }
    }
    if let Some(d) = read(lemon::TRACK_LOCKS) {
        let mut r = Reader(&d[1..]);
        for _ in 0..r.u32().unwrap_or(0) {
            let (Some(a), Some(t), Some(kind), Some(v)) = (r.u16(), r.u16(), r.u8(), r.u16()) else { break };
            let src = match kind {
                PATTERN => os_model::ClipSource::Pattern(v),
                CLIP_CHANNEL => os_model::ClipSource::Channel(v),
                _ => continue,
            };
            if let Some(tr) = s.project.get_mut().arrangements.get_mut(usize::from(a)).and_then(|a| a.tracks.get_mut(usize::from(t))) {
                tr.clip_lock = Some(src);
            }
        }
    }
    if let Some(d) = read(lemon::ICONS) {
        read_icons(s, &d[1..]);
    }
    if let Some(d) = read(lemon::SLOT_NAMES) {
        let mut r = Reader(&d[1..]);
        for _ in 0..r.u32().unwrap_or(0) {
            let (Some(t), Some(k), Some(len)) = (r.u16(), r.u8(), r.u16()) else { break };
            let Some(text) = r.take(usize::from(len)) else { break };
            if let Some(v) = s.project.get_mut().mixer.iter_mut().find(|m| m.index == t).and_then(|m| m.slot_names.get_mut(usize::from(k))) {
                *v = Some(String::from_utf8_lossy(text).into_owned());
            }
        }
    }
    if let Some(d) = read(lemon::SLOT_COLORS) {
        let mut r = Reader(&d[1..]);
        for _ in 0..r.u32().unwrap_or(0) {
            let (Some(t), Some(k), Some(c)) = (r.u16(), r.u8(), r.take(3)) else { break };
            if let Some(v) = s.project.get_mut().mixer.iter_mut().find(|m| m.index == t).and_then(|m| m.slot_colors.get_mut(usize::from(k))) {
                *v = Some(os_model::Rgb::new(c[0], c[1], c[2]));
            }
        }
    }
}

pub(crate) fn recording_takes(project: &os_model::Project) -> Event {
    let records: Vec<_> = project.arrangements.iter().flat_map(|a| &a.clips).filter_map(|clip| {
        let take = clip.recording?;
        (!clip.id.is_none()).then_some([clip.id.0, take.group, take.lane])
    }).collect();
    let mut data = start(records.len());
    for record in records {
        for value in record {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    Event::new(lemon::RECORDING_TAKES, Value::var(data))
}

/// Stable clip ID and its measured duration in project ticks.
pub(crate) fn clip_timeline_lengths(project: &os_model::Project) -> Event {
    let records: Vec<_> = project.arrangements.iter().flat_map(|a| &a.clips).filter_map(|clip| {
        let length = clip.timeline_length.filter(|&length| length > 0)?;
        (!clip.id.is_none()).then_some((clip.id.0, length))
    }).collect();
    let mut data = start(records.len());
    for (id, length) in records {
        data.extend_from_slice(&id.to_le_bytes());
        data.extend_from_slice(&length.to_le_bytes());
    }
    Event::new(lemon::CLIP_TIMELINE_LENGTHS, Value::var(data))
}

fn read_clip_timeline_lengths(s: &mut crate::session::Session, data: &[u8]) {
    let mut r = Reader(data);
    let mut lengths = std::collections::HashMap::new();
    for _ in 0..r.u32().unwrap_or(0) {
        let (Some(id), Some(length)) = (r.u32(), r.u32()) else { break };
        if id > 0 && length > 0 {
            lengths.insert(id, length);
        }
    }
    if lengths.is_empty() {
        return;
    }
    let project = s.project.get_mut();
    let channels: BTreeSet<_> = project.channels.iter().filter(|c| c.kind == os_model::ChannelKind::AudioClip).map(|c| c.index).collect();
    for clip in project.arrangements.iter_mut().flat_map(|a| &mut a.clips) {
        if let os_model::ClipSource::Channel(channel) = clip.source
            && channels.contains(&channel)
        {
            clip.timeline_length = lengths.get(&clip.id.0).copied();
        }
    }
}

pub(crate) fn uses_automation_lfo_continuation(project: &os_model::Project) -> bool {
    project.arrangements.iter().flat_map(|a| &a.clips).any(|clip| clip.automation_lfo_ticks != 0)
}

pub(crate) fn automation_lfo_continuation(project: &os_model::Project) -> Event {
    let records: Vec<_> = project.arrangements.iter().flat_map(|a| &a.clips).filter(|clip|
        !clip.id.is_none() && clip.automation_lfo_ticks != 0
    ).collect();
    let mut data = start(records.len());
    for clip in records {
        data.extend_from_slice(&clip.id.0.to_le_bytes());
        data.extend_from_slice(&clip.automation_lfo_ticks.to_le_bytes());
    }
    Event::new(lemon::AUTOMATION_LFO_CONTINUATION, Value::var(data))
}

fn read_automation_lfo_continuation(s: &mut crate::session::Session, data: &[u8]) {
    let mut reader = Reader(data);
    let mut ticks = std::collections::HashMap::new();
    for _ in 0..reader.u32().unwrap_or(0) {
        let (Some(id), Some(elapsed)) = (reader.u32(), reader.u32()) else { break };
        if id != 0 && elapsed != 0 {
            ticks.insert(id, elapsed);
        }
    }
    if ticks.is_empty() {
        return;
    }
    let project = s.project.get_mut();
    let sources: BTreeSet<_> = project.automations.iter().map(|a| a.channel).collect();
    for clip in project.arrangements.iter_mut().flat_map(|a| &mut a.clips) {
        if let os_model::ClipSource::Channel(channel) = clip.source
            && sources.contains(&channel)
            && let Some(&elapsed) = ticks.get(&clip.id.0)
        {
            clip.automation_lfo_ticks = elapsed;
        }
    }
}

fn read_recording_takes(s: &mut crate::session::Session, data: &[u8]) {
    let mut r = Reader(data);
    let mut takes = std::collections::HashMap::new();
    for _ in 0..r.u32().unwrap_or(0) {
        let (Some(id), Some(group), Some(lane)) = (r.u32(), r.u32(), r.u32()) else { break };
        if id > 0 && group > 0 && lane > 0 {
            takes.insert(id, os_model::RecordingTake { group, lane });
        }
    }
    if takes.is_empty() {
        return;
    }
    let project = s.project.get_mut();
    let audio_channels: BTreeSet<_> = project.channels.iter().filter(|c| c.kind == os_model::ChannelKind::AudioClip).map(|c| c.index).collect();
    for clip in project.arrangements.iter_mut().flat_map(|a| &mut a.clips) {
        let os_model::ClipSource::Channel(channel) = clip.source else { continue };
        if audio_channels.contains(&channel) {
            clip.recording = takes.get(&clip.id.0).copied();
        }
    }
}

/// The arrangement number, track index and pixel height of each explicit override.
fn playlist_heights(s: &crate::session::Session) -> Event {
    let tracks = s.project.arrangements.iter().flat_map(|a| {
        a.tracks.iter().enumerate().filter_map(move |(i, t)| t.height.map(|h| (a.number, i as u16, h)))
    });
    let mut bytes = start(tracks.clone().count());
    for (arrangement, track, height) in tracks {
        bytes.extend_from_slice(&arrangement.to_le_bytes());
        bytes.extend_from_slice(&track.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
    }
    Event::new(lemon::PLAYLIST_HEIGHTS, Value::var(bytes))
}

/// The icons of an opened FLP: each channel's and mixer track's icon number (events 155 and 95) that has a picture in
/// the Change icon... list ([`crate::edit::playlist::FLP_ICONS`]). A `.lemon` file's icons are its own (event 193), so a
/// choice made in Lemon Studio, None too, wins over the numbers its FLP events keep.
fn from_flp(s: &mut crate::session::Session) {
    let name = |i: crate::icon::Icon| ICONS.iter().find(|(_, x)| *x == i).map(|&(n, _)| n.to_string());
    s.project.write_if(|p| {
        let mut changed = false;
        for c in &mut p.channels {
            if let Some(n) = crate::edit::playlist::flp_icon(c.rack.icon).and_then(name) {
                c.lemon_icon = Some(n);
                changed = true;
            }
        }
        for m in &mut p.mixer {
            if let Some(n) = m.icon.and_then(|i| crate::edit::playlist::flp_icon(u32::from(i))).and_then(name) {
                m.lemon_icon = Some(n);
                changed = true;
            }
        }
        changed
    });
}

/// [`lemon::ICONS`]: a u32 count, then per icon its owner's kind (u8: 0 a channel, 1 a mixer track, 2 an effect slot),
/// number (u16: the channel's position in the rack, or the mixer track) and slot (u8, 0 unless an effect slot), and the
/// icon's name (u8 length, UTF-8; the names of the Change icon... menu). A channel is kept by its position, since the
/// file holds the channels in rack order and ids are not saved.
fn icons(s: &crate::session::Session) -> Event {
    let p = &s.project;
    // Only names this version knows (as the menu offers them).
    fn known(n: &Option<String>) -> Option<&str> {
        n.as_deref().filter(|n| ICONS.iter().any(|(x, _)| x == n))
    }
    let mut v: Vec<(u8, u16, u8, &str)> = Vec::new();
    for (i, c) in p.channels.iter().enumerate() {
        v.extend(known(&c.lemon_icon).map(|n| (CHANNEL, i as u16, 0, n)));
    }
    for m in &p.mixer {
        v.extend(known(&m.lemon_icon).map(|n| (TRACK, m.index, 0, n)));
        for (k, icon) in m.slot_icons.iter().enumerate() {
            v.extend(known(icon).map(|n| (SLOT, m.index, k as u8, n)));
        }
    }
    v.sort();
    let mut b = start(v.len());
    for (kind, n, k, name) in v {
        b.push(kind);
        b.extend_from_slice(&n.to_le_bytes());
        b.push(k);
        b.push(name.len() as u8);
        b.extend_from_slice(name.as_bytes());
    }
    Event::new(lemon::ICONS, Value::var(b))
}

fn read_icons(s: &mut crate::session::Session, d: &[u8]) {
    let mut r = Reader(d);
    for _ in 0..r.u32().unwrap_or(0) {
        let (Some(kind), Some(n), Some(k), Some(len)) = (r.u8(), r.u16(), r.u8(), r.u8()) else { break };
        let Some(name) = r.take(usize::from(len)) else { break };
        // A name this version does not know (one added later) is left out.
        let Some(&(name, _)) = ICONS.iter().find(|(nm, _)| nm.as_bytes() == name) else { continue };
        let p = s.project.get_mut();
        let to = match kind {
            CHANNEL => p.channels.get_mut(usize::from(n)).map(|c| &mut c.lemon_icon),
            TRACK => p.mixer.iter_mut().find(|m| m.index == n).map(|m| &mut m.lemon_icon),
            SLOT => p.mixer.iter_mut().find(|m| m.index == n).and_then(|m| m.slot_icons.get_mut(usize::from(k))),
            _ => continue,
        };
        if let Some(to) = to {
            *to = Some(name.to_string());
        }
    }
}

/// [`lemon::SLOT_NAMES`]: a u32 count, then per slot its mixer track (u16), slot (u8) and name (u16 length, UTF-8).
fn slot_names(s: &crate::session::Session) -> Event {
    let mut v: Vec<((u16, u8), &String)> = Vec::new();
    for m in &s.project.mixer {
        v.extend(m.slot_names.iter().enumerate().filter_map(|(k, n)| Some(((m.index, k as u8), n.as_ref()?))));
    }
    v.sort();
    let mut b = start(v.len());
    for ((t, k), name) in v {
        let name = &name.as_bytes()[..name.len().min(usize::from(u16::MAX))];
        b.extend_from_slice(&t.to_le_bytes());
        b.push(k);
        b.extend_from_slice(&(name.len() as u16).to_le_bytes());
        b.extend_from_slice(name);
    }
    Event::new(lemon::SLOT_NAMES, Value::var(b))
}

/// [`lemon::SLOT_COLORS`]: a u32 count, then per slot its mixer track (u16), slot (u8) and colour (u8 red, green, blue).
pub fn slot_colors(s: &crate::session::Session) -> Event {
    let mut v: Vec<((u16, u8), &os_model::Rgb)> = Vec::new();
    for m in &s.project.mixer {
        v.extend(m.slot_colors.iter().enumerate().filter_map(|(k, c)| Some(((m.index, k as u8), c.as_ref()?))));
    }
    v.sort_by_key(|(k, _)| *k);
    let mut b = start(v.len());
    for ((t, k), c) in v {
        b.extend_from_slice(&t.to_le_bytes());
        b.extend_from_slice(&[k, c.r, c.g, c.b]);
    }
    Event::new(lemon::SLOT_COLORS, Value::var(b))
}

/// [`lemon::PERFORMANCE`]: one u8 of flags: 1 Performance clip progress, 2 Performance track progress, 4 Ctrl+click
/// triggers +Scene, 8 Velocity picks sub-clips.
pub fn performance(looks: &Looks) -> Event {
    Event::new(lemon::PERFORMANCE, Value::var([LAYOUT, looks.performance]))
}

/// [`lemon::MIXER`]: one u8 of flags: 1 Plugin delay compensation ▸ Automatic, 2 View ▸ Waveforms, 4 View ▸ Extra
/// properties.
pub fn mixer(s: &crate::session::Session, looks: &Looks) -> Event {
    let flags = [(!s.project.pdc_off, PDC_AUTO), (looks.waveforms, WAVEFORMS), (looks.extra, EXTRA_PROPS)];
    Event::new(lemon::MIXER, Value::var([LAYOUT, flags.iter().filter(|(on, _)| *on).fold(0, |f, (_, bit)| f | bit)]))
}

/// [`lemon::SCALING`]: a u32 count, then per plugin window its owner's kind (u8: 0 a channel, 2 an effect slot, as in
/// [`lemon::ICONS`]), number (u16: the channel's rack position, or the mixer track), slot (u8, 0 for a channel) and
/// scale (u16 percent). Windows at Main are not listed; a container's members are not kept.
fn scaling(s: &crate::session::Session, plugins: &Plugins) -> Event {
    let mut v = Vec::new();
    for (&key, &k) in &plugins.editor_scales {
        let pct = (k * 100.0).round() as u16;
        match crate::plugins::fx_of(key) {
            Some((t, slot)) => v.push((SLOT, t, slot, pct)),
            None if key < s.project.channels.len() => v.push((CHANNEL, key as u16, 0, pct)),
            None => {}
        }
    }
    v.sort();
    let mut b = start(v.len());
    for (kind, n, slot, pct) in v {
        b.push(kind);
        b.extend_from_slice(&n.to_le_bytes());
        b.push(slot);
        b.extend_from_slice(&pct.to_le_bytes());
    }
    Event::new(lemon::SCALING, Value::var(b))
}

/// [`lemon::CHANNEL_CHECKS`]: a u32 count, then per channel in rack order its position (u16) and flags (u8: 1 Show
/// waveform preview, 2 MIDI channel through).
fn channel_checks(s: &crate::session::Session, looks: &Looks) -> Event {
    let mut b = start(s.project.channels.len());
    for (i, c) in s.project.channels.iter().enumerate() {
        let mut flags = 0;
        if looks.wave_preview.contains(&c.id.0) {
            flags |= WAVE_PREVIEW;
        }
        if !looks.through_off.contains(&c.id.0) {
            flags |= MIDI_THROUGH;
        }
        b.extend_from_slice(&(i as u16).to_le_bytes());
        b.push(flags);
    }
    Event::new(lemon::CHANNEL_CHECKS, Value::var(b))
}

/// [`lemon::TRACK_LOCKS`]: a u32 count, then per locked playlist track its arrangement (u16, 0-based), track (u16,
/// 0-based) and source (u8: 0 a pattern, 1 an audio or automation channel; u16: the 1-based pattern number or the
/// channel's rack position).
fn track_locks(s: &crate::session::Session) -> Event {
    let mut v = Vec::new();
    for (a, arr) in s.project.arrangements.iter().enumerate() {
        for (t, tr) in arr.tracks.iter().enumerate() {
            match tr.clip_lock {
                Some(os_model::ClipSource::Pattern(p)) => v.push((a as u16, t as u16, PATTERN, p)),
                Some(os_model::ClipSource::Channel(c)) => v.push((a as u16, t as u16, CLIP_CHANNEL, c)),
                None => {}
            }
        }
    }
    let mut b = start(v.len());
    for (a, t, kind, n) in v {
        b.extend_from_slice(&a.to_le_bytes());
        b.extend_from_slice(&t.to_le_bytes());
        b.push(kind);
        b.extend_from_slice(&n.to_le_bytes());
    }
    Event::new(lemon::TRACK_LOCKS, Value::var(b))
}

/// [`lemon::NOTE_LOCKS`]: a u32 count, then per locked note source its kind (u8: 0 the computer keyboard, 1 the Touch
/// controller, as `rack::NoteSrc` orders them) and the channel's rack position (u16).
fn note_locks(looks: &Looks) -> Event {
    let locks: Vec<(u8, u16)> = looks.note_lock.iter().enumerate().filter_map(|(src, row)| Some((src as u8, (*row)? as u16))).collect();
    let mut b = start(locks.len());
    for (src, row) in locks {
        b.push(src);
        b.extend_from_slice(&row.to_le_bytes());
    }
    Event::new(lemon::NOTE_LOCKS, Value::var(b))
}

/// [`lemon::OBJECT_IDS`]: stable `os_model::Id` values for every channel, pattern (+ notes/controls), mixer track (+
/// effect slots), arrangement (+ clips/markers/playlist tracks), and automation (+ points).
/// The parallel lists follow `written`, the project decoded from the serialized backing events.
pub(crate) fn object_ids(p: &os_model::Project, written: &os_model::Project) -> Event {
    let mut b = vec![LAYOUT];
    let push_u32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
    let push_u16 = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_le_bytes());

    // Channels (rack order).
    push_u32(&mut b, written.channels.len() as u32);
    for i in 0..written.channels.len() {
        push_u32(&mut b, p.channels.get(i).map_or(0, |c| c.id.0));
    }
    // Patterns (matched by pattern number on read) + notes & controls.
    push_u32(&mut b, written.patterns.len() as u32);
    for q in &written.patterns {
        let src = p.patterns.iter().find(|x| x.number == q.number).unwrap_or(q);
        push_u16(&mut b, q.number);
        push_u32(&mut b, src.id.0);
        write_ordered_ids(&mut b, &src.notes, &q.notes, |n| n.position, |n| n.id);
        write_ordered_ids(&mut b, &src.controls, &q.controls, |c| c.position, |c| c.id);
    }
    // Mixer tracks (matched by mixer track index) + occupied effect slots.
    push_u32(&mut b, written.mixer.len() as u32);
    for m in &written.mixer {
        let src = p.mixer.iter().find(|x| x.index == m.index).unwrap_or(m);
        push_u16(&mut b, m.index);
        push_u32(&mut b, src.id.0);
        let occupied: Vec<(u8, u32)> = m.slots.iter().zip(&src.slots).enumerate().filter_map(|(k, (written, source))| {
            Some((k as u8, written.as_ref().and(source.as_ref())?.id.0))
        }).collect();
        b.push(occupied.len() as u8);
        for (k, id) in occupied {
            b.push(k);
            push_u32(&mut b, id);
        }
    }
    // Arrangements (in order) + clips, markers, playlist tracks.
    push_u32(&mut b, written.arrangements.len() as u32);
    for a in &written.arrangements {
        let src = p.arrangements.iter().find(|x| x.number == a.number).unwrap_or(a);
        push_u32(&mut b, src.id.0);
        write_ordered_ids(&mut b, &src.clips, &a.clips, |c| c.position, |c| c.id);
        write_ordered_ids(&mut b, &src.markers, &a.markers, |m| m.position & 0x00ff_ffff, |m| m.id);
        write_ordered_ids(&mut b, &src.tracks, &a.tracks, |t| t.number, |t| t.id);
    }
    // Automations (in order) + points.
    push_u32(&mut b, written.automations.len() as u32);
    for au in &written.automations {
        let src = p.automations.iter().find(|a| a.channel == au.channel).unwrap_or(au);
        push_u32(&mut b, au.points.len() as u32);
        // Automation point records follow their model order.
        for i in 0..au.points.len() {
            push_u32(&mut b, src.points.get(i).map_or(0, |pt| pt.id.0));
        }
    }
    Event::new(lemon::OBJECT_IDS, Value::var(b))
}

/// The backing format preserves the order of records with the same position. Use the
/// next ID at that position whether an edit sorted the stream or left its order intact.
fn write_ordered_ids<T, K: Ord>(
    b: &mut Vec<u8>,
    source: &[T],
    written: &[T],
    key: impl Fn(&T) -> K,
    id: impl Fn(&T) -> os_model::Id,
) {
    b.extend_from_slice(&(written.len() as u32).to_le_bytes());
    if source.len() == written.len() && source.iter().zip(written).all(|(a, b)| key(a) == key(b)) {
        b.extend(source.iter().flat_map(|x| id(x).0.to_le_bytes()));
        return;
    }
    let mut ids = std::collections::BTreeMap::<K, std::collections::VecDeque<os_model::Id>>::new();
    for item in source {
        ids.entry(key(item)).or_default().push_back(id(item));
    }
    for item in written {
        let id = ids.get_mut(&key(item)).and_then(|q| q.pop_front()).unwrap_or(os_model::Id::NONE);
        b.extend_from_slice(&id.0.to_le_bytes());
    }
}

fn read_object_ids(s: &mut crate::session::Session, d: &[u8]) {
    let mut r = Reader(d);
    let set = |dst: &mut os_model::Id, v: u32| *dst = os_model::Id(v);
    {
        let p = s.project.get_mut();
        // Channels.
        let Some(n_ch) = r.u32() else { return };
        for i in 0..n_ch as usize {
            let Some(id) = r.u32() else { return };
            if let Some(c) = p.channels.get_mut(i) {
                set(&mut c.id, id);
            }
        }
        // Patterns + notes & controls.
        let Some(n_pat) = r.u32() else { return };
        for _ in 0..n_pat {
            let (Some(num), Some(pid), Some(n_notes)) = (r.u16(), r.u32(), r.u32()) else { return };
            let mut note_ids = Vec::with_capacity((n_notes as usize).min(1024));
            for _ in 0..n_notes {
                let Some(id) = r.u32() else { return };
                note_ids.push(id);
            }
            let Some(n_ctrl) = r.u32() else { return };
            let mut ctrl_ids = Vec::with_capacity((n_ctrl as usize).min(1024));
            for _ in 0..n_ctrl {
                let Some(id) = r.u32() else { return };
                ctrl_ids.push(id);
            }
            if let Some(q) = p.patterns.iter_mut().find(|q| q.number == num) {
                set(&mut q.id, pid);
                for (n, id) in q.notes.iter_mut().zip(note_ids) {
                    set(&mut n.id, id);
                }
                for (c, id) in q.controls.iter_mut().zip(ctrl_ids) {
                    set(&mut c.id, id);
                }
            }
        }
        // Mixer tracks + slots.
        let Some(n_mix) = r.u32() else { return };
        for _ in 0..n_mix {
            let (Some(idx), Some(mid), Some(n_slots)) = (r.u16(), r.u32(), r.u8()) else { return };
            let mut slot_ids = Vec::with_capacity(usize::from(n_slots));
            for _ in 0..n_slots {
                let (Some(k), Some(sid)) = (r.u8(), r.u32()) else { return };
                slot_ids.push((k, sid));
            }
            if let Some(m) = p.mixer.iter_mut().find(|m| m.index == idx) {
                set(&mut m.id, mid);
                for (k, sid) in slot_ids {
                    if let Some(Some(sl)) = m.slots.get_mut(usize::from(k)) {
                        set(&mut sl.id, sid);
                    }
                }
            }
        }
        // Arrangements + clips, markers, tracks.
        let Some(n_arr) = r.u32() else { return };
        for a_idx in 0..n_arr as usize {
            let (Some(aid), Some(n_clips)) = (r.u32(), r.u32()) else { return };
            let mut clip_ids = Vec::with_capacity((n_clips as usize).min(1024));
            for _ in 0..n_clips {
                let Some(id) = r.u32() else { return };
                clip_ids.push(id);
            }
            let Some(n_markers) = r.u32() else { return };
            let mut marker_ids = Vec::with_capacity((n_markers as usize).min(256));
            for _ in 0..n_markers {
                let Some(id) = r.u32() else { return };
                marker_ids.push(id);
            }
            let Some(n_tracks) = r.u32() else { return };
            let mut track_ids = Vec::with_capacity((n_tracks as usize).min(512));
            for _ in 0..n_tracks {
                let Some(id) = r.u32() else { return };
                track_ids.push(id);
            }
            if let Some(a) = p.arrangements.get_mut(a_idx) {
                set(&mut a.id, aid);
                for (c, id) in a.clips.iter_mut().zip(clip_ids) {
                    set(&mut c.id, id);
                }
                for (mk, id) in a.markers.iter_mut().zip(marker_ids) {
                    set(&mut mk.id, id);
                }
                for (tr, id) in a.tracks.iter_mut().zip(track_ids) {
                    set(&mut tr.id, id);
                }
            }
        }
        // Automations + points.
        let Some(n_auto) = r.u32() else { return };
        for au_idx in 0..n_auto as usize {
            let Some(n_pts) = r.u32() else { return };
            let mut pt_ids = Vec::with_capacity((n_pts as usize).min(1024));
            for _ in 0..n_pts {
                let Some(id) = r.u32() else { return };
                pt_ids.push(id);
            }
            if let Some(au) = p.automations.get_mut(au_idx) {
                for (pt, id) in au.points.iter_mut().zip(pt_ids) {
                    set(&mut pt.id, id);
                }
            }
        }
    }
    crate::control::ids::forget(&mut s.control.ids);
    s.control.ids.advance_past(&s.project);
    s.control.settle(s.project.get_mut());
}

pub(crate) fn project_midi_links(s: &crate::session::Session) -> [Event; 2] {
    let (mut regular, mut expressive) = (Vec::new(), Vec::new());
    for link in &s.project_midi_links {
        let Some(resolved) = link.resolve(s) else { continue };
        if resolved.controller.kind() == crate::remote::InputKind::Cc7 {
            regular.push(link.text());
        } else {
            expressive.push(link.text());
        }
    }
    let event = |id, links: Vec<String>| {
        let mut data = start(links.len());
        for link in links {
            data.extend_from_slice(&(link.len() as u16).to_le_bytes());
            data.extend_from_slice(link.as_bytes());
        }
        Event::new(id, Value::var(data))
    };
    [event(lemon::PROJECT_MIDI_LINKS, regular), event(lemon::PROJECT_EXPRESSIVE_MIDI_LINKS, expressive)]
}

/// A payload's layout version and entry count.
pub fn start(count: usize) -> Vec<u8> {
    let mut b = vec![LAYOUT];
    b.extend_from_slice(&(count as u32).to_le_bytes());
    b
}

/// Reads a payload front to back; `None` once it runs out (a cut entry and the ones after it are left out).
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

#[cfg(any(test, feature = "test-util"))]
mod tests {


    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("os_lemon_state_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn object_ids_survive_lemon_save_and_reopen() {
        let d = dir("object_ids");
        let path = d.join("song.lemon");
        let st = crate::settings_file::SettingsStore::memory();
        let mut s = crate::session::Session::new(crate::projects::default_project(&st), crate::transport::Transport::new(None), st);
        {
            let tpl = crate::projects::test_project().channels[0].clone();
            let p = s.project.get_mut();
            p.channels.push(tpl.clone());
            p.channels.push(tpl);
            p.channels[1].index = 1;
            p.channels[2].index = 2;
            p.patterns[0].notes.push(os_model::Note::step(1, 96));
            p.patterns[0].notes.push(os_model::Note::step(0, 0));
            use os_model::{Clip, ClipSource};
            p.arrangements.push(os_flp::project::default_arrangement());
            p.arrangements[0].clips.extend([
                Clip::new(192, 96, 2, ClipSource::Pattern(1)),
                Clip::new(0, 96, 0, ClipSource::Pattern(1)),
                Clip::new(0, 96, 1, ClipSource::Pattern(1)),
            ]);
        }
        // Assign non-default high ids to prove restored ids come from the file, not fresh numbering.
        s.control.settle(s.project.get_mut());
        {
            let p = s.project.get_mut();
            p.channels[0].id = os_model::Id(77);
            p.channels[1].id = os_model::Id(88);
            p.patterns[0].id = os_model::Id(123);
            p.mixer[0].id = os_model::Id(456);
            p.patterns[0].notes[0].id = os_model::Id(crate::control::ids::PARTS + 99);
            p.patterns[0].notes[1].id = os_model::Id(crate::control::ids::PARTS + 42);
        }
        let clips: Vec<_> = s.project.arrangements[0].clips.iter().map(|c| c.id.0).collect();
        let (res, msg) = crate::project_io::save(&mut s, &path);
        assert!(res.is_ok(), "{msg}");

        let st2 = crate::settings_file::SettingsStore::memory();
        let mut reopened = crate::session::Session::new(crate::projects::default_project(&st2), crate::transport::Transport::new(None), st2);
        let (file, proj, _) = crate::project_io::read(&path).unwrap();
        crate::project_io::open_in(&mut reopened, file.clone(), proj, path.clone());
        super::apply_session(&mut reopened, &file);

        assert_eq!(reopened.project.channels[0].id.0, 77);
        assert_eq!(reopened.project.channels[1].id.0, 88);
        assert_eq!(reopened.project.patterns[0].id.0, 123);
        assert_eq!(reopened.project.mixer[0].id.0, 456);
        assert_eq!(reopened.project.patterns[0].notes[0].id.0, crate::control::ids::PARTS + 42);
        assert_eq!(reopened.project.patterns[0].notes[1].id.0, crate::control::ids::PARTS + 99);
        assert_eq!(reopened.project.arrangements[0].clips.iter().map(|c| (c.position, c.track, c.id.0)).collect::<Vec<_>>(),
            [(0, 0, clips[1]), (0, 1, clips[2]), (192, 2, clips[0])]);
        // Newly allocated ids after reopen must sit strictly above all restored ids.
        assert!(reopened.control.ids.fresh().0 > 456);
        assert!(reopened.control.ids.part().0 > crate::control::ids::PARTS + 99);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn graph_values_and_group_metadata_preserve_ids_at_equal_ticks() {
        use crate::control::{command::{Command, NoteIn}, run_in};
        use os_model::Note;

        let d = dir("grouped_graph_ids");
        let path = d.join("song.lemon");
        let st = crate::settings_file::SettingsStore::memory();
        let mut s = crate::session::Session::new(crate::projects::test_project(), crate::transport::Transport::new(None), st);
        s.project.get_mut().patterns[0].notes = vec![Note::step(0, 24), Note::step(1, 29)];
        s.control.settle(s.project.get_mut());
        let notes = &mut s.project.get_mut().patterns[0].notes;
        notes[0].id.0 = crate::control::ids::PARTS + 91;
        notes[1].id.0 = crate::control::ids::PARTS + 37;
        let pattern = s.project.patterns[0].id.0;
        let channel = s.project.channels[0].id.0;
        let mut edited = s.project.patterns[0].notes[0];
        (edited.position, edited.mod_x, edited.repeat) = (29, 238, 4);
        run_in(&mut s, vec![
            Command::SetNotes { pattern, channel: Some(channel), notes: vec![NoteIn::of(&edited, channel)] },
            Command::SetPatternGroup { pattern, group: Some("Percusión".into()) },
        ]).unwrap();
        let source = s.project.patterns[0].notes.clone();
        assert_eq!(source[0].id.0, edited.id.0);
        let (res, msg) = crate::project_io::save(&mut s, &path);
        assert!(res.is_ok(), "{msg}");

        let (file, project, _) = crate::project_io::read(&path).unwrap();
        crate::project_io::open_in(&mut s, file.clone(), project, path);
        super::apply_session(&mut s, &file);
        let reopened = &s.project.patterns[0];
        assert_eq!(reopened.id.0, pattern);
        assert_eq!(reopened.group.as_deref(), Some("Percusión"));
        assert_eq!(reopened.notes, source);
        assert!(reopened.notes.iter().zip(&source).all(|(back, before)| back.id.0 == before.id.0));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn recording_lanes_survive_file_order_sorting() {
        use os_model::{Clip, ClipSource, RecordingTake};
        let d = dir("take_lanes");
        let path = d.join("song.lemon");
        let st = crate::settings_file::SettingsStore::memory();
        let mut session = crate::session::Session::new(crate::projects::test_project(), crate::transport::Transport::new(None), st);
        let mut channel = crate::edit::playlist::audio_clip_channel();
        channel.index = 5;
        session.project.get_mut().channels.push(channel);
        let mut later = Clip::new(132, 100, 2, ClipSource::Channel(5));
        let mut earlier = Clip::new(96, 100, 3, ClipSource::Channel(5));
        later.recording = Some(RecordingTake { group: 1, lane: 1 });
        earlier.recording = Some(RecordingTake { group: 1, lane: 2 });
        earlier.muted = true;
        crate::edit::playlist::arr_mut(&mut session).clips.extend([later, earlier]);
        let (ok, msg) = crate::project_io::save(&mut session, &path);
        assert!(ok.is_ok(), "{msg}");
        let (file, project, _) = crate::project_io::read(&path).unwrap();
        crate::project_io::open_in(&mut session, file.clone(), project, path);
        super::apply_session(&mut session, &file);
        let clips = crate::edit::playlist::clips(&session);
        assert_eq!(clips[0].recording, earlier.recording);
        assert_eq!(clips[1].recording, later.recording);
        assert!(clips[0].muted && !clips[1].muted);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn object_id_lists_keep_the_order_of_unedited_legacy_records() {
        let source = [(192, 17), (0, 18), (0, 19)];
        let mut bytes = Vec::new();
        super::write_ordered_ids(&mut bytes, &source, &source, |p| p.0, |p| os_model::Id(p.1));
        let mut reader = super::Reader(&bytes);
        assert_eq!([reader.u32(), reader.u32(), reader.u32(), reader.u32()], [Some(3), Some(17), Some(18), Some(19)]);
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn soundfont_quality_survives_lemon_save_without_changing_the_original_state() {
        let d = dir("soundfont_quality");
        let path = d.join("song.lemon");
        let settings = crate::settings_file::SettingsStore::memory();
        let mut s = crate::session::Session::new(crate::projects::default_project(&settings), crate::transport::Transport::new(None), settings);
        let raw = lemon_soundfont::params::default_state();
        let channel = &mut s.project.get_mut().channels[0];
        channel.id = os_model::Id(77);
        channel.kind = os_model::ChannelKind::Plugin;
        channel.plugin = Some(crate::soundfont::FILE_NAME.into());
        channel.plugin_state = Some(raw.clone());
        s.soundfont_quality.insert(77, 0x32);
        let (result, message) = crate::project_io::save(&mut s, &path);
        assert!(result.is_ok(), "{message}");

        let (file, project, _) = crate::project_io::read(&path).unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        let mut reopened = crate::session::Session::new(crate::projects::default_project(&settings), crate::transport::Transport::new(None), settings);
        crate::project_io::open_in(&mut reopened, file.clone(), project, path.clone());
        super::apply_session(&mut reopened, &file);
        assert_eq!(reopened.project.channels[0].plugin_state.as_deref(), Some(raw.as_slice()));
        assert_eq!(reopened.soundfont_quality.get(&77), Some(&0x32));
        reopened.soundfont_quality.clear();
        let (result, message) = crate::project_io::save(&mut reopened, &path);
        assert!(result.is_ok(), "{message}");
        let (file, _, _) = crate::project_io::read(&path).unwrap();
        assert_eq!(os_flp::lemon::data(&file, os_flp::lemon::SOUNDFONT_QUALITY), Some(super::start(0)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn vocoder_contour_survives_lemon_save_with_the_imported_slot_id_and_state() {
        let d = dir("vocoder_contour");
        let path = d.join("song.lemon");
        let settings = crate::settings_file::SettingsStore::memory();
        let mut s = crate::session::Session::new(crate::projects::default_project(&settings), crate::transport::Transport::new(None), settings);
        let mut raw = os_engine::effects::vocoder::default_state();
        let at = os_engine::effects::vocoder::settings_at(&raw).unwrap() + os_engine::effects::vocoder::INTS * 4 + 8;
        raw[at] = 0xe7;
        s.project.get_mut().mixer[1].slots[3] = Some(os_model::SlotPlugin {
            id: os_model::Id(79), name: crate::effect_ports::VOCODEX_FILE_NAME.into(), state: raw.clone(),
        });
        s.vocoder_contour.insert(79, 0x0e);
        let (result, message) = crate::project_io::save(&mut s, &path);
        assert!(result.is_ok(), "{message}");

        let (file, project, _) = crate::project_io::read(&path).unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        let mut reopened = crate::session::Session::new(crate::projects::default_project(&settings), crate::transport::Transport::new(None), settings);
        crate::project_io::open_in(&mut reopened, file.clone(), project, path.clone());
        super::apply_session(&mut reopened, &file);
        let slot = reopened.project.mixer[1].slots[3].as_ref().unwrap();
        assert_eq!(slot.state, raw);
        assert_eq!(reopened.vocoder_contour.get(&slot.id.0), Some(&0x0e));
        reopened.vocoder_contour.clear();
        let (result, message) = crate::project_io::save(&mut reopened, &path);
        assert!(result.is_ok(), "{message}");
        let (file, _, _) = crate::project_io::read(&path).unwrap();
        assert_eq!(os_flp::lemon::data(&file, os_flp::lemon::VOCODER_CONTOUR), Some(super::start(0)));
        let _ = std::fs::remove_dir_all(&d);
    }
}
