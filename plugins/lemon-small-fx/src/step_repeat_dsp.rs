// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Tempo-addressed stereo playback of the most recent complete step.

pub(super) const STEPS: usize = 16;
const MAX_STEP_SECONDS: usize = 4;

pub(super) struct Settings {
    pub levels: [u8; STEPS],
    pub subdivisions: u8,
    pub amount: u8,
    pub edge_ms: u8,
    pub reverse: bool,
}

struct Frame {
    phase: f64,
    stereo: [f32; 2],
}

fn at_phase(frames: &[Frame], phase: f64, reverse: bool) -> [f32; 2] {
    let phase = if reverse {
        // Reflect around the first and last actual samples, so equal-rate steps reverse both endpoints exactly.
        frames[0].phase + frames[frames.len() - 1].phase - phase
    } else {
        phase
    };
    let i = frames.partition_point(|frame| frame.phase <= phase);
    if i == 0 {
        return frames[0].stereo;
    }
    if i == frames.len() {
        return frames[i - 1].stereo;
    }
    let (prev, next) = (&frames[i - 1], &frames[i]);
    let mix = ((phase - prev.phase) / (next.phase - prev.phase)) as f32;
    std::array::from_fn(|ch| prev.stereo[ch] + (next.stereo[ch] - prev.stereo[ch]) * mix)
}

pub(super) struct Repeat {
    settings: Settings,
    rate: u32,
    playing: bool,
    beat: f64,
    beat_per_frame: f64,
    next_frame: Option<i64>,
    step: Option<i64>,
    complete: bool,
    current: Vec<Frame>,
    previous: Vec<Frame>,
}

impl Repeat {
    pub fn new(rate: u32, settings: Settings) -> Self {
        let rate = rate.clamp(1, 384_000);
        let max = rate as usize * MAX_STEP_SECONDS;
        Self {
            settings, rate, playing: false, beat: 0.0, beat_per_frame: 0.0, next_frame: None,
            step: None, complete: false, current: Vec::with_capacity(max), previous: Vec::with_capacity(max),
        }
    }

    pub fn set(&mut self, settings: Settings) {
        if settings.subdivisions != self.settings.subdivisions {
            self.clear_steps();
        }
        self.settings = settings;
    }

    pub fn set_rate(&mut self, rate: u32) {
        let rate = rate.clamp(1, 384_000);
        if self.rate != rate {
            let max = rate as usize * MAX_STEP_SECONDS;
            self.current = Vec::with_capacity(max);
            self.previous = Vec::with_capacity(max);
            self.rate = rate;
        }
        self.reset();
    }

    fn clear_steps(&mut self) {
        self.step = None;
        self.complete = false;
        self.current.clear();
        self.previous.clear();
    }

    pub fn reset(&mut self) {
        self.clear_steps();
        self.playing = false;
        self.beat = 0.0;
        self.beat_per_frame = 0.0;
        self.next_frame = None;
    }

