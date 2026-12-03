// Copyright (C) 2026 ItsAlphaNeon
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon's pitch tracker, for Tesla's Detect pitch regions: the YIN method (de Cheveigné and Kawahara, 2002) over
//! 46 ms frames, and the notes it finds held long enough. Lemon Studio's design (the original's detector was not
//! measured).
//!
// spec: plugins/tesla/README.md "Declicker, declipper modes, envelope tools and pitch regions in Tesla 1.6"

/// The frame (s) and hop (s) of the tracker; the lowest pitch it reports is the rate over half the frame (43 Hz).
const FRAME_S: f64 = 0.0464;
const HOP_S: f64 = 0.0232;
/// YIN's threshold on the cumulative-mean-normalized difference.
const YIN_THRESHOLD: f64 = 0.15;
/// Frames quieter than this (RMS, dBFS) have no pitch.
const QUIET_DB: f64 = -50.0;
/// The shortest note kept, in frames (about 70 ms).
const MIN_FRAMES: usize = 3;

/// The pitch of `x` (Hz) by YIN over its whole length (two periods of the lowest pitch must fit), `None` when it is
/// quiet or has no clear period.
pub fn yin(x: &[f32], rate: u32) -> Option<f64> {
    let w = x.len() / 2;
    if w < 4 {
        return None;
    }
    let rms = (x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
    if 20.0 * rms.max(1e-12).log10() < QUIET_DB {
        return None;
    }
    // Accumulate the cumulative-mean-normalized difference until the first acceptable local minimum.
    // Real-time callers avoid both allocation and scanning lags beyond the chosen pitch.
    let mut sum = 0.0;
    let (mut before, mut previous) = (1.0, 1.0);
    let mut found = false;
    let furthest = w - 1;
    let estimate = |lag: usize, a: f64, b: f64, c: f64| {
        let den = a - 2.0 * b + c;
        let shift = if den.abs() > 1e-12 { (0.5 * (a - c) / den).clamp(-1.0, 1.0) } else { 0.0 };
        f64::from(rate) / (lag as f64 + shift)
    };
    for lag in 1..=furthest {
        let distance = x[..w].iter().zip(&x[lag..lag + w])
            .map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2))
            .sum::<f64>();
        sum += distance;
        let cm = if sum > 0.0 { distance * lag as f64 / sum } else { 1.0 };
        if found && cm >= previous {
            return Some(estimate(lag - 1, before, previous, cm));
        }
        found |= lag >= 2 && cm < YIN_THRESHOLD;
        (before, previous) = (previous, cm);
    }
    found.then(|| estimate(furthest, before, previous, previous))
}

/// The MIDI note nearest `hz` (A4 at 440 Hz = 69).
pub fn note_of(hz: f64) -> i32 {
    semitones(hz).round() as i32
}

/// Pitch on the fractional MIDI note scale (A4 at 440 Hz = 69).
pub fn semitones(hz: f64) -> f64 {
    69.0 + 12.0 * (hz / 440.0).log2()
}

/// A note's name with FL's octave numbering (note 60 = "C5").
pub fn note_name(note: i32) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[note.rem_euclid(12) as usize], note.div_euclid(12))
}

/// The notes of a sound (the mean of `left` and `right`): runs of frames whose pitch rounds to the same note, at least
/// three frames (about 70 ms) long, as (first frame, frames, note). A run starts at its first frame's start and ends at
/// its last frame's hop.
pub fn regions(left: &[f32], right: &[f32], rate: u32) -> Vec<(usize, usize, i32)> {
    measured_regions(left, right, rate).into_iter()
        .map(|(start, length, pitch)| (start, length, pitch.round() as i32))
        .collect()
}

/// As `regions`, keeping the median measured pitch within each run on the fractional MIDI note scale.
pub fn measured_regions(left: &[f32], right: &[f32], rate: u32) -> Vec<(usize, usize, f64)> {
    let n = left.len().min(right.len());
    let frame = ((f64::from(rate) * FRAME_S).round() as usize).max(8);
    let hop = ((f64::from(rate) * HOP_S).round() as usize).max(1);
    let mono: Vec<f32> = (0..n).map(|i| 0.5 * (left[i] + right[i])).collect();
    let mut pitches: Vec<Option<f64>> = (0..)
        .map(|k| k * hop)
        .take_while(|&a| a + frame <= n)
        .map(|a| yin(&mono[a..a + frame], rate).map(semitones))
        .collect();
    let mut out = Vec::new();
    let mut k = 0;
    while k < pitches.len() {
        let Some(m) = pitches[k].map(f64::round) else {
            k += 1;
            continue;
        };
        let mut j = k;
        while j < pitches.len() && pitches[j].map(f64::round) == Some(m) {
            j += 1;
        }
        if j - k >= MIN_FRAMES {
            let a = k * hop;
            let b = ((j - 1) * hop + frame).min(n);
            let run = &mut pitches[k..j];
            let middle = run.len() / 2;
            let (_, median, _) = run.select_nth_unstable_by(middle, |a, b| a.unwrap().total_cmp(&b.unwrap()));
            out.push((a, b - a, median.unwrap()));
        }
        k = j;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, n: usize) -> Vec<f32> {
        (0..n).map(|i| (0.5 * (std::f64::consts::TAU * hz * i as f64 / 44100.0).sin()) as f32).collect()
    }

    #[test]
    fn yin_finds_a_sines_pitch() {
        let p = yin(&sine(220.0, 2048), 44100).unwrap();
        assert!((p - 220.0).abs() < 1.0, "{p}");
        assert_eq!(note_of(p), 57);
        assert_eq!(note_name(57), "A4");
        assert_eq!(note_name(60), "C5");
        assert_eq!(yin(&[0.0; 2048], 44100), None);
    }

    #[test]
    fn regions_follow_the_notes() {
        // A4 for half a second, silence, then E5 (76) for half a second.
        let mut x = sine(440.0, 22050);
        x.extend(vec![0.0; 11025]);
        x.extend(sine(659.255, 22050));
        let r = regions(&x, &x, 44100);
        assert_eq!(r.iter().map(|g| g.2).collect::<Vec<_>>(), vec![69, 76]);
        assert!(r[0].0 == 0 && (r[0].1 as i64 - 22050).abs() < 2100, "{r:?}");
        assert!((r[1].0 as i64 - 33075).abs() < 2100, "{r:?}");
    }
}
