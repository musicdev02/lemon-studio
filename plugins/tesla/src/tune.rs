// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Held-note analysis and duration-preserving correction for monophonic audio.

use crate::sample::Sample;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Region {
    pub start: usize,
    pub end: usize,
    /// Median pitch in fractional MIDI semitones.
    pub measured: f64,
    pub target: Option<u8>,
}

impl Region {
    pub fn nearest(self) -> u8 {
        self.measured.round().clamp(0.0, 127.0) as u8
    }

    fn shift(self) -> f64 {
        self.target.map_or(0.0, |target| f64::from(target) - self.measured)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Draft {
    pub version: u64,
    pub start: usize,
    pub end: usize,
    pub regions: Vec<Region>,
    pub previewing: bool,
}

impl Draft {
    pub fn analyze(version: u64, sample: &Sample, start: usize, end: usize) -> Self {
        let left = &sample.ch[0][start..end];
        let right = sample.ch.get(1).map_or(left, |c| &c[start..end]);
        // Centered vocals use the mid signal. A very low mid relative to the channels indicates opposing phase;
        // track the stronger channel in that case instead of losing the note to cancellation.
        let energy = |c: &[f32]| c.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>();
        let (left_energy, right_energy) = (energy(left), energy(right));
        let mid_energy = left.iter().zip(right).map(|(&l, &r)| (0.5 * f64::from(l + r)).powi(2)).sum::<f64>();
        let (l, r) = if mid_energy < 0.05 * left_energy.max(right_energy) {
            let stronger = if left_energy >= right_energy { left } else { right };
            (stronger, stronger)
        } else {
            (left, right)
        };
        // The detector needs the vocal fundamental, not the original high-frequency bandwidth. Average before
        // decimation and map the resulting frame boundaries back to the untouched source rate.
        let stride = (sample.rate / 12_000).max(1) as usize;
        let analysis: Vec<f32> = l.chunks_exact(stride).zip(r.chunks_exact(stride))
            .map(|(l, r)| l.iter().zip(r).map(|(&l, &r)| 0.5 * (l + r)).sum::<f32>() / stride as f32)
            .collect();
        let rate = sample.rate / stride as u32;
        let mut regions: Vec<_> = os_dsp::pitch::measured_regions(&analysis, &analysis, rate).into_iter()
            .map(|(at, len, measured)| Region { start: start + at * stride, end: start + (at + len) * stride, measured, target: None })
            .collect();
        // Adjacent detector windows can overlap at a change of pitch. Give each frame a single owner.
        for i in 1..regions.len() {
            if regions[i - 1].end > regions[i].start {
                let split = regions[i].start + (regions[i - 1].end - regions[i].start) / 2;
                regions[i - 1].end = split;
                regions[i].start = split;
            }
        }
        Self { version, start, end, regions, previewing: false }
    }

    pub fn snap_all(&mut self) {
        for region in &mut self.regions {
            region.target = Some(region.nearest());
        }
    }

    pub fn changed(&self) -> bool {
        self.regions.iter().any(|region| region.shift().abs() > 0.001)
    }

    pub fn render(&self, original: &Sample, clickfree: bool) -> Option<Sample> {
        if !self.changed() || self.end > original.frames() {
            return None;
        }
        let mut sample = original.clone();
        let feather = if clickfree { (f64::from(sample.rate) * crate::doc::CLICK_FREE_MS / 1000.0).round() as usize } else { 0 };
        for &region in &self.regions {
            let shift = region.shift();
            if shift.abs() <= 0.001 {
                continue;
            }
            let range = region.start..region.end;
            let n = range.len();
            let left = &original.ch[0][range.clone()];
            let right = original.ch.get(1).map_or(left, |c| &c[range.clone()]);
            let factor = 2f64.powf(shift / 12.0);
            let (left, right) = os_dsp::stretch::whole_formant(left, right, sample.rate, n, factor, Some(1.0));
            let edge = feather.min(n / 2);
            for (dest, tuned) in sample.ch.iter_mut().zip([left, right]) {
                for (i, (dry, wet)) in dest[range.clone()].iter_mut().zip(tuned).enumerate() {
                    let d = i.min(n - 1 - i);
                    let weight = if d < edge {
                        ((1.0 - (std::f64::consts::PI * d as f64 / edge as f64).cos()) * 0.5) as f32
                    } else {
                        1.0
                    };
                    *dry += (wet - *dry) * weight;
                }
            }
        }
        sample.quantize();
        Some(sample)
    }
}
