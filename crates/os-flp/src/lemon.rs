// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The `.lemon` project file: an FLP container with Lemon Studio's header chunk (`LMhd`) before the FLP's chunks and
//! its own event chunk (`LMex`) after them. The FLP chunks keep every event's FLP meaning, so [`FlpFile::parse`] and
//! the project layer read both kinds of file; these functions turn a file into one kind or the other.

// spec: flp/lemon-format.md

use crate::{Chunk, ChunkBody, Event, EventReader, FlpFile, ReadError, Tag, Value};

/// Lemon Studio's header chunk, first in a `.lemon` file.
pub const HEADER: Tag = Tag(*b"LMhd");
/// Lemon Studio's events, after the FLP chunks.
pub const EXTRA: Tag = Tag(*b"LMex");
/// The format version written.
pub const VERSION: u16 = 1;
/// `LMex` event: the program and version that saved the file (UTF-8 text).
pub const SAVED_BY: u8 = 192;
/// `LMex` event: the icons chosen with Change icon... (channels, mixer tracks, effect slots). The payloads of these
/// events are Lemon Studio's (os-app `lemon_state`, spec: flp/lemon-format.md "LMex").
pub const ICONS: u8 = 193;
/// `LMex` event: the names given to effect slots.
pub const SLOT_NAMES: u8 = 194;
/// `LMex` event: the effect slots' colours.
pub const SLOT_COLORS: u8 = 195;
/// `LMex` event: Performance mode's settings (the playlist ▸ menu's checks).
pub const PERFORMANCE: u8 = 196;
/// `LMex` event: the mixer's Plugin delay compensation ▸ Automatic and View ▸ checks.
pub const MIXER: u8 = 197;
/// `LMex` event: the plugin windows' Scaling ▸ (channels and effect slots).
pub const SCALING: u8 = 198;
/// `LMex` event: each channel's Show waveform preview and MIDI channel through checks.
pub const CHANNEL_CHECKS: u8 = 199;
/// `LMex` event: Set keyboard focus of all plugins to ▸.
pub const KEY_FOCUS: u8 = 200;
/// `LMex` event: the playlist tracks locked to their clips.
pub const TRACK_LOCKS: u8 = 201;
/// `LMex` event: the channels the live note sources are locked to (Receive notes from ▸).
pub const NOTE_LOCKS: u8 = 202;
/// `LMex` event: what the project uses that a Lemon Studio without it cannot play, by name (os-app `lemon_state`).
pub const FEATURES: u8 = 203;
/// `LMex` event: stable object ids (`os_model::Id`) for channels, patterns, mixer tracks, arrangements, clips, slots,
/// notes, controls, markers, playlist tracks and automation points so references survive closing and reopening.
pub const OBJECT_IDS: u8 = 204;
/// `LMex` event: audio recording take groups and lanes, keyed by stable clip ID.
pub const RECORDING_TAKES: u8 = 205;

/// `LMex` event: channel rows with Full portamento turned off.
pub const FULL_PORTA_OFF: u8 = 206;

/// `LMex` event: playlist track height overrides.
pub const PLAYLIST_HEIGHTS: u8 = 207;

/// The Full portamento override, as a version byte, u32 count and a u16 row per disabled channel.
pub fn full_porta_event(project: &os_model::Project) -> Event {
    let rows: Vec<u16> = project.channels.iter().enumerate().filter(|(_, c)| !c.misc.full_porta).map(|(i, _)| i as u16).collect();
    let mut payload = vec![1];
    payload.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for row in rows {
        payload.extend_from_slice(&row.to_le_bytes());
    }
    Event::new(FULL_PORTA_OFF, Value::var(payload))
}

pub(crate) fn load_full_porta(file: &FlpFile, channels: &mut [os_model::Channel]) {
    if !is_lemon(file) {
        return;
    }
    let Some(bytes) = data(file, FULL_PORTA_OFF) else { return };
    let [1, a, b, c, d, rest @ ..] = bytes.as_slice() else { return };
    let count = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
    for row in rest.chunks_exact(2).take(count) {
        let index = u16::from_le_bytes([row[0], row[1]]);
        if let Some(channel) = channels.get_mut(usize::from(index)) {
            channel.misc.full_porta = false;
        }
    }
}

