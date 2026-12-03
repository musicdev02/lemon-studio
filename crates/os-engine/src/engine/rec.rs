// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Disk recording into mixer tracks: what an armed track hands to the recorder each tick of playback, taken where its
//! record source says (spec: audio/track-io.md §2.5).

use std::ops::Range;
use std::sync::Arc;

use os_model::MixerTrack;

use super::pdc::Pad;

/// Where a track's recording is taken (event 165).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// Its device input alone, heard or not.
    External,
    /// Its device input with what the channels, the playlist and the routed tracks bring, before its slots.
    WithMixer,
    /// After its effect slots.
    PostFx,
    /// After its equalizer.
    PostEq,
    /// After the fader matrix (volume, pan, separation, swap, polarity).
    PostLevel,
}

impl Point {
    /// The point of record source `source` (Post track takes what leaves the track, as Post level and panning).
    pub fn of(source: u8) -> Point {
        match source {
            0 => Point::External,
            1 => Point::WithMixer,
            2 => Point::PostFx,
            3 => Point::PostEq,
            _ => Point::PostLevel,
        }
    }
}

/// Takes what armed tracks record. The engine calls `push` from the thread that renders the track; a track is only
/// ever pushed by one thread at a time, so an implementation may keep one single-producer ring per track.
pub trait RecordTap: Send + Sync {
    /// `frames`: interleaved stereo, the next part of track `track`'s take, mixed on song tick `tick` (from its start).
    fn push(&self, track: usize, tick: u64, frames: &[f32]);

    /// The part of a playing tick handed out in the compensated stream. A callback or the compensation head can cut
    /// a tick in two. `continued` distinguishes that case from a fresh tick at the same position in a loop.
    fn push_part(&self, track: usize, tick: u64, continued: bool, frames: &[f32]) {
        let _ = continued;
        self.push(track, tick, frames);
    }
}

/// A compensated mixer tap fragment associated with the sampled output clock.
pub struct RecordPart<'a> {
    pub tap: &'a Arc<dyn RecordTap>,
    pub track: usize,
    pub tick: u64,
    /// Frame offset from the start of the returned output.
    pub offset: usize,
    pub continued: bool,
    pub audio: &'a [f32],
}

impl RecordPart<'_> {
    pub fn push(self) {
        self.tap.push_part(self.track, self.tick, self.continued, self.audio);
    }
}

/// A track's recording: where it is taken and the device input it records (numbered as stored; -1 none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Arm {
    pub point: Point,
    pub input: i32,
}

impl Arm {
    pub fn internal(self) -> bool {
        self.input < 0 && self.point != Point::External
    }

    /// An armed track records; one that is not, nothing.
    pub fn of(m: &MixerTrack) -> Option<Arm> {
        m.armed.then(|| Arm { point: Point::of(m.rec_source), input: m.audio_in })
    }
}

/// One internal tap. Delay its earlier signal to the same frame clock as the master so both can use the same
/// output window. An armed track keeps the pad primed while playback runs; only a recording keeps its output.
#[derive(Default)]
pub(super) struct Track {
    pub padding: Option<usize>,
    pub pad: Pad,
    pub audio: Vec<f32>,
}

impl Track {
    pub fn render(&mut self, audio: &[f32], recording: bool) {
        self.pad.set_len(self.padding.unwrap_or(0));
        if recording {
            self.audio.extend_from_slice(audio);
            self.pad.run(&mut self.audio);
        } else {
            self.pad.feed(audio);
        }
    }
}

/// A playing timeline tick's contribution to the current engine output, in frames relative to that output.
pub(super) struct Span {
    pub tick: u64,
    pub from: usize,
    pub to: usize,
    pub continued: bool,
}

#[derive(Default)]
pub(super) struct Output {
    /// Frames stripped from the raw mixers' block to make this output.
    pub skip: usize,
    pub spans: Vec<Span>,
}

impl Output {
    pub fn visit<'a>(&'a self, tap: &'a Arc<dyn RecordTap>, tracks: &'a [super::MixTrack], output: Range<usize>, mut send: impl FnMut(RecordPart<'a>)) {
        for span in &self.spans {
            let from = output.start.max(span.from);
            let to = output.end.min(span.to);
            if from < to {
                let samples = 2 * (self.skip + from)..2 * (self.skip + to);
                for (track, mix) in tracks.iter().enumerate() {
                    if let Some(audio) = mix.record_audio.audio.get(samples.clone()) {
                        send(RecordPart {
                            tap, track, tick: span.tick, offset: from - output.start,
                            continued: span.continued || from > span.from, audio,
                        });
                    }
                }
            }
        }
    }
}
