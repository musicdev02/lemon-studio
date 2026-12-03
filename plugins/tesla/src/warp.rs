// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Time warp maps ordered source frames to destination frames inside a fixed selection.

use crate::{env::Envs, sample::Sample};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Marker {
    pub source: usize,
    pub target: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Draft {
    pub version: u64,
    pub markers: Vec<Marker>,
    pub previewing: bool,
}

impl Draft {
    pub fn new(version: u64, start: usize, end: usize) -> Option<Self> {
        (end.saturating_sub(start) >= 2).then(|| Self {
            version,
            markers: [start, end].into_iter().map(|p| Marker { source: p, target: p }).collect(),
            previewing: false,
        })
    }

    pub fn bounds(&self) -> (usize, usize) {
        (self.markers[0].source, self.markers[self.markers.len() - 1].source)
    }

    pub fn changed(&self) -> bool {
        self.markers.iter().any(|p| p.source != p.target)
    }

    pub fn map(&self, frame: f64) -> f64 {
        let i = self.markers.partition_point(|p| p.source as f64 <= frame);
        if i == 0 || i == self.markers.len() {
            return frame;
        }
        let [a, b] = [self.markers[i - 1], self.markers[i]];
        a.target as f64 + (frame - a.source as f64) * (b.target - a.target) as f64 / (b.source - a.source) as f64
    }

    pub fn source_at(&self, target: f64) -> f64 {
        let i = self.markers.partition_point(|p| p.target as f64 <= target);
        if i == 0 || i == self.markers.len() {
            return target;
        }
        let [a, b] = [self.markers[i - 1], self.markers[i]];
        a.source as f64 + (target - a.target as f64) * (b.source - a.source) as f64 / (b.target - a.target) as f64
    }

    pub fn insert(&mut self, source: usize) -> bool {
        let i = self.markers.partition_point(|p| p.source < source);
        let target = self.map(source as f64).round() as usize;
        if i == 0 || i == self.markers.len() || self.markers[i].source == source
            || target <= self.markers[i - 1].target || target >= self.markers[i].target
        {
            return false;
        }
        self.markers.insert(i, Marker { source, target });
        true
    }

    pub fn remove(&mut self, i: usize) {
        if i > 0 && i + 1 < self.markers.len() {
            self.markers.remove(i);
        }
    }

    pub fn move_target(&mut self, i: usize, target: usize) {
        if i == 0 || i + 1 >= self.markers.len() {
            return;
        }
        let [prev, here, next] = [self.markers[i - 1], self.markers[i], self.markers[i + 1]];
        let before = here.source - prev.source;
        let after = next.source - here.source;
        // Keep the two adjacent stretch ratios within the editor's existing quarter- to four-times range.
        let min = (prev.target + before.div_ceil(4)).max(next.target.saturating_sub(after.saturating_mul(4)));
        let max = prev.target.saturating_add(before.saturating_mul(4)).min(next.target.saturating_sub(after.div_ceil(4)));
        if min <= max {
            self.markers[i].target = target.clamp(min, max);
        }
    }

    pub fn envelopes(&self, original: &Envs) -> Envs {
        let mut env = original.clone();
        for point in env.e.iter_mut().flatten() {
            point.pos = self.map(point.pos);
        }
        env
    }

    /// Piecewise pitch-preserving stretch. A short raised-cosine blend to the source at each pin preserves the
    /// local waveform and makes the two independently stretched intervals meet at the named event.
    pub fn render(&self, original: &Sample, clickfree: bool) -> Option<Sample> {
        let (start, end) = self.bounds();
        if !self.changed() || start >= end || end > original.frames() {
            return None;
        }
        let mut sample = original.clone();
        let fade = if clickfree { (f64::from(sample.rate) * crate::doc::CLICK_FREE_MS / 1000.0).round() as usize } else { 0 };
        for pair in self.markers.windows(2) {
            let [a, b] = [pair[0], pair[1]];
            let source = b.source - a.source;
            let target = b.target - a.target;
            let left = &original.ch[0][a.source..b.source];
            let right = original.ch.get(1).map_or(left, |r| &r[a.source..b.source]);
            if source == target {
                for (dest, input) in sample.ch.iter_mut().zip([left, right]) {
                    dest[a.target..b.target].copy_from_slice(input);
                }
                continue;
            }
            let (left, right) = os_dsp::stretch::whole(left, right, sample.rate, target, 1.0);
            let feather = fade.min(source / 2).min(target / 2);
            for ((dest, input), warped) in sample.ch.iter_mut().zip(&original.ch).zip([left, right]) {
                let dest = &mut dest[a.target..b.target];
                dest.copy_from_slice(&warped);
                for i in 0..feather {
                    let mix = ((1.0 - (std::f64::consts::PI * i as f64 / feather as f64).cos()) * 0.5) as f32;
                    let blend = |dry: f32, wet: f32| dry + (wet - dry) * mix;
                    dest[i] = blend(input[a.source + i], dest[i]);
                    let j = target - 1 - i;
                    dest[j] = blend(input[b.source - 1 - i], dest[j]);
                }
            }
        }
        let map = |pos: usize| self.map(pos as f64).round() as usize;
        for cue in &mut sample.cues {
            let pos = map(cue.pos);
            cue.len = cue.len.map(|len| map(cue.pos.saturating_add(len)).saturating_sub(pos).max(1));
            cue.pos = pos;
        }
        sample.looped = sample.looped.map(|(a, b)| {
            let start = map(a);
            (start, map(b + 1).saturating_sub(1).max(start))
        });
        sample.downbeat = map(sample.downbeat);
        sample.quantize();
        Some(sample)
    }
}