/// `LMex` event: named Pattern picker groups.
pub const PATTERN_GROUPS: u8 = 208;

/// A version byte, u32 count, then each pattern number and group-name byte count (u16) and its UTF-8 name.
pub fn pattern_groups_event(project: &os_model::Project) -> Event {
    let mut payload = vec![1, 0, 0, 0, 0];
    let mut count = 0u32;
    for pat in &project.patterns {
        let Some(name) = pat.group.as_deref().filter(|name| !name.is_empty()) else { continue };
        let mut n = name.len().min(usize::from(u16::MAX));
        while !name.is_char_boundary(n) {
            n -= 1;
        }
        payload.extend_from_slice(&pat.number.to_le_bytes());
        payload.extend_from_slice(&(n as u16).to_le_bytes());
        payload.extend_from_slice(&name.as_bytes()[..n]);
        count += 1;
    }
    payload[1..5].copy_from_slice(&count.to_le_bytes());
    Event::new(PATTERN_GROUPS, Value::var(payload))
}

pub(crate) fn load_pattern_groups(file: &FlpFile, patterns: &mut Vec<os_model::Pattern>) {
    if !is_lemon(file) {
        return;
    }
    let Some(bytes) = data(file, PATTERN_GROUPS) else { return };
    let [1, a, b, c, d, rest @ ..] = bytes.as_slice() else { return };
    let mut rest = rest;
    let count = u32::from_le_bytes([*a, *b, *c, *d]);
    for _ in 0..count {
        let [a, b, c, d, data @ ..] = rest else { break };
        let pattern = u16::from_le_bytes([*a, *b]);
        let len = usize::from(u16::from_le_bytes([*c, *d]));
        let Some((name, remaining)) = data.split_at_checked(len) else { break };
        rest = remaining;
        let Ok(name) = std::str::from_utf8(name) else { continue };
        if pattern == 0 || name.is_empty() {
            continue;
        }
        if let Some(pat) = patterns.iter_mut().find(|p| p.number == pattern) {
            pat.group = Some(name.to_owned());
        } else {
            patterns.push(os_model::Pattern { number: pattern, group: Some(name.to_owned()), ..Default::default() });
        }
    }
    patterns.sort_by_key(|p| p.number);
}

/// `LMex` event: Lemon SoundFont Player's separate Live and Render resampling choices.
pub const SOUNDFONT_QUALITY: u8 = 209;
/// Lemon Vocoder's contour settings for slots that retain an original Vocodex state.
pub const VOCODER_CONTOUR: u8 = 210;
/// `LMex` event: the measured musical length of rendered or recorded audio clips.
pub const CLIP_TIMELINE_LENGTHS: u8 = 211;
/// `LMex` event: the native arpeggiator template for each channel that uses one.
pub const ARP_TEMPLATES: u8 = 212;
/// Native output routes for hosted mixer slots, keyed by stable object IDs.
pub const EFFECT_OUTPUTS: u8 = 213;
/// MIDI mappings pinned to project objects.
pub const PROJECT_MIDI_LINKS: u8 = 214;
/// Project-owned high-resolution MIDI CC and pitch-bend mappings.
pub const PROJECT_EXPRESSIVE_MIDI_LINKS: u8 = 215;
/// Native Tempo ranges for automation sources, keyed by the same channel number as their links.
pub const AUTOMATION_TEMPO_RANGES: u8 = 216;
/// Native active programs of hosted VST2 parameter-only plug-ins.
pub const VST2_PROGRAMS: u8 = 217;
/// Native pitch ranges for the channel pitch control, in semitones.
pub const CHANNEL_PITCH_RANGES: u8 = 218;
/// Configured MIDI Out controller pages and knob values, keyed by channel index.
pub const MIDI_OUT_CONTROLLERS: u8 = 219;
/// Native automation LFO continuation in project ticks, keyed by stable Playlist clip ID.
pub const AUTOMATION_LFO_CONTINUATION: u8 = 220;
/// `LMex` event: per-track PDC options (adjust recorded audio, delay direct output, bypass mode).
pub const MIXER_PDC: u8 = 221;


