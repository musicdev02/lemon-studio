// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The SoundFont produced by Create instrument. Rooted key and velocity zones with optional cycling.

use lemon_soundfont::sf2::{MAX_CYCLE_GROUPS, ROUND_ROBIN_GROUPS_PREFIX, ROUND_ROBIN_PREFIX, g, round_robin_programs};

use super::instrument_capture::ZoneTone;

pub(super) struct Zone {
    pub low: u8,
    pub high: u8,
    pub root: u8,
    pub rate: u32,
    pub loop_frames: Option<[u32; 2]>,
    pub velocity: [u8; 2],
    pub cycle_group: u8,
    pub tone: ZoneTone,
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}

/// A 16-bit stereo SF2. Two panned sample zones share each pitch range and root.
pub(super) fn encode(name: &str, zones: &[Zone]) -> Result<Vec<u8>, String> {
    let peak = zones.iter().flat_map(|z| z.left.iter().chain(&z.right)).fold(1.0f32, |p, x| p.max(x.abs()));

    let mut info = b"INFO".to_vec();
    chunk(&mut info, b"ifil", &[2, 0, 1, 0]);
    chunk(&mut info, b"isng", b"EMU8000\0");
    let mut bank_name = label(name).to_vec();
    bank_name.resize(bank_name.iter().position(|&n| n == 0).unwrap_or(bank_name.len()) + 1, 0);
    // SF2's INFO strings count their zero padding in the chunk size.
    if bank_name.len() % 2 != 0 {
        bank_name.push(0);
    }
    chunk(&mut info, b"INAM", &bank_name);

    let mut grouped = [(); MAX_CYCLE_GROUPS as usize].map(|_| Vec::new());
    for (i, zone) in zones.iter().enumerate().filter(|(_, zone)| zone.cycle_group != 0) {
        grouped[usize::from(zone.cycle_group - 1)].push(i);
    }
    let groups: Vec<_> = grouped.iter().enumerate().filter(|(_, indices)| !indices.is_empty()).collect();
    let selections = round_robin_programs(&groups.iter().map(|(_, indices)| indices.as_slice()).collect::<Vec<_>>());
    if !groups.is_empty() {
        let join = |indices: &[usize]| indices.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
        let mut comment = if let [(0, indices)] = groups.as_slice() {
            format!("{ROUND_ROBIN_PREFIX}{}", join(indices))
        } else {
            let definitions = groups.iter().map(|(group, indices)| format!("{}:{}", group + 1, join(indices))).collect::<Vec<_>>().join(";");
            format!("{ROUND_ROBIN_GROUPS_PREFIX}{definitions}")
        }.into_bytes();
        comment.push(0);
        if comment.len() % 2 != 0 { comment.push(0); }
        chunk(&mut info, b"ICMT", &comment);
    }

    let mut sample_data = Vec::new();
    let mut headers = Vec::new();
    let mut local_generators = Vec::with_capacity(zones.len() * 2);
    let layered = zones.iter().any(|zone| zone.velocity != [0, 127]);
    let mut offset = 0;
    for (n, zone) in zones.iter().enumerate() {
        for (side, samples) in [&zone.left, &zone.right].into_iter().enumerate() {
            let index = (n * 2 + side) as u16;
            let end = offset + samples.len() as u32;
            let [loop_start, loop_end] = zone.loop_frames.map_or([offset, end], |[a, b]| [offset + a, offset + b]);
            headers.extend(label(&format!("K{} V{} {}", zone.root, zone.velocity[0], if side == 0 { "L" } else { "R" })));
            for value in [offset, end, loop_start, loop_end, zone.rate] {
                headers.extend(value.to_le_bytes());
            }
            headers.extend([zone.root, 0]);
            headers.extend((index ^ 1).to_le_bytes());
            headers.extend((if side == 0 { 4u16 } else { 2u16 }).to_le_bytes());
            for sample in samples {
                sample_data.extend(((*sample / peak * f32::from(i16::MAX)).round() as i16).to_le_bytes());
            }
            // SF2 sample data has at least 46 zero frames after each sample.
            sample_data.extend([0; 92]);
            offset = end + 46;

            let mut generators = Vec::new();
            let range = u16::from_le_bytes([zone.low, zone.high]);
            word(&mut generators, g::KEY_RANGE as u16, range);
            if layered {
                word(&mut generators, g::VEL_RANGE as u16, u16::from_le_bytes(zone.velocity));
            }
            for (operator, amount) in zone.tone.generators(side) {
                word(&mut generators, operator, amount as u16);
            }
            if let Some([start, _]) = zone.loop_frames {
                // The remainder of the sample plays past the loop end after note-off. SF2's release time
                // is a 96 dB fall, so leave enough time for the tail to be heard at the lowest key.
                let release = loop_release(zone.low, zone.root, zone.rate, samples.len() as u32, start, zone.tone.fine_cents);
                word(&mut generators, g::VOLENV_RELEASE as u16, release as u16);
                word(&mut generators, g::SAMPLE_MODES as u16, 3);
            }
            word(&mut generators, g::SAMPLE_ID as u16, index);
            local_generators.push(generators);
        }
    }
    headers.extend(label("EOS"));
    headers.extend([0; 26]);
    let mut sample_list = b"sdta".to_vec();
    chunk(&mut sample_list, b"smpl", &sample_data);

    let mut instrument = Vec::new();
    let mut bags = Vec::new();
    let mut generators = Vec::new();
    let mut modulators = Vec::new();
    // Instrument 0 holds every authored zone for reopening the editor. Public programs use
    // ordinary instruments that link one take from each group.
    let alternates = selections.iter().filter(|_| !groups.is_empty()).map(Some);
    for selected in std::iter::once(None).chain(alternates) {
        instrument.extend(label(name));
        instrument.extend(((bags.len() / 4) as u16).to_le_bytes());
        if layered {
            // Captured layers already carry any velocity-dependent level and timbre.
            word(&mut bags, generator_index(&generators)?, (modulators.len() / 10) as u16);
            for (source, target) in [(0x0502, g::ATTENUATION), (0x0102, g::FILTER_FC)] {
                word(&mut modulators, source, target as u16);
                modulators.extend([0; 6]);
            }
        }
        for (index, local) in local_generators.iter().enumerate() {
            if selected.is_none_or(|active| zones[index / 2].cycle_group == 0 || active.contains(&(index / 2))) {
                word(&mut bags, generator_index(&generators)?, (modulators.len() / 10) as u16);
                generators.extend_from_slice(local);
            }
        }
    }
    instrument.extend(label("EOI"));
    instrument.extend(((bags.len() / 4) as u16).to_le_bytes());
    word(&mut bags, generator_index(&generators)?, (modulators.len() / 10) as u16);
    word(&mut generators, 0, 0);
    modulators.extend([0; 10]);

    let mut preset = Vec::new();
    let mut preset_bags = Vec::new();
    let mut preset_generators = Vec::new();
    let programs = selections.len() as u16;
    for program in 0..=programs {
        let terminal = program == programs;
        let preset_name = match program {
            0 => name.to_owned(),
            _ if terminal => "EOP".into(),
            _ => format!("Alternative {}", program + 1),
        };
        preset.extend(label(&preset_name));
        word(&mut preset, if terminal { 0 } else { program }, 0);
        preset.extend(program.to_le_bytes());
        preset.extend([0; 12]);
        word(&mut preset_bags, program, 0);
        let selected_instrument = if groups.is_empty() { 0 } else { program + 1 };
        if !terminal {
            word(&mut preset_generators, g::INSTRUMENT as u16, selected_instrument);
        }
    }
    word(&mut preset_generators, 0, 0);

    let mut tables = b"pdta".to_vec();
    for (tag, data) in [
        (b"phdr", preset.as_slice()), (b"pbag", &preset_bags), (b"pmod", &[0; 10]),
        (b"pgen", &preset_generators), (b"inst", &instrument), (b"ibag", &bags), (b"imod", &modulators),
        (b"igen", &generators), (b"shdr", &headers),
    ] {
        chunk(&mut tables, tag, data);
    }
    let mut contents = b"sfbk".to_vec();
    for list in [info, sample_list, tables] {
        chunk(&mut contents, b"LIST", &list);
    }
    let mut font = Vec::new();
    chunk(&mut font, b"RIFF", &contents);
    Ok(font)
}

