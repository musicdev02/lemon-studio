// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The SoundFont produced by Create instrument. One preset with rooted key and velocity zones.

use lemon_soundfont::sf2::g;

pub(super) struct Zone {
    pub low: u8,
    pub high: u8,
    pub root: u8,
    pub rate: u32,
    pub loop_frames: Option<[u32; 2]>,
    pub velocity: [u8; 2],
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}

/// A 16-bit stereo SF2. Two panned sample zones share each pitch range and root.
pub(super) fn encode(name: &str, zones: &[Zone]) -> Vec<u8> {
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

    let mut sample_data = Vec::new();
    let mut headers = Vec::new();
    let mut bags = Vec::new();
    let mut generators = Vec::new();
    let mut modulators = Vec::new();
    let layered = zones.iter().any(|zone| zone.velocity != [0, 127]);
    if layered {
        // Globally replace the standard velocity-dependent attenuation and filter modulators.
        // The source's captured layers already contain these changes in level and timbre.
        word(&mut bags, 0, 0);
        for (source, target) in [(0x0502, g::ATTENUATION), (0x0102, g::FILTER_FC)] {
            word(&mut modulators, source, target as u16);
            modulators.extend([0; 6]);
        }
    }
    let mod_count = (modulators.len() / 10) as u16;
    modulators.extend([0; 10]);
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

            word(&mut bags, (generators.len() / 4) as u16, mod_count);
            let range = u16::from_le_bytes([zone.low, zone.high]);
            word(&mut generators, g::KEY_RANGE as u16, range);
            if layered {
                word(&mut generators, g::VEL_RANGE as u16, u16::from_le_bytes(zone.velocity));
            }
            word(&mut generators, g::PAN as u16, if side == 0 { -500i16 as u16 } else { 500 });
            if let Some([start, _]) = zone.loop_frames {
                // The remainder of the sample plays past the loop end after note-off. SF2's release time
                // is a 96 dB fall, so leave enough time for the tail to be heard at the lowest key.
                let release = loop_release(zone.low, zone.root, zone.rate, samples.len() as u32, start);
                word(&mut generators, g::VOLENV_RELEASE as u16, release as u16);
                word(&mut generators, g::SAMPLE_MODES as u16, 3);
            }
            word(&mut generators, g::SAMPLE_ID as u16, index);
        }
    }
    let terminal_bag = (bags.len() / 4) as u16;
    word(&mut bags, (generators.len() / 4) as u16, mod_count);
    word(&mut generators, 0, 0);
    headers.extend(label("EOS"));
    headers.extend([0; 26]);

    let mut sample_list = b"sdta".to_vec();
    chunk(&mut sample_list, b"smpl", &sample_data);
    let mut instrument = label(name).to_vec();
    instrument.extend(0u16.to_le_bytes());
    instrument.extend(label("EOI"));
    instrument.extend(terminal_bag.to_le_bytes());
    let mut preset = Vec::new();
    for (name, bag) in [(name, 0u16), ("EOP", 1)] {
        preset.extend(label(name));
        word(&mut preset, 0, 0); // program and bank
        preset.extend(bag.to_le_bytes());
        preset.extend([0; 12]);
    }
    let mut preset_generators = Vec::new();
    word(&mut preset_generators, g::INSTRUMENT as u16, 0);
    word(&mut preset_generators, 0, 0);

    let mut tables = b"pdta".to_vec();
    for (tag, data) in [
        (b"phdr", preset.as_slice()), (b"pbag", &[0, 0, 0, 0, 1, 0, 0, 0]), (b"pmod", &[0; 10]),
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
    font
}

pub(super) fn loop_release(low: u8, root: u8, rate: u32, frames: u32, start: u32) -> i16 {
    let pitch = 2.0f64.powf((f64::from(low) - f64::from(root)) / 12.0);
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
