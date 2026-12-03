// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Fit single-cycle magnitude spectra into Smith's existing Impulse and alternate Decay maps.

use std::path::Path;

use citrus::edit::{channel_harmonics, sample_harmonics};
use os_dsp::curve::{Curve, Point};
use os_engine::sample::{self, Sample};

use crate::state::{flat_map, State, DEC, MORPH, M_DECAY, M_IMPULSE, RICH, SEED1};
use crate::synth::line_position;

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CYCLE_FRAMES: usize = 16_384;
const RICHNESS: i32 = 6;
const HARMONICS: usize = (1 << (RICHNESS - 1)) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CycleImport {
    Impulse,
    /// The left channel supplies the initial spectrum and the right channel supplies the held spectrum.
    Transition,
}

pub fn load(state: &mut State, path: &Path, mode: CycleImport) -> Result<String, String> {
    let info = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !info.is_file() || info.len() > MAX_FILE_BYTES {
        return Err("Choose a single-cycle audio file under 8 MiB".into());
    }
    let sample = sample::load_shared(path).map_err(|error| error.to_string())?;
    resynthesize(state, &sample, mode).map_err(str::to_owned)?;
    Ok(path.file_stem().unwrap_or(path.as_os_str()).to_string_lossy().into_owned())
}

fn resynthesize(state: &mut State, cycle: &Sample, mode: CycleImport) -> Result<(), &'static str> {
    if !(3..=MAX_CYCLE_FRAMES).contains(&cycle.frames()) {
        return Err("A single cycle must contain 3 to 16,384 frames");
    }
    let transition = mode == CycleImport::Transition;
    let left = if transition { channel_harmonics(&cycle.left, HARMONICS) } else { sample_harmonics(cycle, HARMONICS) };
    let impulse = spectrum_map(left, state.natural_scale).ok_or(if transition {
        "No harmonics found in the left channel"
    } else {
        "No harmonics found in that cycle"
    })?;
    if transition {
        let held = channel_harmonics(&cycle.right, HARMONICS);
        state.finals[M_DECAY] = spectrum_map(held, state.natural_scale).ok_or("No harmonics found in the right channel")?;
        state.combs[M_DECAY] = 0;
        state.alt_decay = true;
        // Give the change time to be heard, even when the old patch had decay disabled.
        state.ints[DEC] = 2_800;
    }

    // The initial partials are uniform. The maps supply their shape.
    state.ints[RICH] = RICHNESS;
    state.ints[SEED1] = 0;
    state.ints[MORPH] = 0;
    state.combs[M_IMPULSE] = 0;
    state.finals[M_IMPULSE] = impulse;
    Ok(())
}

fn spectrum_map(spectrum: Option<(Vec<f32>, Vec<f32>)>, natural_scale: bool) -> Option<Curve> {
    let (levels, _) = spectrum?;
    if !levels.iter().any(|&magnitude| magnitude > 0.0) {
        return None;
    }
    let mut curve = flat_map(0.0);
    let mut previous = 0.0;
    curve.points = levels.into_iter().enumerate().map(|(bin, magnitude)| {
        let position = line_position((bin + 1) as f64, natural_scale);
        // Invert the Impulse map's amplitude law: ((3 ^ (2 level)) - 1) / 2.
        let level = if magnitude < 0.0001 { 0.0 } else { (2.0 * magnitude).ln_1p() / (2.0 * 3.0f32.ln()) };
        let dist = position - previous;
        previous = position;
        Point { dist, level, ..Point::default() }
    }).collect();
    curve.points.push(Point { dist: 1.0 - previous, ..Point::default() });
    curve.keep_sytrus();

    Some(curve)
}
