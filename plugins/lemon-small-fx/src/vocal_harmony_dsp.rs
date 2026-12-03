// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Streaming monophonic pitch correction and one independently mixed harmony voice. Detection uses YIN and
//! rendering uses the same formant-aware Signalsmith stretcher as Tesla.

use os_dsp::{pitch, stretch::Stream};

#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub root: i32,
    pub scale: i32,
    pub strength: f64,
    pub response_ms: f64,
    pub interval: i32,
    pub harmony: f32,
}

impl Settings {
    fn target(self, measured: f64) -> f64 {
        let nearest = measured.round() as i32;
        let pattern = match self.scale {
            1 => 0b1010_1011_0101u16, // Major: 0, 2, 4, 5, 7, 9, 11
            2 => 0b0101_1010_1101u16, // Natural minor: 0, 2, 3, 5, 7, 8, 10
            _ => return f64::from(nearest),
        };
        (nearest - 3..=nearest + 3)
            .filter(|key| pattern & (1 << (*key - self.root).rem_euclid(12)) != 0)
            .map(f64::from)
            .min_by(|a, b| (a - measured).abs().total_cmp(&(b - measured).abs()))
            .unwrap_or(f64::from(nearest))
    }
}

/// Downsample first, so each analysis only needs the vocal fundamental band.
struct Detector {
    rate: u32,
    stride: u32,
    sum: f32,
    count: u32,
    ring: Vec<f32>,
    scratch: Vec<f32>,
    at: usize,
    filled: usize,
}

impl Detector {
    fn new(rate: u32) -> Self {
        let stride = (rate / 12_000).max(1);
        let rate = rate / stride;
        let n = ((f64::from(rate) * 0.0464).round() as usize).max(8);
        Self { rate, stride, sum: 0.0, count: 0, ring: vec![0.0; n], scratch: vec![0.0; n], at: 0, filled: 0 }
    }

    fn push(&mut self, [l, r]: [f32; 2]) {
        let mid = 0.5 * (l + r);
        // A vocal can be off center or arrive with opposite channel polarities.
        let stronger = if l.abs() >= r.abs() { l } else { r };
        self.sum += if mid.abs() < 0.125 * stronger.abs() { stronger } else { mid };
        self.count += 1;
        if self.count == self.stride {
            self.ring[self.at] = self.sum / self.stride as f32;
            self.at = (self.at + 1) % self.ring.len();
            self.filled = (self.filled + 1).min(self.ring.len());
            (self.sum, self.count) = (0.0, 0);
        }
    }

    fn pitch(&mut self) -> Option<f64> {
        if self.filled != self.ring.len() {
            return None;
        }
        let (earlier, later) = self.ring.split_at(self.at);
        self.scratch[..later.len()].copy_from_slice(later);
        self.scratch[later.len()..].copy_from_slice(earlier);
        pitch::yin(&self.scratch, self.rate).filter(|hz| (45.0..=1400.0).contains(hz)).map(pitch::semitones)
    }

    fn reset(&mut self) {
        self.at = 0;
        self.filled = 0;
        self.sum = 0.0;
        self.count = 0;
    }
}

pub(crate) struct VocalHarmony {
    pub settings: Settings,
    rate: u32,
    block: usize,
    lead: Stream,
    harmony: Stream,
    detector: Detector,
    head: Vec<f32>,
    input: Vec<f32>,
    dry: Vec<[f32; 2]>,
    dry_at: usize,
    left: Vec<f32>,
    right: Vec<f32>,
    harmony_left: Vec<f32>,
    harmony_right: Vec<f32>,
    wet_at: usize,
    opening: usize,
    correction: f64,
    confidence: f32,
    lead_mix: f32,
    harmony_mix: f32,
}

impl VocalHarmony {
    pub fn new(rate: u32, settings: Settings) -> Self {
        let rate = rate.max(1000);
        let block = (rate as usize / 100).max(32);
        let mut lead = Stream::new(rate);
        let mut harmony = Stream::new(rate);
        lead.reserve_output(block);
        harmony.reserve_output(block);
        let wait = lead.lead() + lead.delay() + block;
        let head = Vec::with_capacity(lead.lead() * 2);
        Self {
            settings, rate, block, lead, harmony, detector: Detector::new(rate),
            head, input: Vec::with_capacity(block * 2), dry: vec![[0.0; 2]; wait], dry_at: 0,
            left: vec![0.0; block], right: vec![0.0; block], harmony_left: vec![0.0; block],
            harmony_right: vec![0.0; block], wet_at: block, opening: wait, correction: 0.0,
            confidence: 0.0, lead_mix: 0.0, harmony_mix: 0.0,
        }
    }

    pub fn latency(&self) -> u32 {
        self.dry.len() as u32
    }

    pub fn reset(&mut self) {
        self.detector.reset();
        self.head.clear();
        self.input.clear();
        self.dry.fill([0.0, 0.0]);
        self.dry_at = 0;
        self.opening = self.dry.len();
        self.wet_at = self.block;
        (self.correction, self.confidence, self.lead_mix, self.harmony_mix) = (0.0, 0.0, 0.0, 0.0);
    }

