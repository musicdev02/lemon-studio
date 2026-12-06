// Copyright (C) 2026 Lemon Studio Dev
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Real-time DSP for **Lemon Gross Beat**: a tempo-synced Time & Volume envelope shaper
//! with a 2-bar circular stereo buffer, 4-point Hermite cubic interpolation, automatic
//! de-click crossfading across time discontinuities, and smoothed volume gating/ducking.

const MIN_BPM: f64 = 40.0;
const MAX_BPM: f64 = 400.0;
const DEFAULT_BPM: f64 = 120.0;
const MAX_BUFFER_BEATS: f64 = 8.0; // 2 full bars of history at 4/4
const JUMP_THRESHOLD_SAMPLES: f64 = 8.0;

pub const TIME_SLOT_NAMES: [&str; 12] = [
    "Empty",
    "Half Speed (1/2x)",
    "Tape Stop (1 Bar)",
    "Tape Stop (1/2 Bar)",
    "Slow Triplet (2/3x)",
    "Reverse (1 Beat)",
    "Reverse (1/2 Beat)",
    "Stutter 1/4",
    "Stutter 1/8",
    "Basic Scratch",
    "Turntableist",
    "Beat Skip",
];

pub const VOL_SLOT_NAMES: [&str; 10] = [
    "Empty",
    "Sidechain (1/4)",
    "Sidechain Heavy",
    "1/2 Beat Gate",
    "1/4 Beat Gate",
    "Trance Gate",
    "3-Beat Swell",
    "Saw Ramp Down",
    "Tremolo 1/8",
    "Offbeat Pump",
];

pub const SYNC_LEN_NAMES: [&str; 3] = ["1 Beat", "2 Beats", "1 Bar"];
pub const SYNC_LEN_BEATS: [f64; 3] = [1.0, 2.0, 4.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub time_slot: u8,
    pub vol_slot: u8,
    pub time_mix: u8,   // 0..=100
    pub vol_mix: u8,    // 0..=100
    pub attack_ms: u8,  // 0..=50
    pub release_ms: u8, // 0..=50
    pub declick_ms: u8, // 1..=30
    pub tension: i8,    // -100..=100
    pub sync_len: u8,   // 0=1 Beat, 1=2 Beats, 2=1 Bar
    pub wet_mix: u8,    // 0..=100
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            time_slot: 0,
            vol_slot: 0,
            time_mix: 100,
            vol_mix: 100,
            attack_ms: 5,
            release_ms: 10,
            declick_ms: 5,
            tension: 0,
            sync_len: 2,
            wet_mix: 100,
        }
    }
}

/// Applies Gross Beat-style curve tension (`-100..=100`) to a normalized `u` in `0.0..=1.0`.
#[inline]
pub fn apply_tension(u: f64, tension: i8) -> f64 {
    let u = u.clamp(0.0, 1.0);
    if tension == 0 {
        return u;
    }
    let exp = 2.0_f64.powf(f64::from(tension) / 50.0);
    u.powf(exp)
}

