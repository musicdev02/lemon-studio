// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Live monophonic tuning with period-synchronous delay lines and one independently mixed harmony voice.

use os_dsp::pitch;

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
        pitch::yin(&self.scratch, self.rate).filter(|hz| (55.0..=1400.0).contains(hz))
    }

    fn reset(&mut self) {
        self.at = 0;
        self.filled = 0;
        self.sum = 0.0;
        self.count = 0;
    }
}

/// Two moving taps read adjacent periods of the voice. Each wraps at the zero of its own window so the
/// delay can keep moving at the rate required to alter pitch without discontinuously jumping the waveform.
#[derive(Default)]
struct Voice {
    phase: f64,
}

impl Voice {
    fn read(&mut self, history: &[[f32; 2]], at: usize, delay: f64, period: f64, ratio: f64) -> [f32; 2] {
        let sweep = 2.0 * period;
        let tap = |phase: f64| {
            let look_back = delay + (phase - 0.5) * sweep;
            let pos = (at as f64 - look_back + history.len() as f64).rem_euclid(history.len() as f64);
            let i = pos as usize;
            let fraction = (pos - i as f64) as f32;
            let a = history[i];
            let b = history[(i + 1) % history.len()];
            [a[0] + fraction * (b[0] - a[0]), a[1] + fraction * (b[1] - a[1])]
        };
        let a = tap(self.phase);
        let b = tap((self.phase + 0.5).fract());
        let mix = (0.5 - 0.5 * (self.phase * std::f64::consts::TAU).cos()) as f32;
        self.phase = (self.phase + (1.0 - ratio) / sweep).rem_euclid(1.0);
        [b[0] + (a[0] - b[0]) * mix, b[1] + (a[1] - b[1]) * mix]
    }
}

pub(crate) struct VocalHarmony {
    pub settings: Settings,
    rate: u32,
    hop: usize,
    until_analysis: usize,
    delay: usize,
    history: Vec<[f32; 2]>,
    at: usize,
    lead: Voice,
    harmony: Voice,
    detector: Detector,
    period: f64,
    detected_period: f64,
    correction: f64,
    target: f64,
    confidence: f32,
    voiced: bool,
}

impl VocalHarmony {
    pub fn new(rate: u32, settings: Settings) -> Self {
        let rate = rate.max(1000);
        let delay = (rate as usize / 50).max(4);
        let period = f64::from(rate) / 220.0;
        Self {
            settings, rate, hop: (rate as usize / 100).max(4), until_analysis: 0, delay,
            history: vec![[0.0; 2]; 2 * delay + 4], at: 0, lead: Voice::default(), harmony: Voice::default(),
            detector: Detector::new(rate), period, detected_period: period,
            correction: 0.0, target: 0.0, confidence: 0.0, voiced: false,
        }
    }

    pub fn latency(&self) -> u32 {
        self.delay as u32
    }

    pub fn reset(&mut self) {
        self.history.fill([0.0; 2]);
        self.detector.reset();
        self.until_analysis = 0;
        self.at = 0;
        self.lead = Voice::default();
        self.harmony = Voice::default();
        self.period = f64::from(self.rate) / 220.0;
        self.detected_period = self.period;
        (self.correction, self.target, self.confidence, self.voiced) = (0.0, 0.0, 0.0, false);
    }

