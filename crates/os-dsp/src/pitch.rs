// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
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
    let mono: Vec<f32> = left.iter().zip(right).map(|(l, r)| 0.5 * (l + r)).collect();
    let (frame, hop, mut pitches) = pitch_frames(&mono, rate);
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
        if let Some(pitch) = median_pitch(&mut pitches[k..j]) {
            let a = k * hop;
            out.push((a, (j - 1) * hop + frame - a, pitch));
        }
        k = j;
    }
    out
}

/// Note-shaped regions for tuning, where regular vibrato should remain in the same editable region.
/// Unvoiced frames always break a region. The guide detects sustained movements and the returned pitch is the
/// unfiltered median, so the amount of tuning does not depend on the amount of smoothing.
pub fn tuning_regions(mono: &[f32], rate: u32) -> Vec<(usize, usize, f64)> {
    let (frame, hop, mut pitches) = pitch_frames(mono, rate);
    let mut out = Vec::new();
    let mut offset = 0;
    for voiced in pitches.split_mut(Option::is_none) {
        if voiced.len() >= MIN_FRAMES {
            let splits = tuning_splits(voiced);
            let mut a = 0;
            for b in splits.into_iter().chain(std::iter::once(voiced.len())) {
                if let Some(pitch) = median_pitch(&mut voiced[a..b]) {
                    let start = (offset + a) * hop;
                    out.push((start, (offset + b - 1) * hop + frame - start, pitch));
                }
                a = b;
            }
        }
        offset += voiced.len() + 1;
    }
    out
}

fn pitch_frames(mono: &[f32], rate: u32) -> (usize, usize, Vec<Option<f64>>) {
    let frame = ((f64::from(rate) * FRAME_S).round() as usize).max(8);
    let hop = ((f64::from(rate) * HOP_S).round() as usize).max(1);
    let pitches = mono.windows(frame).step_by(hop).map(|frames| yin(frames, rate).map(semitones)).collect();
    (frame, hop, pitches)
}

fn median_pitch(voiced: &mut [Option<f64>]) -> Option<f64> {
    if voiced.len() < MIN_FRAMES {
        return None;
    }
    let (_, median, _) = voiced.select_nth_unstable_by(voiced.len() / 2, |a, b| a.unwrap().total_cmp(&b.unwrap()));
    *median
}

fn tuning_splits(voiced: &[Option<f64>]) -> Vec<usize> {
    let flat_near = |window: &[Option<f64>], center: f64| {
        window.iter().all(|value| (value.unwrap() - center).abs() <= 0.24)
    };
    let abrupt = (MIN_FRAMES..=voiced.len() - MIN_FRAMES).filter(|&i| {
        let (before, after) = (voiced[i - 1].unwrap(), voiced[i].unwrap());
        // Preserve a short clear pitch step even when smoothing would absorb it. A steep part of a vibrato
        // cycle does not have stable pitch readings immediately on both sides of the change.
        (after - before).abs() >= 0.55 && flat_near(&voiced[i - MIN_FRAMES..i], before)
            && flat_near(&voiced[i..i + MIN_FRAMES], after)
    });
    let mut out = Vec::new();
    let mut start = 0;
    for boundary in abrupt.chain(std::iter::once(voiced.len())) {
        if boundary - start < MIN_FRAMES {
            continue;
        }
        out.extend(sustained_splits(&voiced[start..boundary]).into_iter().map(|i| start + i));
        if boundary < voiced.len() {
            out.push(boundary);
        }
        start = boundary;
    }
    out
}

fn sustained_splits(voiced: &[Option<f64>]) -> Vec<usize> {
    // About one period of sung vibrato. Shorter windows at the edges never borrow from an unvoiced section.
    const HALF_WINDOW: usize = 4;
    const MOVE: f64 = 0.65;
    const STAY: f64 = 0.60;
    let guide: Vec<_> = (0..voiced.len()).map(|i| {
        let window = &voiced[i.saturating_sub(HALF_WINDOW)..(i + HALF_WINDOW + 1).min(voiced.len())];
        window.iter().map(|p| p.unwrap()).sum::<f64>() / window.len() as f64
    }).collect();
    let mut splits = Vec::new();
    let mut start = 0;
    let mut center = guide[0];
    for i in MIN_FRAMES..=guide.len().saturating_sub(MIN_FRAMES) {
        if i < start + MIN_FRAMES {
            continue;
        }
        let shift = guide[i] - center;
        if shift.abs() < MOVE || !guide[i..i + MIN_FRAMES].iter().all(|p| (p - center) * shift.signum() >= STAY) {
            continue;
        }
        // Place the boundary at the start of the transition, before its new center was confirmed.
        let split = (start + MIN_FRAMES..=i).rev()
            .find(|&j| (guide[j - 1] - center) * shift.signum() < shift.abs() * 0.65).unwrap_or(i);
        splits.push(split);
        start = split;
        center = guide[(i + HALF_WINDOW).min(guide.len() - 1)];
    }
    splits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, n: usize) -> Vec<f32> {
        (0..n).map(|i| (0.5 * (std::f64::consts::TAU * hz * i as f64 / 44100.0).sin()) as f32).collect()
    }

    #[test]
    fn tuning_preserves_a_short_adjacent_semitone_without_a_gap() {
        let rate = 12_000;
        let start = 4200;
        let end = start + 840;
        let mut phase = 0.0f64;
        let voiced: Vec<_> = (0..9250).map(|i| {
            let hz = if (start..end).contains(&i) { 233.082 } else { 220.0 };
            phase += hz * std::f64::consts::TAU / f64::from(rate);
            (0.25 * phase.sin() + 0.12 * (2.0 * phase + 0.25).sin()) as f32
        }).collect();
        let regions = tuning_regions(&voiced, rate);
        assert_eq!(regions.iter().map(|r| r.2.round() as i32).collect::<Vec<_>>(), [57, 58, 57]);
        let hop = 278;
        assert!(regions[1].0.abs_diff(start) < hop && regions[2].0.abs_diff(end) < hop, "{regions:?}");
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