/// Evaluates the active Time Envelope at normalized pattern phase `phase` in `[0.0, 1.0)`,
/// returning the read-head delay in **beats** behind the live write head (`>= 0.0`).
///
/// A delay of `0.0` is live 1:1 passthrough; a delay increasing at slope `+0.5` beats/beat
/// plays audio at half speed (`1/2x`); a delay increasing at slope `+2.0` beats/beat plays
/// audio in reverse (`-1x`).
pub fn eval_time_delay_beats(slot: u8, phase: f64, loop_beats: f64, tension: i8) -> f64 {
    let p = phase.rem_euclid(1.0);
    let beat = p * loop_beats;
    let max_delay = loop_beats.min(4.0);
    let d = match slot {
        0 => 0.0, // Empty (1:1 live)
        1 => {
            // Half Speed (1/2x): resets every 2 beats (or loop_beats if shorter)
            let span = loop_beats.min(2.0);
            let local = beat % span;
            let u = apply_tension(local / span, tension);
            0.5 * span * u
        }
        2 => {
            // Tape Stop (1 Bar): quadratic deceleration from 1x down to 0x over the loop
            let u = apply_tension(p, tension);
            0.5 * loop_beats * u * u
        }
        3 => {
            // Tape Stop (1/2 Bar): decelerates over first half, holds stopped, resets
            let span = (loop_beats * 0.5).max(0.5);
            let local = beat % span;
            let u = apply_tension(local / span, tension);
            0.5 * span * u * u
        }
        4 => {
            // Slow Triplet (2/3x): slope +1/3 beats/beat
            let span = loop_beats.min(3.0);
            let local = beat % span;
            let u = apply_tension(local / span, tension);
            (span / 3.0) * u
        }
        5 => {
            // Reverse (1 Beat): plays each beat backward (slope +2.0 over 1 beat)
            let local = beat % 1.0;
            let u = apply_tension(local, tension);
            2.0 * u
        }
        6 => {
            // Reverse (1/2 Beat): plays each 1/2 beat backward
            let local = beat % 0.5;
            let u = apply_tension(local / 0.5, tension);
            u
        }
        7 => {
            // Stutter 1/4: repeats the first 1/4 beat four times per beat
            let in_beat = beat % 1.0;
            let slice = (in_beat * 4.0).floor();
            slice * 0.25
        }
        8 => {
            // Stutter 1/8: repeats the first 1/8 beat eight times per beat
            let in_beat = beat % 1.0;
            let slice = (in_beat * 8.0).floor();
            slice * 0.125
        }
        9 => {
            // Basic Scratch: baby-scratch scrub forward/back within each beat
            let in_beat = beat % 1.0;
            if in_beat < 0.25 {
                0.0
            } else if in_beat < 0.50 {
                // Scrub backward at -1x (slope +2.0)
                let u = apply_tension((in_beat - 0.25) / 0.25, tension);
                0.5 * u
            } else if in_beat < 0.75 {
                // Scrub forward back toward live (slope -1.0 -> +2x speed)
                let u = apply_tension((in_beat - 0.50) / 0.25, tension);
                0.5 * (1.0 - u)
            } else {
                // Quick back-spin tail
                let u = apply_tension((in_beat - 0.75) / 0.25, tension);
                0.375 * u
            }
        }
        10 => {
            // Turntableist: 2-beat live + scratch + half-speed drop
            let b = beat % loop_beats.max(1.0);
            let q = b / loop_beats.max(1.0);
            if q < 0.25 {
                0.0
            } else if q < 0.50 {
                let u = (q - 0.25) / 0.25;
                0.5 * (u * 2.0 * std::f64::consts::PI).sin().abs() * loop_beats * 0.25
            } else if q < 0.75 {
                let u = apply_tension((q - 0.50) / 0.25, tension);
                0.5 * loop_beats * 0.25 * u
            } else {
                let u = apply_tension((q - 0.75) / 0.25, tension);
                0.5 * loop_beats * 0.25 * (1.0 + u)
            }
        }
        11 => {
            // Beat Skip: rhythmic syncopated beat jumps
            let step = ((beat * 2.0).floor() as usize) % 8;
            match step {
                0 | 1 => 0.0,
                2 => 0.5,
                3 => 0.5,
                4 => 0.0,
                5 => 1.0,
                6 => 0.5,
                _ => 1.5,
            }
        }
        _ => 0.0,
    };
    d.clamp(0.0, max_delay)
}

/// Evaluates the active Volume Envelope at normalized pattern phase `phase` in `[0.0, 1.0)`,
/// returning linear gain in `[0.0, 1.0]`.
pub fn eval_volume_gain(slot: u8, phase: f64, loop_beats: f64, tension: i8) -> f64 {
    let p = phase.rem_euclid(1.0);
    let beat = p * loop_beats;
    let g = match slot {
        0 => 1.0, // Empty (unity)
        1 => {
            // Sidechain (1/4): ducks to 0 on every beat downbeat, recovers smoothly
            let local = beat % 1.0;
            let u = apply_tension(local, tension);
            u.sqrt()
        }
        2 => {
            // Sidechain Heavy: deeper, longer ducking curve
            let local = beat % 1.0;
            if local < 0.15 {
                0.0
            } else {
                let u = apply_tension((local - 0.15) / 0.85, tension);
                u * u
            }
        }
        3 => {
            // 1/2 Beat Gate: alternating on/off every half beat
            if (beat % 1.0) < 0.5 { 1.0 } else { 0.0 }
        }
        4 => {
            // 1/4 Beat Gate: crisp 16th-note gate
            if (beat % 0.5) < 0.25 { 1.0 } else { 0.0 }
        }
        5 => {
            // Trance Gate: classic 16-step rhythmic trance pattern
            const PATTERN: [u8; 16] = [1, 0, 1, 1, 0, 1, 0, 1, 1, 0, 1, 1, 0, 1, 0, 0];
            let step = ((p * 16.0).floor() as usize) % 16;
            if PATTERN[step] != 0 { 1.0 } else { 0.0 }
        }
        6 => {
            // 3-Beat Swell: crescendo over first 75%, drop on final quarter
            if p < 0.75 {
                apply_tension(p / 0.75, tension)
            } else {
                0.0
            }
        }
        7 => {
            // Saw Ramp Down: percussive decay every 1/2 beat
            let local = (beat % 0.5) / 0.5;
            1.0 - apply_tension(local, tension)
        }
        8 => {
            // Tremolo 1/8: sinusoidal modulation at 2 cycles per beat
            let local = (beat * 2.0) % 1.0;
            0.5 + 0.5 * (local * std::f64::consts::TAU).cos()
        }
        9 => {
            // Offbeat Pump: ducks on the "and" (+0.5 beat)
            let local = (beat + 0.5) % 1.0;
            apply_tension(local, tension)
        }
        _ => 1.0,
    };
    g.clamp(0.0, 1.0)
}