fn generator_index(generators: &[u8]) -> Result<u16, String> {
    u16::try_from(generators.len() / 4).map_err(|_| "This SoundFont has too many zone generators. Reduce the number of zones or cycle takes.".into())
}

pub(super) fn loop_release(low: u8, root: u8, rate: u32, frames: u32, start: u32, fine_cents: i16) -> i16 {
    let semitones = f64::from(low) - f64::from(root) + f64::from(fine_cents) / 100.0;
    let pitch = 2.0f64.powf(semitones / 12.0);
    let seconds = f64::from(frames - start) / (f64::from(rate) * pitch);
    (1200.0 * (seconds * 8.0).log2()).round().clamp(-12000.0, 8000.0) as i16
}

fn word(buffer: &mut Vec<u8>, first: u16, second: u16) {
    buffer.extend(first.to_le_bytes());
    buffer.extend(second.to_le_bytes());
}

fn chunk(buffer: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
    buffer.extend(tag);
    buffer.extend((body.len() as u32).to_le_bytes());
    buffer.extend(body);
    if body.len() % 2 != 0 {
        buffer.push(0);
    }
}

fn label(value: &str) -> [u8; 20] {
    let mut label = [0; 20];
    for (byte, ch) in label[..19].iter_mut().zip(value.chars()) {
        *byte = u8::try_from(ch).ok().filter(|b| *b >= 32).unwrap_or(b'_');
    }
    label
}