    fn analyze(&mut self) {
        let estimate = self.detector.pitch();
        self.voiced = estimate.is_some();
        self.target = estimate.map_or(0.0, |hz| {
            self.detected_period = (f64::from(self.rate) / hz).min(self.delay as f64 - 2.0);
            let measured = pitch::semitones(hz);
            self.settings.strength * (self.settings.target(measured) - measured)
        });
    }

    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let response = 1.0 - (-1000.0 / (f64::from(self.rate) * self.settings.response_ms)).exp();
        let glide = 1.0 - (-1000.0 / (f64::from(self.rate) * 8.0)).exp();
        let harmony_ratio = 2.0_f64.powf(f64::from(self.settings.interval) / 12.0);
        for (l, r) in left.iter_mut().zip(right) {
            let input = [*l, *r];
            self.detector.push(input);
            self.history[self.at] = input;
            if self.until_analysis == 0 {
                self.analyze();
                self.until_analysis = self.hop;
            }
            self.until_analysis -= 1;
            self.correction += (self.target - self.correction) * response;
            self.period += (self.detected_period - self.period) * glide;
            let wanted = if self.voiced { 1.0 } else { 0.0 };
            self.confidence += (wanted - self.confidence) * glide as f32;
            let dry_at = (self.at + self.history.len() - self.delay) % self.history.len();
            let mut output = self.history[dry_at];
            if self.confidence >= 1e-4 {
                let ratio = 2.0_f64.powf(self.correction / 12.0);
                let (history, at, delay, period) = (&self.history[..], self.at, self.delay as f64, self.period);
                if self.settings.strength > 0.0 {
                    let voice = self.lead.read(history, at, delay, period, ratio);
                    for (dry, wet) in output.iter_mut().zip(voice) {
                        *dry += (wet - *dry) * self.confidence;
                    }
                }
                if self.settings.harmony > 0.0 {
                    let voice = self.harmony.read(history, at, delay, period, ratio * harmony_ratio);
                    for (out, harmony) in output.iter_mut().zip(voice) {
                        *out += harmony * self.settings.harmony * self.confidence;
                    }
                }
            } else if !self.voiced {
                self.confidence = 0.0;
            }
            [*l, *r] = output;
            self.at = (self.at + 1) % self.history.len();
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
        assert_eq!(fx.latency(), 960);
        let level = |data: &[f32], hz: f64| {
            let (sine, cosine) = data.iter().enumerate().fold((0.0, 0.0), |(s, c), (i, &v)| {
                let (sn, cs) = (std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin_cos();
                (s + sn * f64::from(v), c + cs * f64::from(v))
            });
            sine.hypot(cosine) * 2.0 / data.len() as f64
        };
        // A low, harmonically rich vowel, a higher note and a downward correction. Keep streaming between notes.
        for (note, target) in [(105.0, 110.0), (429.0, 440.0), (548.0, 523.251)] {
            let mut l: Vec<f32> = (0..RATE * 2).map(|i| {
                let phase = std::f64::consts::TAU * note * f64::from(i) / f64::from(RATE);
                (0.31 * phase.sin() + 0.1 * (2.0 * phase).sin() + 0.05 * (5.0 * phase).sin()) as f32
            }).collect();
            let mut r: Vec<_> = l.iter().map(|v| v * -0.5).collect();
            for (l, r) in l.chunks_mut(189).zip(r.chunks_mut(189)) {
                fx.process(l, r);
            }
            let settled = &l[48_000..84_000];
            let lead = level(settled, target);
            let harmony = level(settled, target * 2.0_f64.powf(7.0 / 12.0));
            let old = level(settled, note);
            assert!(lead > 0.20 && harmony > 0.08 && old < 0.04, "{note}→{target}: {lead:.4}, {harmony:.4}, {old:.4}");
            let disparity = l.iter().zip(&r).map(|(l, r)| (r + 0.5 * l).abs()).fold(0.0f32, f32::max);
            assert!(disparity < 1e-6, "stereo image disparity: {disparity}");
            eprintln!("{note}→{target} Hz: lead={lead:.4}, harmony={harmony:.4}, old={old:.4}");
        }
        let mut bits = 0x3412_7856u32;
        let noise: Vec<_> = (0..RATE).map(|_| {
            bits ^= bits << 13;
            bits ^= bits >> 17;
            bits ^= bits << 5;
            0.1 * (bits as i32 as f32 / i32::MAX as f32)
        }).collect();
        let mut left = noise.clone();
        let mut right = noise.clone();
        fx.process(&mut left, &mut right);
        let offset = fx.latency() as usize;
        // No corrected copy or harmony should persist into an unvoiced consonant.
        assert_eq!(&left[12_000..], &noise[12_000 - offset..noise.len() - offset]);
    }

    #[test]
    fn target_scale_moves_notes_to_the_selected_key() {
        assert_eq!(BASE.target(61.2), 62.0);
        assert_eq!(Settings { root: 1, ..BASE }.target(61.2), 61.0);
        assert_eq!(Settings { root: 0, scale: 2, ..BASE }.target(63.1), 63.0);
    }
}