/// 4-point Hermite cubic interpolation on a circular buffer.
#[inline]
fn read_hermite(buf: &[f32], pos: f64) -> f32 {
    let len = buf.len();
    if len == 0 {
        return 0.0;
    }
    let len_f = len as f64;
    let wrapped = pos.rem_euclid(len_f);
    let idx = wrapped.floor() as usize;
    let frac = (wrapped - idx as f64) as f32;

    let i0 = (idx + len - 1) % len;
    let i1 = idx % len;
    let i2 = (idx + 1) % len;
    let i3 = (idx + 2) % len;

    let y0 = buf[i0];
    let y1 = buf[i1];
    let y2 = buf[i2];
    let y3 = buf[i3];

    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * frac + c2) * frac + c1) * frac + c0
}

pub struct GrossBeat {
    sample_rate: u32,
    settings: Settings,
    ring_l: Vec<f32>,
    ring_r: Vec<f32>,
    write_pos: usize,

    // Transport / phase tracking
    bpm: f64,
    phase_beats: f64,
    playing: bool,
    last_transport_samples: Option<i64>,

    // De-click crossfade state
    prev_delay_samples: f64,
    xfade_delay_samples: f64,
    xfade_remaining: usize,
    xfade_total: usize,

    // Smoothed volume envelope follower
    env_gain: f64,
}

impl GrossBeat {
    pub fn new(sample_rate: u32, settings: Settings) -> Self {
        let rate = sample_rate.max(8_000);
        let cap = buffer_capacity(rate);
        Self {
            sample_rate: rate,
            settings,
            ring_l: vec![0.0; cap],
            ring_r: vec![0.0; cap],
            write_pos: 0,
            bpm: DEFAULT_BPM,
            phase_beats: 0.0,
            playing: false,
            last_transport_samples: None,
            prev_delay_samples: 0.0,
            xfade_delay_samples: 0.0,
            xfade_remaining: 0,
            xfade_total: 1,
            env_gain: 1.0,
        }
    }

    pub fn set(&mut self, settings: Settings) {
        self.settings = settings;
    }