    fn render(&mut self) {
        let pitch = self.detector.pitch();
        let correction = pitch.map_or(0.0, |measured| self.settings.strength * (self.settings.target(measured) - measured));
        let dt = self.block as f64 / f64::from(self.rate);
        let response = 1.0 - (-dt / (self.settings.response_ms * 0.001)).exp();
        self.correction += (correction - self.correction) * response;
        let voiced = if pitch.is_some() { 1.0 } else { 0.0 };
        self.confidence += (voiced - self.confidence) * 0.35;
        self.lead_mix = if self.settings.strength > 0.0 { self.confidence } else { 0.0 };
        self.harmony_mix = self.confidence * self.settings.harmony;
        self.lead.set_transpose(2.0f64.powf(self.correction / 12.0));
        self.harmony.set_transpose(2.0f64.powf((self.correction + f64::from(self.settings.interval)) / 12.0));
        self.lead.process(&self.input, &mut self.left, &mut self.right);
        self.harmony.process(&self.input, &mut self.harmony_left, &mut self.harmony_right);
        self.wet_at = 0;
        self.input.clear();
    }

    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let prime = self.lead.lead() * 2;
        for (l, r) in left.iter_mut().zip(right) {
            let input = [*l, *r];
            let dry = std::mem::replace(&mut self.dry[self.dry_at], input);
            self.dry_at = (self.dry_at + 1) % self.dry.len();
            if self.wet_at < self.block && self.opening == 0 {
                let n = self.wet_at;
                *l = dry[0] + (self.left[n] - dry[0]) * self.lead_mix + self.harmony_left[n] * self.harmony_mix;
                *r = dry[1] + (self.right[n] - dry[1]) * self.lead_mix + self.harmony_right[n] * self.harmony_mix;
            } else {
                [*l, *r] = dry;
            }
            self.wet_at += 1;
            self.opening = self.opening.saturating_sub(1);
            self.detector.push(input);
            if self.head.len() < prime {
                self.head.extend_from_slice(&input);
                if self.head.len() == prime {
                    self.lead.start(&self.head, 1.0);
                    self.harmony.start(&self.head, 1.0);
                    // Correct the lead's formants. Keep the harmony's natural transposed spectrum so a wide
                    // interval does not suppress the new note when its partials move away from the input peaks.
                    self.lead.preserve_formants();
                }
            } else {
                self.input.extend_from_slice(&input);
                if self.input.len() == 2 * self.block {
                    self.render();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const BASE: Settings = Settings {
        root: 0, scale: 1, strength: 1.0, response_ms: 45.0, interval: 7, harmony: 0.45,
    };

    #[test]
    fn latency_matches_streamed_dry_frames_across_callback_sizes_and_reset() {
        let mut fx = VocalHarmony::new(RATE, Settings { strength: 0.0, harmony: 0.0, ..BASE });
        let latency = fx.latency() as usize;
        let signal: Vec<_> = (0..7000).map(|i| i as f32 / 7000.0 - 0.5).collect();
        for block in [97, 511] {
            let mut l = signal.clone();
            l.resize(l.len() + latency, 0.0);
            let mut r: Vec<_> = l.iter().map(|v| -v).collect();
            for (l, r) in l.chunks_mut(block).zip(r.chunks_mut(block)) {
                fx.process(l, r);
            }
            assert!(l[..latency].iter().all(|&v| v == 0.0));
            assert_eq!(&l[latency..], &signal);
            assert!(r.iter().zip(&l).all(|(r, l)| (*r + *l).abs() == 0.0));
            fx.reset();
        }
    }

    #[test]
    fn live_voice_is_corrected_and_harmonized_simultaneously() {
        let mut fx = VocalHarmony::new(RATE, BASE);
        let mut l: Vec<f32> = (0..RATE * 2)
            .map(|i| (std::f64::consts::TAU * 429.0 * f64::from(i) / f64::from(RATE)).sin() as f32 * 0.36)
            .collect();
        let mut r = l.clone();
        for (l, r) in l.chunks_mut(189).zip(r.chunks_mut(189)) {
            fx.process(l, r);
        }
        let level = |hz: f64| {
            let (sine, cosine) = l[48_000..84_000].iter().enumerate().fold((0.0, 0.0), |(s, c), (i, &v)| {
                let (sin, cos) = (std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin_cos();
                (s + sin * f64::from(v), c + cos * f64::from(v))
            });
            sine.hypot(cosine) * 2.0 / 36_000.0
        };
        assert!(level(440.0) > 0.18, "corrected lead amplitude: {}", level(440.0));
        assert!(level(659.255) > 0.07, "harmony amplitude: {}", level(659.255));
        assert!(level(429.0) < 0.035, "uncorrected amplitude: {}", level(429.0));
        let disparity = l.iter().zip(&r).map(|(l, r)| (l - r).abs()).fold(0.0f32, f32::max);
        assert!(disparity < 0.001, "centered stereo disparity: {disparity}");
        eprintln!("latency={}, lead={:.4}, harmony={:.4}, dry={:.4}", fx.latency(), level(440.0), level(659.255), level(429.0));
    }

    #[test]
    fn target_scale_moves_notes_to_the_selected_key() {
        assert_eq!(BASE.target(61.2), 62.0);
        assert_eq!(Settings { root: 1, ..BASE }.target(61.2), 61.0);
        assert_eq!(Settings { root: 0, scale: 2, ..BASE }.target(63.1), 63.0);
    }
}
