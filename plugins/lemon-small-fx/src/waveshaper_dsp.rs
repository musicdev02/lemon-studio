// Copyright (C) 2026 Lemon Studio Dev
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Real-time DSP for **Lemon WaveShaper**: an oversampled (1x / 2x / 4x) nonlinear
//! transfer-function waveshaper with 8 curve modes (Soft Tanh, Warm Tube, Hard Clip,
//! Sine Fold, Triangle Fold, Chebyshev 3rd, Bitcrush, Full Rectify), asymmetry bias,
//! automatic DC-blocking filter, bipolar/unipolar shaping, and dry/wet mix.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

pub const CURVE_NAMES: [&str; 8] = [
    "Soft Tanh",
    "Warm Tube",
    "Hard Clip",
    "Sine Fold",
    "Triangle Fold",
    "Chebyshev 3rd",
    "Bitcrush",
    "Full Rectify",
];

pub const OVERSAMPLE_NAMES: [&str; 3] = ["1x", "2x", "4x"];
pub const POLARITY_NAMES: [&str; 2] = ["Bipolar", "Unipolar"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub curve: u8,      // 0..=7
    pub pre_db: i8,     // 0..=24 dB
    pub tension: i8,    // -100..=100 %
    pub bias: i8,       // -100..=100 %
    pub oversample: u8, // 0=1x, 1=2x, 2=4x
    pub unipolar: bool, // false=Bipolar, true=Unipolar
    pub post_db: i8,    // -24..=12 dB
    pub mix: u8,        // 0..=100 %
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            curve: 0,
            pre_db: 6,
            tension: 0,
            bias: 0,
            oversample: 2, // 4x HQ oversampling by default
            unipolar: false,
            post_db: 0,
            mix: 100,
        }
    }
}

#[inline]
fn db_to_gain(db: i8) -> f32 {
    10.0_f32.powf(f32::from(db) / 20.0)
}

/// Evaluates the nonlinear waveshaper transfer function on a single sample `x`.
/// Exposed `pub` so the editor canvas plots the exact same math as the audio thread.
#[inline]
pub fn shape_sample(x: f32, s: Settings) -> f32 {
    let pre = db_to_gain(s.pre_db);
    let bias = f32::from(s.bias) / 200.0; // -0.5..+0.5
    let tension = f32::from(s.tension) / 100.0; // -1.0..+1.0

    let driven = if s.unipolar {
        (x.abs() * pre + bias.abs()).clamp(0.0, 8.0)
    } else {
        x * pre + bias
    };

    // Tension bends curvature: positive hardens / boosts nonlinearity, negative softens.
    let k = 2.0_f32.powf(tension * 1.5);
    let shaped = match s.curve {
        0 => {
            // Soft Tanh saturation
            let d = (1.0 + k * 0.75).max(0.25);
            (driven * d).tanh() / d.tanh()
        }
        1 => {
            // Warm Tube: asymmetric triode curve (even + odd harmonics)
            let shifted = driven + 0.18 * k;
            let pos = if shifted >= 0.0 {
                (shifted * (1.0 + 0.6 * k)).tanh()
            } else {
                shifted / (1.0 + shifted.abs() * (0.45 + 0.35 * k))
            };
            pos.clamp(-1.0, 1.0)
        }
        2 => {
            // Hard Clip with tension-controlled knee scaling
            (driven * k).clamp(-1.0, 1.0)
        }
        3 => {
            // Sine Fold (West-Coast wavefolder)
            let v = (driven * (0.85 + 0.65 * k)).clamp(-6.0, 6.0);
            (v * FRAC_PI_2).sin()
        }
        4 => {
            // Triangle Fold: reflects signal repeatedly between -1 and +1
            let mut v = driven * (0.85 + 0.5 * k);
            // Fast periodic triangle fold
            v = ((v + 1.0).rem_euclid(4.0) - 2.0).abs() - 1.0;
            -v
        }
        5 => {
            // Chebyshev 3rd harmonic exciter: blends clean + T3(x) = 4x^3 - 3x
            let c = driven.clamp(-1.0, 1.0);
            let t3 = 4.0 * c * c * c - 3.0 * c;
            let amt = (0.35 * k).clamp(0.05, 0.95);
            (c * (1.0 - amt) + t3 * amt).clamp(-1.0, 1.0)
        }
        6 => {
            // Bitcrush / staircase quantizer (steps from 3 to 24 based on tension)
            let steps = (14.0 - tension * 11.0).clamp(2.0, 32.0);
            let c = driven.clamp(-1.0, 1.0);
            (c * steps).round() / steps
        }
        7 => {
            // Full-wave rectifier fuzz (octave-up harmonic doubling)
            let r = driven.abs().tanh();
            (r * 2.0 - 1.0).clamp(-1.0, 1.0)
        }
        _ => driven.clamp(-1.0, 1.0),
    };

    if s.unipolar {
        x.signum() * shaped.abs().min(1.0)
    } else {
        shaped.clamp(-1.0, 1.0)
    }
}