    pub fn set_rate(&mut self, sample_rate: u32) {
        let rate = sample_rate.max(8_000);
        if rate != self.sample_rate {
            self.sample_rate = rate;
            let cap = buffer_capacity(rate);
            self.ring_l.resize(cap, 0.0);
            self.ring_r.resize(cap, 0.0);
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        self.ring_l.fill(0.0);
        self.ring_r.fill(0.0);
        self.write_pos = 0;
        self.phase_beats = 0.0;
        self.last_transport_samples = None;
        self.prev_delay_samples = 0.0;
        self.xfade_delay_samples = 0.0;
        self.xfade_remaining = 0;
        self.xfade_total = 1;
        self.env_gain = 1.0;
    }

    pub fn follow(&mut self, playing: bool, pos_beats: Option<f64>, pos_samples: Option<i64>, tempo: Option<f64>) {
        if let Some(t) = tempo
            && t.is_finite()
            && t > 0.0
        {
            self.bpm = t.clamp(MIN_BPM, MAX_BPM);
        }
        self.playing = playing;
        if let Some(beats) = pos_beats
            && beats.is_finite()
        {
            // Resync beat phase when transport jumps or starts
            let jumped = match (self.last_transport_samples, pos_samples) {
                (Some(prev), Some(curr)) => (curr - prev).abs() > self.sample_rate as i64 / 4,
                (None, Some(_)) => true,
                _ => false,
            };
            if jumped || (self.phase_beats - beats).abs() > 0.02 {
                self.phase_beats = beats.max(0.0);
            }
        }
        self.last_transport_samples = pos_samples;
    }

    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        if frames == 0 {
            return;
        }
        let sr = f64::from(self.sample_rate);
        let cap = self.ring_l.len();
        let max_delay_samples = (cap.saturating_sub(4)) as f64;
        let samples_per_beat = sr * 60.0 / self.bpm;
        let beats_per_sample = self.bpm / (60.0 * sr);
        let loop_beats = SYNC_LEN_BEATS[(self.settings.sync_len as usize).min(SYNC_LEN_BEATS.len() - 1)];

        let time_mix = f32::from(self.settings.time_mix) / 100.0;
        let vol_mix = f64::from(self.settings.vol_mix) / 100.0;
        let wet_mix = f32::from(self.settings.wet_mix) / 100.0;

        let atk_coeff = smoothing_coeff(self.settings.attack_ms, sr);
        let rel_coeff = smoothing_coeff(self.settings.release_ms, sr);
        let declick_samples = ((f64::from(self.settings.declick_ms.max(1)) * 0.001 * sr).round() as usize).max(1);

        for i in 0..frames {
            let dry_l = left[i];
            let dry_r = right[i];

            // Record live audio into the circular buffer.
            self.ring_l[self.write_pos] = dry_l;
            self.ring_r[self.write_pos] = dry_r;

            let phase = (self.phase_beats / loop_beats).rem_euclid(1.0);
            let delay_beats = eval_time_delay_beats(self.settings.time_slot, phase, loop_beats, self.settings.tension);
            let target_delay = (delay_beats * samples_per_beat).clamp(0.0, max_delay_samples);

            // Trigger cosine de-click crossfade if the time envelope jumped discontinuously.
            if (target_delay - self.prev_delay_samples).abs() > JUMP_THRESHOLD_SAMPLES {
                self.xfade_delay_samples = self.prev_delay_samples;
                self.xfade_total = declick_samples;
                self.xfade_remaining = declick_samples;
            }
            self.prev_delay_samples = target_delay;

            let wp = self.write_pos as f64;
            let (mut time_l, mut time_r) = if target_delay <= 0.0001 {
                (dry_l, dry_r)
            } else {
                let rpos = wp - target_delay;
                (read_hermite(&self.ring_l, rpos), read_hermite(&self.ring_r, rpos))
            };

            if self.xfade_remaining > 0 {
                let old_pos = wp - self.xfade_delay_samples;
                let old_l = read_hermite(&self.ring_l, old_pos);
                let old_r = read_hermite(&self.ring_r, old_pos);
                let t = 1.0 - (self.xfade_remaining as f32 / self.xfade_total as f32);
                let fade = 0.5 - 0.5 * (t * std::f32::consts::PI).cos();
                time_l = old_l + (time_l - old_l) * fade;
                time_r = old_r + (time_r - old_r) * fade;
                self.xfade_remaining -= 1;
            }

            // Blend time-shaped signal with dry via Time Mix.
            let shaped_l = dry_l + (time_l - dry_l) * time_mix;
            let shaped_r = dry_r + (time_r - dry_r) * time_mix;

            // Evaluate & smooth Volume Envelope.
            let raw_vol = eval_volume_gain(self.settings.vol_slot, phase, loop_beats, self.settings.tension);
            let target_vol = 1.0 + (raw_vol - 1.0) * vol_mix;
            let coeff = if target_vol > self.env_gain { atk_coeff } else { rel_coeff };
            self.env_gain += (target_vol - self.env_gain) * coeff;

            let wet_l = shaped_l * self.env_gain as f32;
            let wet_r = shaped_r * self.env_gain as f32;

            left[i] = dry_l + (wet_l - dry_l) * wet_mix;
            right[i] = dry_r + (wet_r - dry_r) * wet_mix;

            self.write_pos += 1;
            if self.write_pos >= cap {
                self.write_pos = 0;
            }
            self.phase_beats += beats_per_sample;
        }
        if let Some(pos) = self.last_transport_samples {
            self.last_transport_samples = Some(pos + frames as i64);
        }
    }
}

