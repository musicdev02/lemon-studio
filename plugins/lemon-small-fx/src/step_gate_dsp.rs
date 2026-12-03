// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Beat-addressed stereo gain for Lemon Step Gate.

const STEPS: usize = 16;

pub(super) struct Settings {
    pub levels: [u8; STEPS],
    pub subdivisions: u8,
    pub amount: u8,
    pub edge_ms: u8,
}

pub(super) struct Gate {
    settings: Settings,
    rate: u32,
    playing: bool,
    beat: f64,
    beat_per_frame: f64,
    gain: Option<f32>,
    target: f32,
    remaining: u32,
}

impl Gate {
    pub fn new(rate: u32, settings: Settings) -> Self {
        Self {
            settings,
            rate: rate.max(1),
            playing: false,
            beat: 0.0,
            beat_per_frame: 0.0,
            gain: None,
            target: 1.0,
            remaining: 0,
        }
    }

    pub fn set(&mut self, settings: Settings) {
        self.settings = settings;
    }

    pub fn set_rate(&mut self, rate: u32) {
        self.rate = rate.max(1);
    }

    pub fn reset(&mut self) {
        self.playing = false;
        self.beat = 0.0;
        self.gain = None;
        self.remaining = 0;
    }

    pub fn follow(&mut self, playing: bool, beat: Option<f64>, tempo: Option<f64>) {
        if !playing {
            self.reset();
            return;
        }
        let tempo = tempo.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(120.0);
        self.beat_per_frame = tempo / (60.0 * f64::from(self.rate));
        if let Some(beat) = beat.filter(|v| v.is_finite()) {
            // Joins and sample-accurate automation splits can round the host's beat fraction. A real
            // seek or loop jump should enter its destination step directly, without a ramp from the old one.
            let jumped = (beat - self.beat).abs() > self.beat_per_frame * 0.5;
            if jumped {
                self.gain = None;
                self.remaining = 0;
            }
            self.beat = beat;
        }
        self.playing = true;
    }

    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if !self.playing {
            return;
        }
        let subdivision = f64::from(self.settings.subdivisions);
        let amount = f32::from(self.settings.amount) / 100.0;
        let fade = u32::from(self.settings.edge_ms).saturating_mul(self.rate).div_ceil(1_000);
        let frames = left.len().min(right.len());
        for (frame, (left, right)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            let phase = (self.beat + frame as f64 * self.beat_per_frame) * subdivision;
            let step = ((phase + 1e-8).floor() as i64).rem_euclid(STEPS as i64) as usize;
            let level = f32::from(self.settings.levels[step]) / 100.0;
            let target = 1.0 - amount * (1.0 - level);
            if self.target != target {
                self.target = target;
                self.remaining = fade;
            }
            let mut gain = self.gain.unwrap_or(target);
            if self.remaining > 0 {
                gain += (target - gain) / self.remaining as f32;
                self.remaining -= 1;
            } else {
                gain = target;
            }
            self.gain = Some(gain);
            *left *= gain;
            *right *= gain;
        }
        self.beat += frames as f64 * self.beat_per_frame;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(edge_ms: u8) -> Settings {
        let mut levels = [0; STEPS];
        levels[0] = 100;
        levels[2] = 50;
        levels[15] = 25;
        Settings { levels, subdivisions: 4, amount: 100, edge_ms }
    }

    fn audio(gate: &mut Gate, count: usize) -> (Vec<f32>, Vec<f32>) {
        let (mut left, mut right) = (vec![1.0; count], vec![-0.5; count]);
        gate.process(&mut left, &mut right);
        (left, right)
    }

    #[test]
    fn signed_output_follows_music_through_chunking_and_a_tempo_change() {
        let mut gate = Gate::new(48_000, settings(0));
        gate.follow(true, Some(0.0), Some(120.0));
        let (left, right) = audio(&mut gate, 4000);
        assert!(left.iter().all(|&v| v == 1.0) && right.iter().all(|&v| v == -0.5));
        gate.follow(true, Some(1.0 / 6.0), Some(120.0));
        let (left, right) = audio(&mut gate, 2001);
        assert_eq!((left[1999], right[1999], left[2000], right[2000]), (1.0, -0.5, 0.0, 0.0));

        gate.follow(true, Some(6001.0 / 24000.0), Some(60.0));
        let (left, right) = audio(&mut gate, 12_000);
        assert_eq!((left[11_997], right[11_997], left[11_998], right[11_998]), (0.0, 0.0, 0.5, -0.25));
    }

    #[test]
    fn seeks_loops_and_stops_take_the_new_position_without_stale_gain() {
        let mut gate = Gate::new(48_000, settings(8));
        gate.follow(true, Some(0.28), Some(120.0));
        assert_eq!(audio(&mut gate, 1), (vec![0.0], vec![0.0]));
        gate.follow(true, Some(-0.125), Some(120.0));
        assert_eq!(audio(&mut gate, 1), (vec![0.25], vec![-0.125]));
        gate.follow(true, Some(0.0), Some(120.0));
        assert_eq!(audio(&mut gate, 1), (vec![1.0], vec![-0.5]));
        gate.follow(false, Some(0.28), Some(120.0));
        assert_eq!(audio(&mut gate, 1), (vec![1.0], vec![-0.5]));
    }

    #[test]
    fn edge_ramps_are_continuous_across_audio_blocks() {
        let mut gate = Gate::new(48_000, settings(1));
        gate.follow(true, Some(5999.0 / 24000.0), Some(120.0));
        let (left, _) = audio(&mut gate, 24);
        assert_eq!(left[0], 1.0);
        assert!((left[23] - 25.0 / 48.0).abs() < 1e-6);
        gate.follow(true, Some(6023.0 / 24000.0), Some(120.0));
        let (left, _) = audio(&mut gate, 26);
        assert!((left[0] - 24.0 / 48.0).abs() < 1e-6);
        assert_eq!(left[25], 0.0);
    }

    #[test]
    fn amount_blends_with_dry_and_an_unpositioned_clock_can_continue() {
        let mut state = settings(0);
        state.amount = 50;
        let mut gate = Gate::new(8_000, state);
        gate.follow(true, None, None);
        let (left, _) = audio(&mut gate, 1000);
        assert_eq!(left[999], 1.0);
        gate.follow(true, None, None);
        assert_eq!(audio(&mut gate, 1), (vec![0.5], vec![-0.25]));
    }
}