pub fn midi_out_controllers_event(project: &os_model::Project) -> Event {
    use os_model::midi_out::{self, Message};

    let mut payload = vec![1];
    for channel in project.channels.iter().filter(|channel| midi_out::is_midi_out(channel)) {
        let Some(pages) = channel.midi_out_controllers.as_deref().filter(|pages| pages.valid()) else { continue };
        let mut record = Vec::new();
        let name = |out: &mut Vec<u8>, text: &str| {
            out.push(text.len() as u8);
            out.extend_from_slice(text.as_bytes());
        };
        for page in &pages.page_names {
            name(&mut record, page);
        }
        record.push(pages.knobs.len() as u8);
        for (&slot, knob) in &pages.knobs {
            let (kind, number) = match knob.message {
                Message::Cc(number) => (0, u16::from(number)),
                Message::Rpn(number) => (1, number),
                Message::Nrpn(number) => (2, number),
                Message::ChannelPressure => (3, 0),
                Message::Note { velocity } => (4, u16::from(velocity)),
            };
            record.extend_from_slice(&[slot, kind, knob.channel.unwrap_or(0xff), u8::from(knob.enabled)]);
            for field in [number, knob.low, knob.high, knob.position] {
                record.extend_from_slice(&field.to_le_bytes());
            }
            name(&mut record, &knob.label);
            name(&mut record, &knob.name);
        }
        payload.extend_from_slice(&channel.index.to_le_bytes());
        payload.extend_from_slice(&(record.len() as u32).to_le_bytes());
        payload.extend_from_slice(&record);
    }
    Event::new(MIDI_OUT_CONTROLLERS, Value::var(payload))
}

fn midi_out_controller_pages(mut bytes: &[u8]) -> Option<os_model::midi_out::Controllers> {
    use os_model::midi_out::{Controllers, Knob, Message};

    fn name(bytes: &mut &[u8]) -> Option<String> {
        let (&len, tail) = bytes.split_first()?;
        let (text, rest) = tail.split_at_checked(usize::from(len))?;
        *bytes = rest;
        Some(std::str::from_utf8(text).ok()?.to_owned())
    }

    let mut page_names = std::array::from_fn(|_| String::new());
    for page in &mut page_names {
        *page = name(&mut bytes)?;
    }
    let (&count, mut bytes) = bytes.split_first()?;
    if usize::from(count) > os_model::midi_out::KNOB_COUNT {
        return None;
    }
    let mut knobs = std::collections::BTreeMap::new();
    for _ in 0..count {
        let (head, rest) = bytes.split_at_checked(12)?;
        bytes = rest;
        let field = |offset| u16::from_le_bytes([head[offset], head[offset + 1]]);
        let number = field(4);
        let message = match head[1] {
            0 => Message::Cc(u8::try_from(number).ok()?),
            1 => Message::Rpn(number),
            2 => Message::Nrpn(number),
            3 if number == 0 => Message::ChannelPressure,
            4 => Message::Note { velocity: u8::try_from(number).ok()? },
            _ => return None,
        };
        if head[3] > 1 {
            return None;
        }
        let knob = Knob {
            message, channel: (head[2] != 0xff).then_some(head[2]), enabled: head[3] != 0,
            low: field(6), high: field(8), position: field(10),
            label: name(&mut bytes)?, name: name(&mut bytes)?,
        };
        if knobs.insert(head[0], knob).is_some() {
            return None;
        }
    }
    let pages = Controllers { page_names, knobs };
    (bytes.is_empty() && pages.valid()).then_some(pages)
}