#[inline]
fn smoothing_coeff(ms: u8, sample_rate: f64) -> f64 {
    if ms == 0 {
        1.0
    } else {
        1.0 - (-1.0 / (f64::from(ms) * 0.001 * sample_rate)).exp()
    }
}

fn buffer_capacity(sample_rate: u32) -> usize {
    let max_seconds = MAX_BUFFER_BEATS * 60.0 / MIN_BPM;
    (f64::from(sample_rate) * max_seconds).ceil() as usize + 16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_slots_pass_audio_unchanged() {
        let mut gb = GrossBeat::new(48_000, Settings::default());
        gb.follow(true, Some(0.0), Some(0), Some(120.0));
        let mut l: Vec<f32> = (0..1024).map(|i| (i as f32 * 0.03).sin()).collect();
        let mut r: Vec<f32> = (0..1024).map(|i| (i as f32 * 0.05).cos()).collect();
        let (orig_l, orig_r) = (l.clone(), r.clone());
        gb.process(&mut l, &mut r);
        for i in 0..1024 {
            assert!((l[i] - orig_l[i]).abs() < 1e-6, "left mismatch at {i}");
            assert!((r[i] - orig_r[i]).abs() < 1e-6, "right mismatch at {i}");
        }
    }

    #[test]
    fn half_speed_halves_input_frequency() {
        let rate = 48_000;
        let mut gb = GrossBeat::new(
            rate,
            Settings {
                time_slot: 1, // Half Speed (1/2x)
                declick_ms: 1,
                ..Settings::default()
            },
        );
        gb.follow(true, Some(0.0), Some(0), Some(120.0));
        // 1 beat at 120 BPM = 24_000 samples. Feed a 440 Hz sine wave.
        let n = 24_000;
        let mut l: Vec<f32> = (0..n)
            .map(|i| (std::f64::consts::TAU * 440.0 * i as f64 / f64::from(rate)).sin() as f32)
            .collect();
        let mut r = l.clone();
        gb.process(&mut l, &mut r);

        // Measure DFT energy at 220 Hz (half speed) vs 440 Hz (original) over the middle of the beat.
        let energy = |hz: f64| {
            let slice = &l[4_000..20_000];
            let (s, c) = slice.iter().enumerate().fold((0.0, 0.0), |(s, c), (i, &v)| {
                let (sn, cs) = (std::f64::consts::TAU * hz * i as f64 / f64::from(rate)).sin_cos();
                (s + sn * f64::from(v), c + cs * f64::from(v))
            });
            s.hypot(c) * 2.0 / slice.len() as f64
        };
        let e220 = energy(220.0);
        let e440 = energy(440.0);
        assert!(e220 > 0.85 && e440 < 0.05, "expected 220 Hz dominant: e220={e220}, e440={e440}");
    }

    #[test]
    fn sidechain_ducks_downbeat_and_recovers() {
        let rate = 48_000;
        let mut gb = GrossBeat::new(
            rate,
            Settings {
                vol_slot: 1, // Sidechain (1/4)
                attack_ms: 2,
                release_ms: 2,
                ..Settings::default()
            },
        );
        gb.follow(true, Some(0.0), Some(0), Some(120.0));
        let mut l = vec![1.0_f32; 24_000]; // 1 beat at 120 BPM
        let mut r = l.clone();
        gb.process(&mut l, &mut r);
        assert!(l[500] < 0.35, "downbeat should be ducked: {}", l[500]);
        assert!(l[22_000] > 0.90, "end of beat should recover: {}", l[22_000]);
    }

    #[test]
    fn trance_gate_mutes_closed_steps() {
        let rate = 48_000;
        let mut gb = GrossBeat::new(
            rate,
            Settings {
                vol_slot: 5, // Trance Gate
                attack_ms: 0,
                release_ms: 0,
                sync_len: 2, // 1 Bar = 4 beats = 96_000 samples at 120 BPM (6_000 samples/step)
                ..Settings::default()
            },
        );
        gb.follow(true, Some(0.0), Some(0), Some(120.0));
        let mut l = vec![1.0_f32; 12_000]; // Step 0 (open) + Step 1 (closed)
        let mut r = l.clone();
        gb.process(&mut l, &mut r);
        assert!((l[3_000] - 1.0).abs() < 1e-4, "step 0 should pass");
        assert!(l[9_000].abs() < 1e-4, "step 1 should be muted");
    }
}