/// 2-pole Butterworth low-pass anti-aliasing filter for 2x / 4x oversampling.
#[derive(Clone, Copy, Default)]
struct Lpf {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Lpf {
    fn set_cutoff(&mut self, norm_freq: f32) {
        let w = (TAU * norm_freq.clamp(0.01, 0.45)).clamp(1e-4, PI - 1e-4);
        let cos_w = w.cos();
        let alpha = w.sin() / std::f32::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        self.b0 = ((1.0 - cos_w) * 0.5) / a0;
        self.b1 = (1.0 - cos_w) / a0;
        self.b2 = self.b0;
        self.a1 = (-2.0 * cos_w) / a0;
        self.a2 = (1.0 - alpha) / a0;
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    #[inline]
    fn tick(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// 1-pole DC blocker (~10 Hz HPF) removing DC offset from asymmetric shaping or bias.
#[derive(Clone, Copy)]
struct DcBlocker {
    r: f32,
    x1: f32,
    y1: f32,
}

impl DcBlocker {
    fn new(sample_rate: u32) -> Self {
        let r = 1.0 - (TAU * 10.0 / sample_rate.max(8_000) as f32).clamp(0.0001, 0.05);
        Self { r, x1: 0.0, y1: 0.0 }
    }

    fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }

    #[inline]
    fn tick(&mut self, x: f32) -> f32 {
        let y = x - self.x1 + self.r * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

#[derive(Clone, Copy)]
struct ChannelState {
    prev_in: f32,
    up_lpf: Lpf,
    down_lpf: Lpf,
    dc: DcBlocker,
}

impl ChannelState {
    fn new(sample_rate: u32, os_factor: usize) -> Self {
        let mut s = Self {
            prev_in: 0.0,
            up_lpf: Lpf::default(),
            down_lpf: Lpf::default(),
            dc: DcBlocker::new(sample_rate),
        };
        s.configure(sample_rate, os_factor);
        s
    }

    fn configure(&mut self, sample_rate: u32, os_factor: usize) {
        self.dc = DcBlocker::new(sample_rate);
        let cutoff = match os_factor {
            4 => 0.11,
            2 => 0.22,
            _ => 0.44,
        };
        self.up_lpf.set_cutoff(cutoff);
        self.down_lpf.set_cutoff(cutoff);
    }

    fn reset(&mut self) {
        self.prev_in = 0.0;
        self.up_lpf.reset();
        self.down_lpf.reset();
        self.dc.reset();
    }

    #[inline]
    fn process_sample(&mut self, x: f32, settings: Settings, os_factor: usize) -> f32 {
        let shaped = if os_factor <= 1 {
            shape_sample(x, settings)
        } else {
            let inv = 1.0 / os_factor as f32;
            let mut out = 0.0_f32;
            for step in 1..=os_factor {
                let t = step as f32 * inv;
                let interp = self.prev_in + (x - self.prev_in) * t;
                let filtered = self.up_lpf.tick(interp);
                let nl = shape_sample(filtered, settings);
                out = self.down_lpf.tick(nl);
            }
            out
        };
        self.prev_in = x;
        self.dc.tick(shaped)
    }
}

pub struct WaveShaper {
    sample_rate: u32,
    settings: Settings,
    ch_l: ChannelState,
    ch_r: ChannelState,
}

impl WaveShaper {
    pub fn new(sample_rate: u32, settings: Settings) -> Self {
        let sr = sample_rate.max(8_000);
        let os = os_factor(settings.oversample);
        Self {
            sample_rate: sr,
            settings,
            ch_l: ChannelState::new(sr, os),
            ch_r: ChannelState::new(sr, os),
        }
    }

    pub fn set(&mut self, settings: Settings) {
        let os_changed = self.settings.oversample != settings.oversample;
        self.settings = settings;
        if os_changed {
            let os = os_factor(settings.oversample);
            self.ch_l.configure(self.sample_rate, os);
            self.ch_r.configure(self.sample_rate, os);
        }
    }

    pub fn set_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(8_000);
        if sr != self.sample_rate {
            self.sample_rate = sr;
            let os = os_factor(self.settings.oversample);
            self.ch_l.configure(sr, os);
            self.ch_r.configure(sr, os);
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        self.ch_l.reset();
        self.ch_r.reset();
    }

    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        if frames == 0 {
            return;
        }
        let s = self.settings;
        let os = os_factor(s.oversample);
        let post = db_to_gain(s.post_db);
        let mix = f32::from(s.mix) / 100.0;

        for i in 0..frames {
            let dry_l = left[i];
            let dry_r = right[i];
            let wet_l = self.ch_l.process_sample(dry_l, s, os) * post;
            let wet_r = self.ch_r.process_sample(dry_r, s, os) * post;
            left[i] = dry_l + (wet_l - dry_l) * mix;
            right[i] = dry_r + (wet_r - dry_r) * mix;
        }
    }
}

#[inline]
fn os_factor(mode: u8) -> usize {
    match mode {
        1 => 2,
        2 => 4,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_tanh_generates_odd_harmonics_on_sine_wave() {
        let rate = 48_000;
        let mut ws = WaveShaper::new(
            rate,
            Settings {
                curve: 0, // Soft Tanh
                pre_db: 18,
                oversample: 2, // 4x
                ..Settings::default()
            },
        );
        let n = 16_000;
        let mut l: Vec<f32> = (0..n)
            .map(|i| 0.5 * (TAU * 440.0 * i as f32 / rate as f32).sin())
            .collect();
        let mut r = l.clone();
        ws.process(&mut l, &mut r);

        let energy = |hz: f64| {
            let slice = &l[4_000..14_000];
            let (s, c) = slice.iter().enumerate().fold((0.0, 0.0), |(s, c), (i, &v)| {
                let (sn, cs) = (std::f64::consts::TAU * hz * i as f64 / f64::from(rate)).sin_cos();
                (s + sn * f64::from(v), c + cs * f64::from(v))
            });
            s.hypot(c) * 2.0 / slice.len() as f64
        };
        let fund = energy(440.0);
        let h3 = energy(1320.0);
        assert!(fund > 0.5 && h3 > 0.12, "expected strong 3rd harmonic: fund={fund}, h3={h3}");
    }

    #[test]
    fn dc_blocker_removes_offset_from_biased_and_rectified_shaping() {
        let rate = 48_000;
        let mut ws = WaveShaper::new(
            rate,
            Settings {
                curve: 7, // Full Rectify (produces strong DC before DC blocker)
                pre_db: 12,
                bias: 60,
                oversample: 2,
                ..Settings::default()
            },
        );
        let n = 48_000;
        let mut l: Vec<f32> = (0..n)
            .map(|i| 0.6 * (TAU * 220.0 * i as f32 / rate as f32).sin())
            .collect();
        let mut r = l.clone();
        ws.process(&mut l, &mut r);

        // Average over the last half second should be ~0 thanks to DC blocker.
        let mean: f32 = l[24_000..].iter().sum::<f32>() / 24_000.0;
        assert!(mean.abs() < 0.02, "DC blocker should remove offset, got mean={mean}");
    }

    #[test]
    fn zero_mix_passes_dry_signal_verbatim() {
        let mut ws = WaveShaper::new(
            48_000,
            Settings {
                curve: 3, // Sine Fold
                pre_db: 24,
                mix: 0,
                ..Settings::default()
            },
        );
        let mut l: Vec<f32> = (0..512).map(|i| (i as f32 * 0.07).sin() * 0.5).collect();
        let mut r = l.clone();
        let orig = l.clone();
        ws.process(&mut l, &mut r);
        for i in 0..512 {
            assert!((l[i] - orig[i]).abs() < 1e-6);
        }
    }
}