pub(crate) fn load_midi_out_controllers(file: &FlpFile, channels: &mut [os_model::Channel]) {
    if !is_lemon(file) {
        return;
    }
    let Some(bytes) = data(file, MIDI_OUT_CONTROLLERS) else { return };
    let Some((&1, mut rows)) = bytes.split_first() else { return };
    while let Some((head, data)) = rows.split_at_checked(6) {
        let index = u16::from_le_bytes([head[0], head[1]]);
        let size = u32::from_le_bytes([head[2], head[3], head[4], head[5]]) as usize;
        let Some((record, next)) = data.split_at_checked(size) else { break };
        rows = next;
        let Some(channel) = channels.iter_mut().find(|ch| ch.index == index && os_model::midi_out::is_midi_out(ch)) else { continue };
        if let Some(pages) = midi_out_controller_pages(record) {
            channel.midi_out_controllers = Some(Box::new(pages));
        }
    }
}

/// Version 1 followed by pairs of channel index (u16) and pitch range (u8).
pub fn channel_pitch_ranges_event(project: &os_model::Project) -> Event {
    let mut payload = vec![1];
    for channel in &project.channels {
        let range = channel.misc.pitch_range;
        if range == 2 || !(1..=48).contains(&range) {
            continue;
        }
        payload.extend_from_slice(&channel.index.to_le_bytes());
        payload.push(range);
    }
    Event::new(CHANNEL_PITCH_RANGES, Value::var(payload))
}

pub(crate) fn load_channel_pitch_ranges(file: &FlpFile, channels: &mut [os_model::Channel]) {
    if !is_lemon(file) {
        return;
    }
    let Some(bytes) = data(file, CHANNEL_PITCH_RANGES) else { return };
    let [1, rows @ ..] = bytes.as_slice() else { return };
    if rows.len() % 3 != 0 {
        return;
    }
    for row in rows.chunks_exact(3) {
        let index = u16::from_le_bytes([row[0], row[1]]);
        let range = row[2];
        if (1..=48).contains(&range) {
            if let Some(channel) = channels.iter_mut().find(|channel| channel.index == index) {
                channel.misc.pitch_range = range;
            }
        }
    }
}

/// Version 1 followed by channel (u16), minimum and maximum thousandths of a BPM (i32).
pub fn automation_tempo_ranges_event(project: &os_model::Project) -> Event {
    let mut payload = vec![1];
    for automation in &project.automations {
        if automation.tempo_range == os_model::TempoRange::LEGACY {
            continue;
        }
        let (min, max) = automation.tempo_range.bounds();
        payload.extend_from_slice(&automation.channel.to_le_bytes());
        payload.extend_from_slice(&min.to_le_bytes());
        payload.extend_from_slice(&max.to_le_bytes());
    }
    Event::new(AUTOMATION_TEMPO_RANGES, Value::var(payload))
}

pub(crate) fn load_automation_tempo_ranges(file: &FlpFile, automations: &mut [os_model::Automation]) {
    if !is_lemon(file) {
        return;
    }
    let Some(bytes) = data(file, AUTOMATION_TEMPO_RANGES) else { return };
    let Some((&1, rows)) = bytes.split_first() else { return };
    for row in rows.chunks_exact(10) {
        let channel = u16::from_le_bytes(row[..2].try_into().unwrap());
        let min = i32::from_le_bytes(row[2..6].try_into().unwrap());
        let max = i32::from_le_bytes(row[6..].try_into().unwrap());
        if let (Some(automation), Some(range)) = (
            automations.iter_mut().find(|automation| automation.channel == channel),
            os_model::TempoRange::new(min, max),
        ) {
            automation.tempo_range = range;
        }
    }
}


/// A version byte, u32 count, and then one u16 channel row plus one template ID per entry.
pub fn arp_templates_event(project: &os_model::Project) -> Event {
    let mut payload = vec![1, 0, 0, 0, 0];
    let mut count = 0u32;
    for (row, channel) in project.channels.iter().enumerate() {
        let (Ok(row), Some(template)) = (u16::try_from(row), channel.misc.arp.template) else { continue };
        payload.extend_from_slice(&row.to_le_bytes());
        payload.push(template as u8);
        count += 1;
    }
    payload[1..5].copy_from_slice(&count.to_le_bytes());
    Event::new(ARP_TEMPLATES, Value::var(payload))
}

