// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The optional RIFF timing chunk in a recorded WAV, independent of the project that uses the file.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

const CHUNK: [u8; 4] = *b"lmpt";
const VERSION: u32 = 1;
const HEADER: usize = 12;
const MAX_POINTS: usize = 8 * 1024 * 1024;

/// A captured tick and its first stereo frame in the writer's input timeline.
#[derive(Clone, Copy, Default)]
pub(crate) struct TakeTick {
    pub frame: u64,
    pub tick: u64,
}

pub(crate) const TICK_RING: usize = 4096;

/// Boundary frames from the start of one recorded file, in its capture timebase.
#[derive(Debug)]
pub(crate) struct TakeTiming {
    rate: u32,
    ppq: u16,
    frames: Vec<u32>,
}

impl TakeTiming {
    pub fn of(rate: u32, ppq: u16, frame: u64, tick: u64, len: u32, wav_frames: u64, points: &[TakeTick]) -> Option<Self> {
        let n = usize::try_from(len).ok()?.checked_add(1)?;
        if !(3..=MAX_POINTS).contains(&n) || rate == 0 || ppq == 0 {
            return None;
        }
        let wav_frames = u32::try_from(wav_frames).ok()?;
        let start = points.partition_point(|p| p.frame < frame);
        let points = points.get(start..start.checked_add(n - 1)?)?;
        if points.first()?.frame != frame {
            return None;
        }
        let mut frames = Vec::with_capacity(n);
        for (i, point) in points.iter().enumerate() {
            if point.tick != tick.checked_add(i as u64)? {
                return None;
            }
            frames.push(u32::try_from(point.frame.checked_sub(frame)?).ok()?);
        }
        frames.push(wav_frames);
        if !frames.windows(2).all(|pair| pair[0] < pair[1]) {
            return None;
        }
        // A constant-tempo take already cuts at the right frame to within clock rounding.
        let len = i64::from(len);
        let total = i64::from(wav_frames);
        if frames.iter().enumerate().all(|(i, &actual)| (i64::from(actual) * len - i as i64 * total).abs() <= len) {
            return None;
        }
        Some(Self { rate, ppq, frames })
    }

    pub fn chunk_bytes(&self) -> u32 {
        (8 + HEADER + 4 * self.frames.len()) as u32
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(&CHUNK)?;
        w.write_all(&(self.chunk_bytes() - 8).to_le_bytes())?;
        for word in [VERSION, self.rate, u32::from(self.ppq)].into_iter().chain(self.frames.iter().copied()) {
            w.write_all(&word.to_le_bytes())?;
        }
        Ok(())
    }

