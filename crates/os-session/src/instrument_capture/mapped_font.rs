// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Read the reversible subset of SoundFont used by Lemon's instrument authoring tools.

use std::{fs::File, io::Read, path::Path, sync::Arc};

use lemon_soundfont::sf2::{Font, Modulator, SampleHeader, g};

use super::{EmbeddedSource, Mapping, Signals, ZoneTone, MAX_BANK_BYTES, MAX_MAPPED_FRAMES, MAX_MAPPED_ZONES};

/// Read only banks whose pitch, velocity, tone, loops, and stereo audio can be preserved on export.
pub fn read_map(path: &Path) -> Result<Vec<Mapping>, String> {
    read_map_in(path, &Signals::default())
}

pub(super) fn read_map_in(path: &Path, signals: &Signals) -> Result<Vec<Mapping>, String> {
    signals.check()?;
    let io_error = |error| format!("Could not read {}: {error}", path.display());
    let mut source = File::open(path).map_err(io_error)?.take(MAX_BANK_BYTES as u64 + 1);
    let mut bytes = Vec::new();
    let mut block = [0; 64 * 1024];
    loop {
        signals.check()?;
        let count = source.read(&mut block).map_err(io_error)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&block[..count]);
    }
    if bytes.len() > MAX_BANK_BYTES {
        return Err("This SoundFont exceeds the instrument editor's audio budget".into());
    }
    let font = Font::parse(&bytes)?;
    drop(bytes);
    signals.check()?;
    let mappings = compatible_map(path, &font, signals);
    signals.check()?;
    mappings.ok_or_else(|| "Choose a SoundFont made with Lemon Studio's instrument authoring tools".into())
}

fn compatible_map(path: &Path, font: &Font, signals: &Signals) -> Option<Vec<Mapping>> {
    if font.round_robin.is_none() {
        let [preset] = font.presets.as_slice() else { return None };
        let [preset_zone] = preset.zones.as_slice() else { return None };
        if font.instruments.len() != 1 || preset.bank != 0 || preset.program != 0 || preset.global.is_some()
            || !preset_zone.mods.is_empty() || preset_zone.gens != [(g::INSTRUMENT as u16, 0)]
        {
            return None;
        }
    }
    let instrument = font.instruments.first()?;

    let layered = instrument.global.is_some();
    if let Some(global) = &instrument.global {
        let expected = [(0x0502, g::ATTENUATION), (0x0102, g::FILTER_FC)].map(|(src, dest)| {
            Modulator { src, dest: dest as u16, amount: 0, amt_src: 0, transform: 0 }
        });
        if !global.gens.is_empty() || global.mods != expected {
            return None;
        }
    }
    let count = instrument.zones.len();
    if count % 2 != 0 || !(1..=MAX_MAPPED_ZONES).contains(&(count / 2)) || font.samples.len() != count {
        return None;
    }

    let mut result = Vec::with_capacity(count / 2);
    let mut offset = 0usize;
    let mut frames = 0usize;
    for (i, (pair, samples)) in instrument.zones.chunks_exact(2).zip(font.samples.chunks_exact(2)).enumerate() {
        signals.check().ok()?;
        let [left, right] = samples else { return None };
        let root = left.root;
        let rate = left.rate;
        if left.kind != 4 || right.kind != 2 || root != right.root || rate == 0 || rate != right.rate {
            return None;
        }
        let length = left.end.checked_sub(left.start)? as usize;
        if length == 0 || right.end.checked_sub(right.start)? as usize != length {
            return None;
        }
        frames += length;
        if frames > MAX_MAPPED_FRAMES {
            return None;
        }

        let [low, high] = pair[0].gens.first().filter(|(id, _)| *id == g::KEY_RANGE as u16)?.1.to_le_bytes();
        let velocity = if layered {
            pair[0].gens.get(1).filter(|(id, _)| *id == g::VEL_RANGE as u16)?.1.to_le_bytes()
        } else {
            [0, 127]
        };
        let amount = |side: usize, op: usize| pair[side].gens.iter().find(|(id, _)| *id == op as u16).map(|(_, value)| *value);
        let pan = i32::from(amount(0, g::PAN)?) + i32::from(amount(1, g::PAN)?);
        let tone = ZoneTone {
            attenuation_cb: u16::try_from(amount(0, g::ATTENUATION).unwrap_or_default()).ok()?,
            pan: (pan / 10) as i16,
            fine_cents: amount(0, g::FINE_TUNE).unwrap_or_default(),
        };
        // The two hard-panned sources shift together, with one side held at an end of the pan range.
        // Their pan amounts therefore sum to ten times the authored percentage.
        tone.validate().ok()?;
        let sustain = pair[0].gens.contains(&(g::SAMPLE_MODES as u16, 3));
        let loop_frames = loop_range(left, sustain)?;
        for (side, (zone, sample)) in pair.iter().zip(samples).enumerate() {
            if !zone.mods.is_empty() || sample.correction != 0 || sample.start as usize != offset || loop_range(sample, sustain)? != loop_frames {
                return None;
            }
            let side_label = if side == 0 { "L" } else { "R" };
            if sample.name != format!("K{root} V{} {side_label}", velocity[0])
                && (layered || sample.name != format!("Key {root} {side_label}"))
            {
                return None;
            }
            let end = sample.end as usize;
            offset = end.checked_add(46)?;
            if font.data.get(end..offset)?.iter().any(|&x| x != 0)
                || font.data.get(sample.start as usize..end)?.contains(&i16::MIN)
            {
                return None;
            }
            let mut expected = vec![(g::KEY_RANGE as u16, i16::from_le_bytes([low, high]))];
            if layered {
                expected.push((g::VEL_RANGE as u16, i16::from_le_bytes(velocity)));
            }
            expected.extend(tone.generators(side));
            if let Some([start, _]) = loop_frames {
                expected.push((g::VOLENV_RELEASE as u16, super::capture_font::loop_release(low, root, rate, length as u32, start, tone.fine_cents)));
                expected.push((g::SAMPLE_MODES as u16, 3));
            }
            expected.push((g::SAMPLE_ID as u16, (i * 2 + side) as i16));
            if zone.gens != expected {
                return None;
            }
        }
        let embedded = EmbeddedSource {
            pcm: Arc::clone(&font.data), starts: [left.start as usize, right.start as usize], frames: length, rate, zone: i,
        };
        let cycle_group = font.round_robin.as_ref().and_then(|cycle| {
            cycle.groups.iter().find(|group| group.zones.binary_search(&i).is_ok()).map(|group| group.id)
        }).unwrap_or_default();
        let mapping = Mapping { path: path.into(), low, high, root, velocity, loop_frames, cycle_group, tone, embedded: Some(embedded) };
        mapping.validate().ok()?;
        result.push(mapping);
    }
    (offset == font.data.len() && layered == result.iter().any(|zone| zone.velocity != [0, 127])).then_some(result)
}

fn loop_range(sample: &SampleHeader, sustain: bool) -> Option<Option<[u32; 2]>> {
    if !sustain {
        return ((sample.loop_start, sample.loop_end) == (sample.start, sample.end)).then_some(None);
    }
    if sample.loop_end > sample.end || sample.loop_start >= sample.loop_end {
        return None;
    }
    Some(Some([sample.loop_start.checked_sub(sample.start)?, sample.loop_end.checked_sub(sample.start)?]))
}