pub(crate) fn load_arp_templates(file: &FlpFile, channels: &mut [os_model::Channel]) {
    if !is_lemon(file) {
        return;
    }
    let Some(bytes) = data(file, ARP_TEMPLATES) else { return };
    let [1, a, b, c, d, rows @ ..] = bytes.as_slice() else { return };
    let count = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
    for entry in rows.chunks_exact(3).take(count) {
        let row = usize::from(u16::from_le_bytes([entry[0], entry[1]]));
        if let (Some(channel), Some(template)) = (channels.get_mut(row), os_model::arp_templates::Template::from_id(entry[2])) {
            channel.misc.arp.template = Some(template);
        }
    }
}

/// Whether `file` is a `.lemon` file (its first chunk is `LMhd`).
pub fn is_lemon(file: &FlpFile) -> bool {
    file.chunks.first().is_some_and(|c| c.tag == HEADER)
}

/// The `.lemon` format version, `None` for an FLP.
pub fn version(file: &FlpFile) -> Option<u16> {
    let c = file.chunks.first().filter(|c| c.tag == HEADER)?;
    match &c.body {
        ChunkBody::Raw(raw) => Some(u16::from_le_bytes(raw.get(..2)?.try_into().ok()?)),
        _ => None,
    }
}

/// The `LMex` events, in file order (none for an FLP or a file without them).
pub fn events(file: &FlpFile) -> Result<Vec<Event>, ReadError> {
    let mut out = Vec::new();
    for c in file.chunks.iter().filter(|c| c.tag == EXTRA) {
        if let ChunkBody::Raw(raw) = &c.body {
            // Lemon events follow the ID ranges only: the FLP's size exceptions are the original's.
            for e in EventReader::new(raw, 0).ranges_only() {
                out.push(e?.1);
            }
        }
    }
    Ok(out)
}

/// The payload of the last `LMex` event with `id`, if the file has one.
pub fn data(file: &FlpFile, id: u8) -> Option<Vec<u8>> {
    let e = events(file).ok()?.into_iter().rev().find(|e| e.id == id)?;
    Some(e.data()?.to_vec())
}

/// Makes `file` a `.lemon` file: an `LMhd` chunk first and one `LMex` chunk last holding the updated events.
/// Preserve newer headers and event layouts from a file that this writer can otherwise open.
pub fn to_lemon(file: &mut FlpFile, extra: &[Event]) -> Result<(), ReadError> {
    let mut kept = events(file)?;
    let updates: Vec<_> = extra.iter().filter(|new| {
        kept.iter().rev().find(|old| old.id == new.id).is_none_or(|old| !newer_layout(old, new))
    }).collect();
    kept.retain(|old| !updates.iter().any(|new| new.id == old.id && !newer_layout(old, new)));
    kept.extend(updates.into_iter().cloned());
    let mut header = match file.chunks.first() {
        Some(Chunk { tag, body: ChunkBody::Raw(raw) }) if *tag == HEADER => raw.clone(),
        _ => Vec::new(),
    };
    if version(file).is_none_or(|n| n <= VERSION) {
        header.resize(header.len().max(4), 0);
        header[..2].copy_from_slice(&VERSION.to_le_bytes());
    }
    file.chunks.retain(|c| c.tag != HEADER && c.tag != EXTRA);
    file.chunks.insert(0, Chunk { tag: HEADER, body: ChunkBody::Raw(header) });
    let mut raw = Vec::new();
    for e in &kept {
        e.encode_into(&mut raw);
    }
    file.chunks.push(Chunk { tag: EXTRA, body: ChunkBody::Raw(raw) });
    Ok(())
}

/// Apart from the saved-by string, a Lemon extension record starts with its layout version.
fn newer_layout(old: &Event, new: &Event) -> bool {
    old.id != SAVED_BY && old.data().and_then(|d| d.first()).zip(new.data().and_then(|d| d.first()))
        .is_some_and(|(old, new)| old > new)
}