    pub fn follow(&mut self, playing: bool, beat: Option<f64>, frame: Option<i64>, tempo: Option<f64>) {
        if !playing {
            self.reset();
            return;
        }
        let tempo = tempo.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(120.0);
        let beat_per_frame = tempo / (60.0 * f64::from(self.rate));
        // The host can round tick lengths to whole samples. Prefer its sample position at steady tempo,
        // and compare beats too for musical wraps. Some hosts derive samples from beat position and tempo.
        let same_tempo = (beat_per_frame - self.beat_per_frame).abs() < 1e-10;
        let frame_jump = same_tempo && frame.zip(self.next_frame).is_some_and(|(now, next)| now.abs_diff(next) > 1);
        if let Some(beat) = beat.filter(|v| v.is_finite()) {
            let tolerance = 2.1 * beat_per_frame.max(self.beat_per_frame);
            if frame_jump || (beat - self.beat).abs() > tolerance {
                self.clear_steps();
            }
            self.beat = beat;
        } else if frame_jump {
            self.clear_steps();
            self.beat = 0.0;
        }
        self.next_frame = frame;
        self.beat_per_frame = beat_per_frame;
        self.playing = true;
    }

    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if !self.playing {
            return;
        }
        let subdivision = f64::from(self.settings.subdivisions);
        let period = self.beat_per_frame * subdivision;
        let amount = f32::from(self.settings.amount) / 100.0;
        let edge_frames = f64::from(self.rate) * f64::from(self.settings.edge_ms) / 1000.0;
        let edge = (edge_frames * period).min(0.5);
        let frames = left.len().min(right.len());
        for (offset, (left, right)) in left.iter_mut().zip(right).enumerate() {
            let position = (self.beat + offset as f64 * self.beat_per_frame) * subdivision;
            let step = (position + 1e-8).floor() as i64;
            // After an anchor rounds backwards by part of a frame, hold the current boundary for that frame.
            let step = self.step.map_or(step, |current| step.max(current));
            let phase = (position - step as f64).clamp(0.0, 1.0);
            if self.step != Some(step) {
                let adjacent = self.step.is_some_and(|prev| prev.saturating_add(1) == step);
                if self.complete && adjacent {
                    std::mem::swap(&mut self.current, &mut self.previous);
                } else {
                    self.previous.clear();
                }
                self.current.clear();
                self.complete = adjacent || phase <= period * 1.1;
                self.step = Some(step);
            }
            let stereo = [*left, *right];
            if self.complete {
                if self.current.len() < self.current.capacity() {
                    let phase = self.current.last().map_or(phase, |prev| phase.max(prev.phase));
                    self.current.push(Frame { phase, stereo });
                } else {
                    // The step outlasted the bounded capture history. Never replay a truncated step.
                    self.complete = false;
                }
            }
            let level = f32::from(self.settings.levels[step.rem_euclid(STEPS as i64) as usize]) / 100.0;
            if self.previous.is_empty() || level == 0.0 || amount == 0.0 {
                continue;
            }
            let wet = at_phase(&self.previous, phase, self.settings.reverse);
            let envelope = if edge > 0.0 { (phase.min(1.0 - phase) / edge).min(1.0) as f32 } else { 1.0 };
            let mix = amount * level * envelope;
            *left += (wet[0] - *left) * mix;
            *right += (wet[1] - *right) * mix;
        }
        self.beat += frames as f64 * self.beat_per_frame;
        self.next_frame = self.next_frame.map(|t| t.saturating_add(frames as i64));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(reverse: bool) -> Settings {
        Settings { levels: [100; STEPS], subdivisions: 1, amount: 100, edge_ms: 0, reverse }
    }

    fn source(count: usize) -> Vec<f32> {
        (0..count).map(|frame| (frame + 1) as f32 / 100.0).collect()
    }

    fn stereo(repeat: &mut Repeat, input: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let mut left = input.to_vec();
        let mut right = input.iter().map(|v| -v * 0.5).collect::<Vec<_>>();
        repeat.process(&mut left, &mut right);
        (left, right)
    }

    #[test]
    fn the_previous_input_repeats_or_reverses_at_the_grid_in_stereo() {
        for reverse in [false, true] {
            let mut repeat = Repeat::new(100, settings(reverse));
            let first = source(50);
            repeat.follow(true, Some(0.0), Some(0), Some(120.0));
            assert_eq!(stereo(&mut repeat, &first[..21]).0, first[..21]);
            repeat.follow(true, Some(0.42), Some(21), Some(120.0));
            assert_eq!(stereo(&mut repeat, &first[21..]).0, first[21..]);

            repeat.follow(true, Some(1.0), Some(50), Some(120.0));
            let (left, right) = stereo(&mut repeat, &[0.0; 50]);
            let mut expected = first.clone();
            if reverse {
                expected.reverse();
            }
            assert!(left.iter().zip(expected).all(|(l, expected)| (l - expected).abs() < 1e-7));
            assert!(left.iter().zip(right).all(|(l, r)| l * -0.5 == r));
            // The second captured step was silence even though the effect replayed the first step over it.
            repeat.follow(true, Some(2.0), Some(100), Some(120.0));
            assert_eq!(stereo(&mut repeat, &[0.5; 50]).0, [0.0; 50]);
        }
    }

    #[test]
    fn the_source_uses_beat_coordinates_through_a_tempo_change() {
        let mut repeat = Repeat::new(100, settings(false));
        repeat.follow(true, Some(0.0), Some(0), Some(120.0));
        let first: Vec<_> = (0..25).map(|frame| frame as f32 / 50.0).collect();
        stereo(&mut repeat, &first);
        repeat.follow(true, Some(0.5), Some(25), Some(60.0));
        let second: Vec<_> = (0..50).map(|frame| 0.5 + frame as f32 / 100.0).collect();
        stereo(&mut repeat, &second);
        repeat.follow(true, Some(1.0), Some(75), Some(120.0));
        let (left, _) = stereo(&mut repeat, &[0.0; 50]);
        for (frame, output) in left.into_iter().enumerate() {
            let expected = frame as f32 / 50.0;
            assert!((output - expected).abs() < 1e-6, "{frame}: {output} expected {expected}");
        }
    }