    pub fn read(path: &Path, expected_rate: u32, expected_frames: usize) -> Option<Self> {
        let mut file = BufReader::new(File::open(path).ok()?);
        let mut riff = [0u8; 12];
        file.read_exact(&mut riff).ok()?;
        if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" {
            return None;
        }
        let end = 8 + u64::from(u32::from_le_bytes(riff[4..8].try_into().ok()?));
        if end > file.get_ref().metadata().ok()?.len() {
            return None;
        }
        let mut at = 12;
        while at + 8 <= end {
            let mut id = [0u8; 4];
            file.read_exact(&mut id).ok()?;
            let len = u64::from(read_word(&mut file)?);
            let next = at + 8 + len + len % 2;
            if next > end {
                return None;
            }
            if id == CHUNK {
                let bytes = usize::try_from(len).ok()?.checked_sub(HEADER)?;
                let count = bytes / 4;
                if bytes % 4 != 0 || !(3..=MAX_POINTS).contains(&count) || read_word(&mut file)? != VERSION {
                    return None;
                }
                let rate = read_word(&mut file)?;
                let ppq = u16::try_from(read_word(&mut file)?).ok()?;
                if ppq == 0 || rate == 0 || rate != expected_rate {
                    return None;
                }
                let frames: Vec<_> = (0..count).map(|_| read_word(&mut file)).collect::<Option<_>>()?;
                if frames[0] != 0 || *frames.last()? as usize != expected_frames || !frames.windows(2).all(|pair| pair[0] < pair[1]) {
                    return None;
                }
                return Some(Self { rate, ppq, frames });
            }
            file.seek(SeekFrom::Start(next)).ok()?;
            at = next;
        }
        None
    }

    /// Offset measured from a piece's source start, in the current project timebase. Existing trims can start
    /// between recorded ticks. Snap a persisted offset back to its captured frame within rounding precision.
    pub fn source_ms(&self, start_ms: f64, ticks: u32, project_ppq: u16) -> f64 {
        self.move_source_ms(start_ms, f64::from(ticks), project_ppq)
    }

    /// The same boundaries in the reversed sampler buffer. Its first boundary is the original file's end.
    pub fn reversed_source_ms(&self, start_ms: f64, ticks: u32, project_ppq: u16) -> f64 {
        let duration = f64::from(*self.frames.last().expect("validated timing boundaries")) * 1000.0 / f64::from(self.rate);
        duration - self.move_source_ms(duration - start_ms, -f64::from(ticks), project_ppq)
    }

    fn move_source_ms(&self, start_ms: f64, ticks: f64, project_ppq: u16) -> f64 {
        let stride = f64::from(self.ppq) / f64::from(project_ppq.max(1));
        self.ms_at_tick(self.tick_at_ms(start_ms) + ticks * stride)
    }

    /// Move a window by the requested captured ticks, keeping the whole selection inside the recorded file.
    pub fn slipped_window(&self, window: (f64, f64), shift: f64, project_ppq: u16, reversed: bool) -> Option<(f64, f64)> {
        let last_frame = f64::from(*self.frames.last()?);
        let in_file = |edge: f64| (0.0..=last_frame).contains(&(edge * f64::from(self.rate) / 1000.0).round());
        if !in_file(window.0) || !in_file(window.1) {
            return None;
        }
        let last = (self.frames.len() - 1) as f64;
        let duration = self.ms_at_tick(last);
        let source_tick = |ms| if reversed { last - self.tick_at_ms(duration - ms) } else { self.tick_at_ms(ms) };
        let original = source_tick(window.0);
        // Timebase changes round the Playlist span, while the source still covers its original captured ticks.
        let span = source_tick(window.1) - original;
        if span <= 0.0 {
            return None;
        }
        let stride = f64::from(self.ppq) / f64::from(project_ppq.max(1));
        let start = (original + shift * stride).clamp(0.0, last - span);
        if start == original {
            return Some(window);
        }
        let at = |tick| if reversed { duration - self.ms_at_tick(last - tick) } else { self.ms_at_tick(tick) };
        Some((at(start), at(start + span)))
    }

    /// Extend a source edge by at most the requested signed project ticks, within the captured file.
    pub fn extend_edge(&self, edge_ms: f64, delta: i64, project_ppq: u16, reversed: bool) -> Option<(i64, f64)> {
        let last = (self.frames.len() - 1) as f64;
        let frame = (edge_ms * f64::from(self.rate) / 1000.0).round();
        let final_frame = f64::from(*self.frames.last()?);
        if !(0.0..=final_frame).contains(&frame) {
            return None;
        }
        let duration = self.ms_at_tick(last);
        let tick = if reversed { last - self.tick_at_ms(duration - edge_ms) } else { self.tick_at_ms(edge_ms) };
        let stride = f64::from(self.ppq) / f64::from(project_ppq.max(1));
        let remaining = if delta < 0 { tick } else { last - tick };
        // A retimed clip can have a partial project tick of audio left. Allow that last tick,
        // with the source still clamped at the file edge by ms_at_tick.
        let available = (remaining / stride - 1e-8).ceil() as u64;
        let applied = delta.unsigned_abs().min(available) as i64 * delta.signum();
        if applied == 0 {
            return Some((0, edge_ms));
        }
        let next = tick + applied as f64 * stride;
        let source = if reversed { duration - self.ms_at_tick(last - next) } else { self.ms_at_tick(next) };
        Some((applied, source))
    }

    fn tick_at_ms(&self, start_ms: f64) -> f64 {
        let frame = (start_ms * f64::from(self.rate) / 1000.0).round().max(0.0) as u32;
        let hi = self.frames.partition_point(|&p| p < frame).clamp(1, self.frames.len() - 1);
        let (a, b) = (self.frames[hi - 1], self.frames[hi]);
        (hi - 1) as f64 + f64::from(frame.clamp(a, b) - a) / f64::from(b - a)
    }

    fn ms_at_tick(&self, tick: f64) -> f64 {
        let tick = tick.clamp(0.0, (self.frames.len() - 1) as f64);
        let left = tick.floor() as usize;
        let a = f64::from(self.frames[left]);
        let b = f64::from(self.frames[(left + 1).min(self.frames.len() - 1)]);
        (a + (b - a) * tick.fract()) * 1000.0 / f64::from(self.rate)
    }
}

fn read_word(r: &mut impl Read) -> Option<u32> {
    let mut bytes = [0u8; 4];
    r.read_exact(&mut bytes).ok()?;
    Some(u32::from_le_bytes(bytes))
}