/// Makes `file` a plain FLP: Lemon Studio's chunks are dropped.
pub fn to_flp(file: &mut FlpFile) {
    file.chunks.retain(|c| c.tag != HEADER && c.tag != EXTRA);
}

/// The `SAVED_BY` event for `text`.
pub fn saved_by(text: &str) -> Event {
    Event::new(SAVED_BY, Value::var(text.as_bytes()))
}

/// The text of the `SAVED_BY` event, if the file has one.
pub fn saved_by_text(file: &FlpFile) -> Option<String> {
    String::from_utf8(data(file, SAVED_BY)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flp() -> FlpFile {
        let mut b = Vec::new();
        b.extend_from_slice(b"FLhd");
        b.extend_from_slice(&6u32.to_le_bytes());
        b.extend_from_slice(&[0, 0, 0, 0, 96, 0]);
        b.extend_from_slice(b"FLdt");
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&[64, 0x8c, 0x00]);
        FlpFile::parse(&b).unwrap()
    }

    /// A file becomes .lemon and back to the same FLP; the version and the saved-by text read back; unknown Lemon
    /// events are kept and a known one is replaced.
    #[test]
    fn lemon_and_back() {
        let plain = flp();
        let mut f = plain.clone();
        assert!(!is_lemon(&f) && version(&f).is_none());
        let unknown = Event::new(230, Value::var([1, 2, 3]));
        to_lemon(&mut f, &[saved_by("Lemon Studio 0.1"), unknown.clone()]).unwrap();
        let bytes = f.to_bytes().unwrap();
        assert_eq!(&bytes[..4], b"LMhd");
        let back = FlpFile::parse(&bytes).unwrap();
        assert!(is_lemon(&back));
        assert_eq!(version(&back), Some(VERSION));
        assert_eq!(saved_by_text(&back).as_deref(), Some("Lemon Studio 0.1"));
        assert_eq!(back.header().and_then(|h| h.ppq()), Some(96), "the FLP chunks read as before");
        let mut again = back.clone();
        to_lemon(&mut again, &[saved_by("Lemon Studio 0.2")]).unwrap();
        let ids: Vec<(u8, Vec<u8>)> = events(&again).unwrap().iter().map(|e| (e.id, e.data().unwrap().to_vec())).collect();
        assert_eq!(ids, vec![(230, vec![1, 2, 3]), (SAVED_BY, b"Lemon Studio 0.2".to_vec())]);
        assert_eq!(again.chunks.iter().filter(|c| c.tag == EXTRA).count(), 1);
        to_flp(&mut again);
        assert_eq!(again.to_bytes().unwrap(), plain.to_bytes().unwrap());
    }

    #[test]
    fn arpeggio_sequences_round_trip_over_legacy_chords() {
        use os_model::arp_templates::Template;
        let mut project = crate::project::load(&flp()).unwrap();
        project.channels[0].kind = os_model::ChannelKind::Sampler;
        let arp = &mut project.channels[0].misc.arp;
        arp.chord = 7;
        arp.template = Some(Template::MinorTurn);
        let mut file = crate::project::create(&project).unwrap();
        let unknown = Event::new(230, Value::var([3, 5, 8]));
        to_lemon(&mut file, &[unknown, arp_templates_event(&project)]).unwrap();
        let mut file = FlpFile::parse(&file.to_bytes().unwrap()).unwrap();
        let arp = crate::project::load(&file).unwrap().channels[0].misc.arp;
        assert_eq!((arp.chord, arp.template), (7, Some(Template::MinorTurn)));

        project.channels[0].misc.arp.template = None;
        to_lemon(&mut file, &[arp_templates_event(&project)]).unwrap();
        assert_eq!(data(&file, 230), Some(vec![3, 5, 8]));
        let arp = crate::project::load(&file).unwrap().channels[0].misc.arp;
        assert_eq!((arp.chord, arp.template), (7, None));
        to_flp(&mut file);
        let arp = crate::project::load(&file).unwrap().channels[0].misc.arp;
        assert_eq!((arp.chord, arp.template), (7, None));
    }
}