    #[test]
    fn seeks_loop_wraps_stop_and_rate_changes_discard_capture() {
        let mut repeat = Repeat::new(100, settings(true));
        repeat.follow(true, Some(0.0), Some(0), Some(120.0));
        stereo(&mut repeat, &source(75));
        repeat.follow(true, Some(4.5), Some(225), Some(120.0));
        assert_eq!(stereo(&mut repeat, &[0.2; 25]).0, [0.2; 25]);
        repeat.follow(true, Some(5.0), Some(250), Some(120.0));
        // The seek landed halfway through step 5. Only its following complete step is available.
        assert_eq!(stereo(&mut repeat, &[0.3; 50]).0, [0.3; 50]);
        repeat.follow(true, Some(6.0), Some(300), Some(120.0));
        assert!(stereo(&mut repeat, &[0.0; 50]).0.iter().all(|&v| (v - 0.3).abs() < 1e-7));
        repeat.follow(true, Some(2.0), Some(100), Some(120.0));
        assert_eq!(stereo(&mut repeat, &[0.4; 20]).0, [0.4; 20]);
        repeat.follow(false, Some(2.4), Some(120), Some(120.0));
        assert_eq!(stereo(&mut repeat, &[0.6; 10]).0, [0.6; 10]);
        repeat.follow(true, Some(0.0), Some(0), Some(120.0));
        stereo(&mut repeat, &source(50));
        repeat.set_rate(200);
        repeat.follow(true, Some(1.0), Some(100), Some(120.0));
        assert_eq!(stereo(&mut repeat, &[0.7; 100]).0, [0.7; 100]);
    }

    #[test]
    fn small_host_tick_rounding_keeps_capture_at_an_adjacent_step() {
        let mut repeat = Repeat::new(100, settings(false));
        repeat.follow(true, Some(0.0), Some(0), Some(120.0));
        stereo(&mut repeat, &[0.7; 50]);
        repeat.follow(true, Some(1.028), Some(50), Some(120.0));
        assert!(stereo(&mut repeat, &[0.3; 49]).0.iter().all(|&v| (v - 0.7).abs() < 1e-7));
        repeat.follow(true, Some(2.008), Some(99), Some(120.0));
        assert!(stereo(&mut repeat, &[0.0; 10]).0.iter().all(|&v| (v - 0.3).abs() < 1e-7));
    }

    #[test]
    fn a_subdivision_edit_and_an_overlong_step_leave_the_current_input_available() {
        let mut repeat = Repeat::new(100, settings(false));
        repeat.follow(true, Some(0.0), Some(0), Some(120.0));
        stereo(&mut repeat, &source(50));
        repeat.set(Settings { subdivisions: 2, ..settings(false) });
        repeat.follow(true, Some(1.0), Some(50), Some(120.0));
        assert_eq!(stereo(&mut repeat, &[0.1; 25]).0, [0.1; 25]);

        repeat.set(settings(false));
        repeat.follow(true, Some(0.0), Some(0), Some(12.0));
        stereo(&mut repeat, &[0.9; 500]);
        repeat.follow(true, Some(1.0), Some(500), Some(12.0));
        assert_eq!(stereo(&mut repeat, &[0.1; 100]).0, [0.1; 100]);
    }

    #[test]
    fn edge_fade_and_amount_blend_with_the_current_input() {
        let mut repeat = Repeat::new(1000, Settings { edge_ms: 4, amount: 50, ..settings(false) });
        repeat.follow(true, Some(0.0), Some(0), Some(120.0));
        stereo(&mut repeat, &[1.0; 500]);
        repeat.follow(true, Some(1.0), Some(500), Some(120.0));
        let (left, right) = stereo(&mut repeat, &[0.0; 500]);
        assert_eq!(&left[..5], &[0.0, 0.125, 0.25, 0.375, 0.5]);
        assert!((left[499] - 0.125).abs() < 1e-7);
        assert!(left.iter().zip(right).all(|(l, r)| l * -0.5 == r));
    }
}
