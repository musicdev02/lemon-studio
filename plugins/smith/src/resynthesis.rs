// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Fit a single-cycle magnitude spectrum into Smith's existing Impulse map.

use std::path::Path;

use os_dsp::curve::Point;
use os_engine::sample::{self, Sample};

use crate::state::{flat_map, State, MORPH, M_IMPULSE, RICH, SEED1};
use crate::synth::line_position;

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CYCLE_FRAMES: usize = 16_384;
const RICHNESS: i32 = 6;
const HARMONICS: usize = (1 << (RICHNESS - 1)) - 1;

pub fn load(state: &mut State, path: &Path) -> Result<String, String> {
    let info = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !info.is_file() || info.len() > MAX_FILE_BYTES {
        return Err("Choose a single-cycle audio file under 8 MiB".into());
    }
    let sample = sample::load_shared(path).map_err(|error| error.to_string())?;
    resynthesize(state, &sample).map_err(str::to_owned)?;
    Ok(path.file_stem().unwrap_or(path.as_os_str()).to_string_lossy().into_owned())
}

fn resynthesize(state: &mut State, cycle: &Sample) -> Result<(), &'static str> {
    if !(3..=MAX_CYCLE_FRAMES).contains(&cycle.frames()) {
        return Err("A single cycle must contain 3 to 16,384 frames");
    }
    let (levels, _) = citrus::edit::sample_harmonics(cycle, HARMONICS).ok_or("A cycle needs at least three frames")?;
    if !levels.iter().any(|&magnitude| magnitude > 0.0) {
        return Err("No harmonics found in that cycle");
    }

    let mut curve = flat_map(0.0);
    let mut previous = 0.0;
    curve.points = levels.into_iter().enumerate().map(|(bin, magnitude)| {
        let position = line_position((bin + 1) as f64, state.natural_scale);
        // Invert the Impulse map's amplitude law: ((3 ^ (2 level)) - 1) / 2.
        let level = if magnitude < 0.0001 { 0.0 } else { (2.0 * magnitude).ln_1p() / (2.0 * 3.0f32.ln()) };
        let dist = position - previous;
        previous = position;
        Point { dist, level, ..Point::default() }
    }).collect();
    curve.points.push(Point { dist: 1.0 - previous, ..Point::default() });
    curve.keep_sytrus();

    // The initial partials are uniform. The Impulse map supplies their shape.
    state.ints[RICH] = RICHNESS;
    state.ints[SEED1] = 0;
    state.ints[MORPH] = 0;
    state.combs[M_IMPULSE] = 0;
    state.finals[M_IMPULSE] = curve;
    Ok(())
}
