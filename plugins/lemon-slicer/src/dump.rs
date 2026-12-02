// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The dump to the piano roll: one note per slice, in slice order, on the slice's key at velocity 100, placed by the
//! loop's beats (Normal) or by the slice's time at the project's tempo (Original length). Positions are in beats; the
//! host rounds them to its ticks.
//!
// spec: plugins/fruity-slicer.md §4, plugins/lemon-slicer.md §4

use os_hostlink::NoteOut;

use crate::state::{State, T_AUTO_DUMP};

/// The velocity of dumped notes.
pub const VELOCITY: u8 = 100;

/// The operation to apply to the slice sequence before sending it to the piano roll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Reverse,
    Random,
    Flatten,
    ShiftUp,
    ShiftDown,
    Quantize,
    Swing,
    Accentuate,
    PitchUp,
    Widen,
    Crazy,
    StutterHalf,
    StutterQuarter,
    Original,
}

impl Mode {
    pub const MENU: [(&'static str, Self); 15] = [
        ("Normal", Self::Normal), ("Reverse", Self::Reverse), ("Random", Self::Random),
        ("Flatten (groove)", Self::Flatten), ("Shift up", Self::ShiftUp), ("Shift down", Self::ShiftDown),
        ("Quantize", Self::Quantize), ("Swing", Self::Swing), ("Accentuate beat", Self::Accentuate),
        ("Pitch up beat", Self::PitchUp), ("Widen stereo", Self::Widen), ("Crazy", Self::Crazy),
        ("Stutter (half)", Self::StutterHalf), ("Stutter (quarter)", Self::StutterQuarter), ("Original length", Self::Original),
    ];
}

/// The notes for the slices of `st` whose starts are at `beat(start)`; the last ends at `beat(frames)`.
fn notes(st: &State, frames: usize, beat: impl Fn(f64) -> f64) -> Vec<NoteOut> {
    let n = st.slices.len();
    (0..n)
        .filter_map(|i| {
            let start = f64::from(st.slices[i].start).min(frames as f64);
            let end = st.slices.get(i + 1).map_or(frames as f64, |s| f64::from(s.start).min(frames as f64));
            let key = u8::try_from(st.key_of(i)).ok().filter(|&k| k < 128)?;
            Some(NoteOut { start: beat(start), end: beat(end.max(start)), key, velocity: VELOCITY, ..Default::default() })
        })
        .collect()
}

/// Normal: slice `i` at start / frames × the loop's beats; the notes fill the loop's beats whatever the tempo.
pub fn normal(st: &State, frames: usize) -> Vec<NoteOut> {
    if frames == 0 {
        return Vec::new();
    }
    let beats = st.beats();
    notes(st, frames, |f| f / frames as f64 * beats)
}

/// The normal dump after a user loads a loop or changes its timing, when Auto dump is on.
pub fn automatic(st: &State, frames: usize) -> Vec<NoteOut> {
    if st.switch(T_AUTO_DUMP) { normal(st, frames) } else { Vec::new() }
}

/// Original length: slice `i` at its time in seconds at the project's `tempo`, start / rate × tempo / 60 beats.
pub fn original(st: &State, frames: usize, rate: u32, tempo: f64) -> Vec<NoteOut> {
    if frames == 0 || rate == 0 {
        return Vec::new();
    }
    notes(st, frames, |f| f / f64::from(rate) * tempo / 60.0)
}

/// Applies a dump mode to a loop in beat coordinates. Random modes use a caller-supplied seed.
pub fn apply(st: &State, frames: usize, rate: u32, tempo: f64, mode: Mode, seed: u64) -> Vec<NoteOut> {
    if mode == Mode::Original {
        return original(st, frames, rate, tempo);
    }
    let mut notes = normal(st, frames);
    if notes.is_empty() {
        return notes;
    }
    let mut rng = seed;
    let mut random = |n: usize| {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((rng >> 32) % n as u64) as usize
    };
    match mode {
        Mode::Reverse | Mode::Random | Mode::Flatten | Mode::ShiftUp | Mode::ShiftDown => {
            let mut keys: Vec<_> = notes.iter().map(|n| n.key).collect();
            match mode {
                Mode::Reverse => keys.reverse(),
                Mode::Random => {
                    for i in (1..keys.len()).rev() {
                        keys.swap(i, random(i + 1));
                    }
                }
                Mode::Flatten => {
                    let first = keys[0];
                    keys.fill(first);
                }
                Mode::ShiftUp => keys.rotate_left(1),
                Mode::ShiftDown => keys.rotate_right(1),
                _ => unreachable!(),
            }
            for (note, key) in notes.iter_mut().zip(keys) {
                note.key = key;
            }
        }
        Mode::Quantize | Mode::Swing => {
            let end = notes.last().unwrap().end;
            let grid = 0.25;
            for note in &mut notes {
                let step = (note.start / grid).round() as u32;
                let start = f64::from(step) * grid;
                let swing = if mode == Mode::Swing && step % 2 == 1 { grid / 3.0 } else { 0.0 };
                let len = note.end - note.start;
                note.start = (start + swing).min((end - grid).max(0.0));
                note.end = (note.start + len).min(end);
            }
            notes.last_mut().unwrap().end = end;
        }
        Mode::Accentuate => {
            let mut previous = None;
            for note in &mut notes {
                let beat = note.start.floor() as u32;
                if previous.replace(beat) != Some(beat) {
                    note.velocity = 120;
                }
            }
        }
        Mode::PitchUp => {
            for note in &mut notes {
                if note.start.floor() as u32 % 2 == 0 {
                    note.cents = 200;
                }
            }
        }
        Mode::Widen => {
            for (i, note) in notes.iter_mut().enumerate() {
                note.pan = if i % 2 == 0 { -32 } else { 32 };
            }
        }
        Mode::Crazy => {
            for note in &mut notes {
                note.pan = (random(129) as i16 - 64) as i8;
                note.cents = (random(81) as i16 - 40) * 10;
                note.velocity = 60 + random(68) as u8;
            }
        }
        Mode::StutterHalf | Mode::StutterQuarter => {
            let count = if mode == Mode::StutterHalf { 2 } else { 4 };
            return notes.into_iter().flat_map(|note| {
                let step = (note.end - note.start) / f64::from(count);
                (0..count).map(move |i| NoteOut {
                    start: note.start + f64::from(i) * step,
                    end: note.start + f64::from(i + 1) * step,
                    ..note
                })
            }).collect();
        }
        Mode::Normal | Mode::Original => {}
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Slice, H_BEATS};

    fn ticks(n: &[NoteOut], ppq: f64) -> Vec<(i64, i64, u8)> {
        n.iter().map(|n| ((n.start * ppq).round() as i64, (n.end * ppq).round() as i64, n.key)).collect()
    }

    /// The measured Normal dump (fruity-slicer.md §4): a loop of 352 800 frames at 9 beats, PPQ 96.
    #[test]
    fn normal_follows_the_loops_beats() {
        let mut st = State::default();
        st.set_f32(H_BEATS, 9.0);
        st.slices = [0u32, 22050, 44100, 66150, 78000].into_iter().map(Slice::at).collect();
        let t = ticks(&normal(&st, 352_800), 96.0);
        let starts: Vec<i64> = t.iter().map(|t| t.0).collect();
        assert_eq!(starts, [0, 54, 108, 162, 191]);
        assert_eq!(t.last().unwrap().1, 864);
        assert_eq!(t.iter().map(|t| t.2).collect::<Vec<_>>(), [60, 61, 62, 63, 64]);
        assert!(normal(&st, 352_800).iter().all(|n| n.velocity == 100));
        // A slice's own root key is its note's key.
        st.slices[1].root = 36;
        assert_eq!(normal(&st, 352_800)[1].key, 36);
    }

    #[test]
    fn dump_modes_keep_the_slice_keys_and_apply_groove_or_expression() {
        let mut st = State::default();
        st.set_f32(H_BEATS, 2.0);
        st.slices = [0, 30, 100, 145].into_iter().map(Slice::at).collect();
        let dump = |mode| apply(&st, 200, 100, 60.0, mode, 42);
        let collect = |mode| dump(mode).into_iter().map(|n| n.key).collect::<Vec<_>>();
        assert_eq!(collect(Mode::Reverse), [63, 62, 61, 60]);
        assert_eq!(collect(Mode::ShiftUp), [61, 62, 63, 60]);
        assert_eq!(collect(Mode::ShiftDown), [63, 60, 61, 62]);
        assert_eq!(collect(Mode::Flatten), [60; 4]);

        let groove = |mode| dump(mode).into_iter().map(|n| (n.start, n.end)).collect::<Vec<_>>();
        assert_eq!(groove(Mode::Reverse), groove(Mode::Normal));
        assert_eq!(groove(Mode::Random), groove(Mode::Normal));
        assert_eq!(groove(Mode::Flatten), groove(Mode::Normal));
        assert_eq!(dump(Mode::Quantize)[1].start, 0.25);
        assert!(dump(Mode::Swing)[1].start > 0.25);
        assert_eq!(dump(Mode::Accentuate).into_iter().map(|n| n.velocity).collect::<Vec<_>>(), [120, 100, 120, 100]);
        assert_eq!(dump(Mode::PitchUp).into_iter().map(|n| n.cents).collect::<Vec<_>>(), [200, 200, 0, 0]);
        assert_eq!(dump(Mode::Widen).into_iter().map(|n| n.pan).collect::<Vec<_>>(), [-32, 32, -32, 32]);
        assert!(dump(Mode::Crazy).iter().any(|n| n.pan != 0 && n.cents != 0 && n.velocity != 100));
        assert_eq!(collect(Mode::StutterHalf), [60, 60, 61, 61, 62, 62, 63, 63]);
        let quarter = dump(Mode::StutterQuarter);
        assert_eq!(quarter.len(), 16);
        assert_eq!(quarter[1].start, 0.075);
        assert_eq!(quarter.last().unwrap().end, 2.0);
    }

    /// Original length: 22 069 frames at 44.1 kHz and 120 BPM are 96 ticks.
    #[test]
    fn original_length_keeps_the_loops_speed() {
        let mut st = State::default();
        st.slices = vec![Slice::at(0), Slice::at(22069)];
        let t = ticks(&original(&st, 352_800, 44100, 120.0), 96.0);
        assert_eq!(t, [(0, 96, 60), (96, 1536, 61)]);
        assert!(original(&st, 0, 44100, 120.0).is_empty());
    }
}
