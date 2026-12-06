// Copyright (C) 2026 Lemon Studio Dev
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Real-time DSP for **Lemon Convolver**: a zero-latency uniformly partitioned FFT
//! stereo convolution reverb with 10 built-in synthesized stereo impulse responses,
//! IR stretch/decay/reverse shaping, pre-delay, wet low/high-cut filtering, and M/S width.

use std::f32::consts::{PI, TAU};

const BLOCK: usize = 256;
const FFT_N: usize = BLOCK * 2;
const MAX_IR_SECONDS: f32 = 3.2;
const MAX_PREDELAY_MS: usize = 250;

pub const SPACE_NAMES: [&str; 10] = [
    "Concert Hall",
    "Cathedral",
    "Studio Room",
    "Studio Plate",
    "Vintage Spring",
    "Drum Chamber",
    "Ambient Shimmer",
    "Small Booth",
    "Slapback Tile",
    "Gated 80s",
];

pub const REVERSE_NAMES: [&str; 2] = ["Forward", "Reverse"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub space: u8,         // 0..=9
    pub stretch: u16,      // 25..=200 (%)
    pub decay: u8,         // 10..=100 (%)
    pub reverse: bool,     // false=Forward, true=Reverse
    pub predelay_ms: u16,  // 0..=250 (ms)
    pub low_cut_hz: u16,   // 20..=1000 (Hz)
    pub high_cut_hz: u16,  // 1000..=20000 (Hz)
    pub width: u16,        // 0..=200 (%)
    pub dry: u8,           // 0..=100 (%)
    pub wet: u8,           // 0..=100 (%)
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            space: 0,
            stretch: 100,
            decay: 100,
            reverse: false,
            predelay_ms: 12,
            low_cut_hz: 80,
            high_cut_hz: 12_000,
            width: 100,
            dry: 100,
            wet: 35,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IrKey {
    space: u8,
    stretch: u16,
    decay: u8,
    reverse: bool,
    sample_rate: u32,
}

/// Deterministic xorshift32 PRNG for reproducible stereo diffuse tails.
struct Rng(u32);
impl Rng {
    #[inline]
    fn next_f32(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

/// Generates a deterministic true-stereo impulse response `(left, right)` for the given settings.
pub fn generate_ir(
    space: u8,
    stretch_pct: u16,
    decay_pct: u8,
    reverse: bool,
    sample_rate: u32,
) -> (Vec<f32>, Vec<f32>) {
    let sr = sample_rate.max(8_000) as f32;
    let stretch = (f32::from(stretch_pct).clamp(25.0, 200.0)) / 100.0;
    let decay_scale = (f32::from(decay_pct).clamp(10.0, 100.0)) / 100.0;

    // Acoustic profile per space: (base_duration_s, rt60_s, er_level, damping_hz, gated, spring_chirp)
    let (base_dur, rt60_base, er_level, damp_hz, gated, spring) = match space {
        0 => (2.2, 2.0, 0.45, 7_500.0, false, false),  // Concert Hall
        1 => (3.0, 2.9, 0.35, 6_200.0, false, false),  // Cathedral
        2 => (0.65, 0.55, 0.70, 9_500.0, false, false), // Studio Room
        3 => (1.7, 1.55, 0.20, 11_500.0, false, false), // Studio Plate
        4 => (1.15, 1.05, 0.55, 4_800.0, false, true),  // Vintage Spring
        5 => (0.95, 0.85, 0.65, 8_200.0, false, false), // Drum Chamber
        6 => (2.8, 2.6, 0.15, 13_000.0, false, false), // Ambient Shimmer
        7 => (0.28, 0.22, 0.85, 10_500.0, false, false), // Small Booth
        8 => (0.55, 0.40, 1.00, 8_800.0, false, false), // Slapback Tile
        9 => (0.48, 1.60, 0.40, 9_000.0, true, false),  // Gated 80s
        _ => (1.5, 1.4, 0.40, 8_000.0, false, false),
    };

    let dur = (base_dur * stretch).clamp(0.08, MAX_IR_SECONDS);
    let len = ((dur * sr).round() as usize).clamp(BLOCK, (MAX_IR_SECONDS * sr) as usize);
    let rt60 = (rt60_base * stretch * decay_scale).max(0.05);
    let tau = rt60 / 6.907_755; // ln(1000) -> -60 dB at rt60

    let mut l = vec![0.0_f32; len];
    let mut r = vec![0.0_f32; len];

    // 1. Early reflections (distinct stereo taps).
    let er_taps: &[(f32, f32, f32)] = match space {
        8 => &[
            (0.018, 0.85, 0.45), (0.037, -0.45, 0.82), (0.062, 0.65, -0.55),
            (0.095, -0.50, 0.60), (0.132, 0.40, -0.35),
        ],
        7 => &[
            (0.004, 0.70, 0.55), (0.009, -0.50, 0.68), (0.015, 0.45, -0.42),
            (0.023, -0.32, 0.35),
        ],
        _ => &[
            (0.007, 0.62, 0.48), (0.013, -0.44, 0.58), (0.021, 0.50, -0.39),
            (0.031, -0.36, 0.42), (0.044, 0.31, -0.28), (0.061, -0.24, 0.26),
        ],
    };
    for &(t_s, gl, gr) in er_taps {
        let idx = ((t_s * stretch * sr).round() as usize).min(len - 1);
        l[idx] += gl * er_level;
        r[idx] += gr * er_level;
    }

    // 2. Diffuse stereo tail with exponential decay and one-pole high-frequency air damping.
    let mut rng_l = Rng(0x9E37_79B9 ^ (u32::from(space) * 0x45D9_F3B));
    let mut rng_r = Rng(0x85EB_CA6B ^ (u32::from(space) * 0x27D4_EB2D));
    let alpha = (1.0 - (-TAU * (damp_hz / sr)).exp()).clamp(0.01, 0.99);
    let mut lp_l = 0.0_f32;
    let mut lp_r = 0.0_f32;
    let onset_s = if space == 3 || space == 9 { 0.004 } else { 0.015 };

    for i in 0..len {
        let t = i as f32 / sr;
        let onset = (t / (onset_s * stretch).max(0.001)).min(1.0);
        let mut env = onset * (-t / tau).exp();
        if gated {
            let gate_end = len as f32 * 0.88;
            if i as f32 > gate_end {
                let fade = 1.0 - ((i as f32 - gate_end) / (len as f32 - gate_end).max(1.0));
                env *= fade.clamp(0.0, 1.0);
            }
        }
        let mut nl = rng_l.next_f32();
        let mut nr = rng_r.next_f32();
        if spring {
            // Subtle metallic spring chirp resonance.
            let chirp = (TAU * (180.0 + 420.0 * (-t * 6.0).exp()) * t).sin();
            nl = nl * 0.65 + chirp * 0.35;
            nr = nr * 0.65 - chirp * 0.35;
        }
        // Frequency-dependent progressive damping: higher frequencies decay faster.
        let damp_mix = (alpha * (0.35 + 0.65 * (-t / (tau * 1.4)).exp())).clamp(0.01, 0.99);
        lp_l += (nl - lp_l) * damp_mix;
        lp_r += (nr - lp_r) * damp_mix;
        l[i] += lp_l * env * 0.32;
        r[i] += lp_r * env * 0.32;
    }

    if reverse {
        l.reverse();
        r.reverse();
        // Smooth 3 ms onset fade so reversed IRs never click at sample 0.
        let fade = ((0.003 * sr).round() as usize).min(len / 4).max(1);
        for i in 0..fade {
            let w = i as f32 / fade as f32;
            l[i] *= w;
            r[i] *= w;
        }
    }

    // RMS-normalize IR energy so switching spaces keeps consistent perceived loudness.
    let energy: f32 = l.iter().chain(r.iter()).map(|&v| v * v).sum::<f32>();
    let rms_norm = (energy * 0.5).sqrt().max(1e-4);
    let gain = 0.70 / rms_norm;
    for v in &mut l {
        *v *= gain;
    }
    for v in &mut r {
        *v *= gain;
    }

    (l, r)
}

/// Generates a compact preview envelope (`bins` min/max stereo peaks) for the editor canvas.
pub fn preview_ir_envelope(space: u8, stretch: u16, decay: u8, reverse: bool, bins: usize) -> Vec<(f32, f32)> {
    let (l, r) = generate_ir(space, stretch, decay, reverse, 12_000);
    let bins = bins.max(1);
    let mut out = Vec::with_capacity(bins);
    let mut peak = 1e-4_f32;
    for b in 0..bins {
        let i0 = b * l.len() / bins;
        let i1 = ((b + 1) * l.len() / bins).max(i0 + 1).min(l.len());
        let pl = l[i0..i1].iter().fold(0.0_f32, |m, &v| m.max(v.abs()));
        let pr = r[i0..i1].iter().fold(0.0_f32, |m, &v| m.max(v.abs()));
        peak = peak.max(pl).max(pr);
        out.push((pl, pr));
    }
    for (pl, pr) in &mut out {
        *pl /= peak;
        *pr /= peak;
    }
    out
}

/// In-place radix-2 Cooley-Tukey FFT (`inverse = false` for forward, `true` for 1/N-scaled inverse).
struct Fft {
    n: usize,
    cos: Vec<f32>,
    sin: Vec<f32>,
}

impl Fft {
    fn new(n: usize) -> Self {
        debug_assert!(n.is_power_of_two());
        let cos = (0..n / 2).map(|k| (TAU * k as f32 / n as f32).cos()).collect();
        let sin = (0..n / 2).map(|k| (TAU * k as f32 / n as f32).sin()).collect();
        Self { n, cos, sin }
    }

    fn run(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        let n = self.n;
        // Bit-reversal permutation.
        let mut j = 0usize;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j ^= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }

        let mut len = 2usize;
        while len <= n {
            let half = len >> 1;
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..half {
                    let tw = k * step;
                    let wr = self.cos[tw];
                    let wi = if inverse { self.sin[tw] } else { -self.sin[tw] };
                    let u_re = re[start + k];
                    let u_im = im[start + k];
                    let v_re = re[start + k + half];
                    let v_im = im[start + k + half];
                    let t_re = wr * v_re - wi * v_im;
                    let t_im = wr * v_im + wi * v_re;
                    re[start + k] = u_re + t_re;
                    im[start + k] = u_im + t_im;
                    re[start + k + half] = u_re - t_re;
                    im[start + k + half] = u_im - t_im;
                }
            }
            len <<= 1;
        }

        if inverse {
            let inv = 1.0 / n as f32;
            for i in 0..n {
                re[i] *= inv;
                im[i] *= inv;
            }
        }
    }
}

/// Mono zero-latency uniformly partitioned FFT convolver (Gardner 1995):
/// - Partition 0 (`0..BLOCK`) is convolved directly in the time domain for exact 0-sample latency.
/// - Partitions `1..P` are convolved via 512-point FFT overlap-add using a Frequency Delay Line.
struct MonoConvolver {
    // Partition 0 (direct time-domain FIR of length BLOCK)
    h0: [f32; BLOCK],
    hist: [f32; BLOCK],
    hist_pos: usize,

    // Tail partitions 1..P in frequency domain (each length FFT_N)
    h_re: Vec<[f32; FFT_N]>,
    h_im: Vec<[f32; FFT_N]>,
    fdl_re: Vec<[f32; FFT_N]>,
    fdl_im: Vec<[f32; FFT_N]>,
    fdl_pos: usize,

    // Block accumulation and overlap-add buffers
    in_block: [f32; BLOCK],
    in_fill: usize,
    out_curr: [f32; BLOCK],
    out_overlap: [f32; BLOCK],

    // Scratch FFT buffers (pre-allocated, zero allocs in process)
    fft_re: [f32; FFT_N],
    fft_im: [f32; FFT_N],
    acc_re: [f32; FFT_N],
    acc_im: [f32; FFT_N],
}

impl MonoConvolver {
    fn new() -> Self {
        Self {
            h0: [0.0; BLOCK],
            hist: [0.0; BLOCK],
            hist_pos: 0,
            h_re: Vec::new(),
            h_im: Vec::new(),
            fdl_re: Vec::new(),
            fdl_im: Vec::new(),
            fdl_pos: 0,
            in_block: [0.0; BLOCK],
            in_fill: 0,
            out_curr: [0.0; BLOCK],
            out_overlap: [0.0; BLOCK],
            fft_re: [0.0; FFT_N],
            fft_im: [0.0; FFT_N],
            acc_re: [0.0; FFT_N],
            acc_im: [0.0; FFT_N],
        }
    }

    fn load_ir(&mut self, ir: &[f32], fft: &Fft) {
        self.h0.fill(0.0);
        let n0 = ir.len().min(BLOCK);
        self.h0[..n0].copy_from_slice(&ir[..n0]);

        let tail_len = ir.len().saturating_sub(BLOCK);
        let num_tail = tail_len.div_ceil(BLOCK);
        self.h_re.clear();
        self.h_im.clear();
        self.h_re.reserve(num_tail);
        self.h_im.reserve(num_tail);

        for p in 0..num_tail {
            let start = BLOCK + p * BLOCK;
            let end = (start + BLOCK).min(ir.len());
            let mut re = [0.0_f32; FFT_N];
            let mut im = [0.0_f32; FFT_N];
            re[..end - start].copy_from_slice(&ir[start..end]);
            fft.run(&mut re, &mut im, false);
            self.h_re.push(re);
            self.h_im.push(im);
        }

        self.fdl_re.resize(num_tail, [0.0; FFT_N]);
        self.fdl_im.resize(num_tail, [0.0; FFT_N]);
        self.reset();
    }

    fn reset(&mut self) {
        self.hist.fill(0.0);
        self.hist_pos = 0;
        for b in &mut self.fdl_re {
            b.fill(0.0);
        }
        for b in &mut self.fdl_im {
            b.fill(0.0);
        }
        self.fdl_pos = 0;
        self.in_block.fill(0.0);
        self.in_fill = 0;
        self.out_curr.fill(0.0);
        self.out_overlap.fill(0.0);
    }

    #[inline]
    fn process_sample(&mut self, x: f32, fft: &Fft) -> f32 {
        // 1. Partition 0: direct FIR for zero-latency response.
        self.hist[self.hist_pos] = x;
        let mut y = 0.0_f32;
        let mut idx = self.hist_pos;
        for &hk in &self.h0 {
            y += hk * self.hist[idx];
            idx = if idx == 0 { BLOCK - 1 } else { idx - 1 };
        }
        self.hist_pos = if self.hist_pos + 1 == BLOCK { 0 } else { self.hist_pos + 1 };

        // 2. Add FFT tail output from previous blocks.
        let tail = self.out_curr[self.in_fill];
        self.in_block[self.in_fill] = x;
        self.in_fill += 1;

        if self.in_fill == BLOCK {
            self.in_fill = 0;
            self.advance_tail(fft);
        }

        y + tail
    }

    fn advance_tail(&mut self, fft: &Fft) {
        let num_tail = self.h_re.len();
        if num_tail == 0 {
            self.out_curr.fill(0.0);
            return;
        }

        // Forward FFT of the just-completed input block [in_block, 0..0].
        self.fft_re[..BLOCK].copy_from_slice(&self.in_block);
        self.fft_re[BLOCK..].fill(0.0);
        self.fft_im.fill(0.0);
        fft.run(&mut self.fft_re, &mut self.fft_im, false);

        // Store into Frequency Delay Line at current slot.
        self.fdl_re[self.fdl_pos] = self.fft_re;
        self.fdl_im[self.fdl_pos] = self.fft_im;

        // Complex multiply-accumulate across all tail partitions.
        self.acc_re.fill(0.0);
        self.acc_im.fill(0.0);
        let mut fdl_idx = self.fdl_pos;
        for p in 0..num_tail {
            let xr = &self.fdl_re[fdl_idx];
            let xi = &self.fdl_im[fdl_idx];
            let hr = &self.h_re[p];
            let hi = &self.h_im[p];
            for k in 0..FFT_N {
                self.acc_re[k] += xr[k] * hr[k] - xi[k] * hi[k];
                self.acc_im[k] += xr[k] * hi[k] + xi[k] * hr[k];
            }
            fdl_idx = if fdl_idx == 0 { num_tail - 1 } else { fdl_idx - 1 };
        }
        self.fdl_pos = if self.fdl_pos + 1 == num_tail { 0 } else { self.fdl_pos + 1 };

        // Inverse FFT and overlap-add into next block's output buffer.
        fft.run(&mut self.acc_re, &mut self.acc_im, true);
        for i in 0..BLOCK {
            self.out_curr[i] = self.out_overlap[i] + self.acc_re[i];
            self.out_overlap[i] = self.acc_re[BLOCK + i];
        }
    }
}

/// Simple 2-pole Butterworth biquad filter for wet Low-Cut (HPF) and High-Cut (LPF).
#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn set_hpf(&mut self, hz: f32, sr: f32) {
        let w = (TAU * hz.clamp(10.0, sr * 0.45) / sr).clamp(1e-4, PI - 1e-4);
        let cos_w = w.cos();
        let alpha = w.sin() / std::f32::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        self.b0 = ((1.0 + cos_w) * 0.5) / a0;
        self.b1 = -(1.0 + cos_w) / a0;
        self.b2 = self.b0;
        self.a1 = (-2.0 * cos_w) / a0;
        self.a2 = (1.0 - alpha) / a0;
    }

    fn set_lpf(&mut self, hz: f32, sr: f32) {
        let w = (TAU * hz.clamp(10.0, sr * 0.45) / sr).clamp(1e-4, PI - 1e-4);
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

pub struct Convolver {
    sample_rate: u32,
    settings: Settings,
    ir_key: Option<IrKey>,
    fft: Fft,
    conv_l: MonoConvolver,
    conv_r: MonoConvolver,
    pre_l: Vec<f32>,
    pre_r: Vec<f32>,
    pre_pos: usize,
    hpf_l: Biquad,
    hpf_r: Biquad,
    lpf_l: Biquad,
    lpf_r: Biquad,
}

impl Convolver {
    pub fn new(sample_rate: u32, settings: Settings) -> Self {
        let sr = sample_rate.max(8_000);
        let pre_cap = (MAX_PREDELAY_MS * sr as usize / 1000) + 16;
        let mut c = Self {
            sample_rate: sr,
            settings,
            ir_key: None,
            fft: Fft::new(FFT_N),
            conv_l: MonoConvolver::new(),
            conv_r: MonoConvolver::new(),
            pre_l: vec![0.0; pre_cap],
            pre_r: vec![0.0; pre_cap],
            pre_pos: 0,
            hpf_l: Biquad::default(),
            hpf_r: Biquad::default(),
            lpf_l: Biquad::default(),
            lpf_r: Biquad::default(),
        };
        c.update_filters();
        c.rebuild_ir_if_needed();
        c
    }

    pub fn set(&mut self, settings: Settings) {
        let filter_changed = self.settings.low_cut_hz != settings.low_cut_hz
            || self.settings.high_cut_hz != settings.high_cut_hz;
        self.settings = settings;
        if filter_changed {
            self.update_filters();
        }
        self.rebuild_ir_if_needed();
    }

    pub fn set_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(8_000);
        if sr != self.sample_rate {
            self.sample_rate = sr;
            let pre_cap = (MAX_PREDELAY_MS * sr as usize / 1000) + 16;
            self.pre_l.resize(pre_cap, 0.0);
            self.pre_r.resize(pre_cap, 0.0);
            self.update_filters();
            self.ir_key = None;
            self.rebuild_ir_if_needed();
        }
    }

    pub fn reset(&mut self) {
        self.conv_l.reset();
        self.conv_r.reset();
        self.pre_l.fill(0.0);
        self.pre_r.fill(0.0);
        self.pre_pos = 0;
        self.hpf_l.reset();
        self.hpf_r.reset();
        self.lpf_l.reset();
        self.lpf_r.reset();
    }

    fn update_filters(&mut self) {
        let sr = self.sample_rate as f32;
        self.hpf_l.set_hpf(f32::from(self.settings.low_cut_hz), sr);
        self.hpf_r.set_hpf(f32::from(self.settings.low_cut_hz), sr);
        self.lpf_l.set_lpf(f32::from(self.settings.high_cut_hz), sr);
        self.lpf_r.set_lpf(f32::from(self.settings.high_cut_hz), sr);
    }

    fn rebuild_ir_if_needed(&mut self) {
        let key = IrKey {
            space: self.settings.space,
            stretch: self.settings.stretch,
            decay: self.settings.decay,
            reverse: self.settings.reverse,
            sample_rate: self.sample_rate,
        };
        if self.ir_key == Some(key) {
            return;
        }
        let (ir_l, ir_r) = generate_ir(key.space, key.stretch, key.decay, key.reverse, key.sample_rate);
        self.conv_l.load_ir(&ir_l, &self.fft);
        self.conv_r.load_ir(&ir_r, &self.fft);
        self.ir_key = Some(key);
    }

    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        if frames == 0 {
            return;
        }
        let pre_len = self.pre_l.len();
        let pre_delay = ((usize::from(self.settings.predelay_ms) * self.sample_rate as usize) / 1000)
            .min(pre_len.saturating_sub(1));
        let dry_gain = f32::from(self.settings.dry) / 100.0;
        let wet_gain = f32::from(self.settings.wet) / 100.0;
        let width = f32::from(self.settings.width) / 100.0;
        let use_hpf = self.settings.low_cut_hz > 20;
        let use_lpf = self.settings.high_cut_hz < 20_000;

        for i in 0..frames {
            let in_l = left[i];
            let in_r = right[i];

            // Pre-delay circular buffer.
            self.pre_l[self.pre_pos] = in_l;
            self.pre_r[self.pre_pos] = in_r;
            let read_idx = (self.pre_pos + pre_len - pre_delay) % pre_len;
            let dl = self.pre_l[read_idx];
            let dr = self.pre_r[read_idx];
            self.pre_pos = if self.pre_pos + 1 == pre_len { 0 } else { self.pre_pos + 1 };

            // Zero-latency partitioned FFT convolution.
            let mut wl = self.conv_l.process_sample(dl, &self.fft);
            let mut wr = self.conv_r.process_sample(dr, &self.fft);

            // Wet tonal shaping.
            if use_hpf {
                wl = self.hpf_l.tick(wl);
                wr = self.hpf_r.tick(wr);
            }
            if use_lpf {
                wl = self.lpf_l.tick(wl);
                wr = self.lpf_r.tick(wr);
            }

            // Mid/Side stereo width.
            let mid = 0.5 * (wl + wr);
            let side = 0.5 * (wl - wr) * width;
            wl = mid + side;
            wr = mid - side;

            left[i] = in_l * dry_gain + wl * wet_gain;
            right[i] = in_r * dry_gain + wr * wet_gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_latency_partitioned_convolution_matches_direct_linear_convolution() {
        let fft = Fft::new(FFT_N);
        // Arbitrary multi-partition IR (900 samples > 3 * BLOCK).
        let ir: Vec<f32> = (0..900)
            .map(|i| ((i as f32 * 0.17).sin() * (-i as f32 / 300.0).exp()) * 0.5)
            .collect();
        let input: Vec<f32> = (0..1200)
            .map(|i| if i < 600 { (i as f32 * 0.11).cos() * 0.7 } else { 0.0 })
            .collect();

        let mut conv = MonoConvolver::new();
        conv.load_ir(&ir, &fft);
        let actual: Vec<f32> = input.iter().map(|&x| conv.process_sample(x, &fft)).collect();

        // Direct reference linear convolution.
        let mut max_err = 0.0_f32;
        for n in 0..input.len() {
            let mut expected = 0.0_f32;
            let k_max = n.min(ir.len() - 1);
            for k in 0..=k_max {
                expected += input[n - k] * ir[k];
            }
            max_err = max_err.max((actual[n] - expected).abs());
        }
        assert!(max_err < 1e-4, "partitioned FFT convolution drifted from direct convolution: max_err={max_err}");
    }

    #[test]
    fn convolver_produces_stereo_reverb_tail_and_respects_predelay() {
        let rate = 48_000;
        let mut c = Convolver::new(
            rate,
            Settings {
                space: 0, // Concert Hall
                predelay_ms: 50,
                dry: 0,
                wet: 100,
                ..Settings::default()
            },
        );
        let mut l = vec![0.0_f32; 12_000];
        let mut r = vec![0.0_f32; 12_000];
        l[0] = 1.0;
        r[0] = 1.0;
        c.process(&mut l, &mut r);

        // First 50 ms (= 2400 samples) must be silent due to pre-delay.
        let pre_peak = l[..2390].iter().fold(0.0_f32, |m, &v| m.max(v.abs()));
        assert!(pre_peak < 1e-6, "expected silence during pre-delay, got {pre_peak}");

        // Reverb tail after pre-delay must have strong stereo energy and L != R decorrelation.
        let tail_l: f32 = l[2400..].iter().map(|&v| v * v).sum();
        let tail_r: f32 = r[2400..].iter().map(|&v| v * v).sum();
        let diff: f32 = l[2400..].iter().zip(&r[2400..]).map(|(a, b)| (a - b).abs()).sum();
        assert!(tail_l > 0.05 && tail_r > 0.05, "reverb tail too quiet: L={tail_l}, R={tail_r}");
        assert!(diff > 0.5, "stereo IR should be decorrelated between L and R");
    }

    #[test]
    fn reverse_ir_builds_energy_toward_end_of_tail() {
        let (ir_l, _) = generate_ir(0, 100, 100, true, 48_000);
        let q = ir_l.len() / 4;
        let early: f32 = ir_l[..q].iter().map(|&v| v * v).sum();
        let late: f32 = ir_l[ir_l.len() - q..].iter().map(|&v| v * v).sum();
        assert!(late > early * 4.0, "reversed IR should swell toward end: early={early}, late={late}");
    }
}
