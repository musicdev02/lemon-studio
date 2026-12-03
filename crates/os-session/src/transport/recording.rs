// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Internal mixer taps travel through the same output queue as the audio they accompany. A discarded queue epoch
//! or unread remainder at Stop never makes it into a take.

use std::ops::Range;
use std::sync::Arc;

use crossbeam_queue::ArrayQueue;
use os_engine::{RecordPart, RecordTap};

struct Part {
    track: usize,
    tick: u64,
    frame: u64,
    continued: bool,
    samples: Range<usize>,
}

/// One buffered output block. Its allocation is recycled on the feeder, off the device callback.
#[derive(Default)]
pub(super) struct Block {
    end: u64,
    tap: Option<Arc<dyn RecordTap>>,
    parts: Vec<Part>,
    audio: Vec<f32>,
}

impl Block {
    pub fn append(&mut self, frame: u64, part: RecordPart<'_>) {
        let start = self.audio.len();
        self.audio.extend_from_slice(part.audio);
        let frame = frame + part.offset as u64;
        self.end = self.end.max(frame + (part.audio.len() / 2) as u64);
        self.tap.get_or_insert_with(|| part.tap.clone());
        self.parts.push(Part {
            track: part.track, tick: part.tick, frame, continued: part.continued,
            samples: start..self.audio.len(),
        });
    }

    fn deliver(&self, read: &Range<u64>) {
        let Some(tap) = &self.tap else { return };
        for part in &self.parts {
            let from = read.start.max(part.frame);
            let to = read.end.min(part.frame + (part.samples.len() / 2) as u64);
            if from < to {
                let at = |frame| part.samples.start + 2 * (frame - part.frame) as usize;
                tap.push_part(part.track, part.tick, part.continued || from > part.frame, &self.audio[at(from)..at(to)]);
            }
        }
    }

    fn reset(&mut self) {
        self.end = 0;
        self.tap = None;
        self.parts.clear();
        self.audio.clear();
    }
}

pub(super) struct Queue {
    ready: ArrayQueue<Box<Block>>,
    recycled: ArrayQueue<Box<Block>>,
}

impl Queue {
    pub fn new(ticks: usize) -> Self {
        Self { ready: ArrayQueue::new(ticks), recycled: ArrayQueue::new(ticks) }
    }

    /// Feeder: no more than one recording block per queued output tick.
    pub fn push(&self, block: Box<Block>) {
        let result = self.ready.push(block);
        debug_assert!(result.is_ok(), "output tick ring bounds the recording packets");
    }

    pub fn recycle(&self, mut collect: impl FnMut(Box<Block>)) {
        while let Some(mut block) = self.recycled.pop() {
            block.reset();
            collect(block);
        }
    }

    /// Callback: publish only the overlap with frames actually copied from the playback stream. The next call can
    /// start later when the callback skips what the previous engine left queued.
    pub fn read(&self, pending: &mut Option<Box<Block>>, frames: Range<u64>, playing: bool) {
        loop {
            let Some(block) = pending.take().or_else(|| self.ready.pop()) else { return };
            if playing {
                block.deliver(&frames);
            }
            if frames.end < block.end {
                *pending = Some(block);
                return;
            }
            let _ = self.recycled.push(block);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn recording_queue_discards_skipped_audio_and_keeps_partial_tick_offsets() {
        type Heard = (u64, bool, Vec<f32>);

        #[derive(Default)]
        struct Tap(Mutex<Vec<Heard>>);

        impl RecordTap for Tap {
            fn push(&self, _: usize, tick: u64, frames: &[f32]) {
                self.push_part(1, tick, false, frames);
            }
            fn push_part(&self, track: usize, tick: u64, continued: bool, frames: &[f32]) {
                assert_eq!(track, 1);
                self.0.lock().unwrap().push((tick, continued, frames.to_vec()));
            }
        }

        let heard = Arc::new(Tap::default());
        let tap: Arc<dyn RecordTap> = heard.clone();
        let queue = Queue::new(8);
        for (frame, tick, level) in [(0, 20, 0.2), (8, 21, 0.3), (16, 5, 0.5)] {
            let mut block = Box::<Block>::default();
            block.append(frame, RecordPart { tap: &tap, track: 1, tick, offset: 0, continued: false, audio: &[level; 16] });
            queue.push(block);
        }
        let mut pending = None;
        queue.read(&mut pending, 0..3, true);
        queue.read(&mut pending, 3..5, true);
        queue.read(&mut pending, 16..19, true);
        queue.read(&mut pending, 19..24, false);
        assert_eq!(*heard.0.lock().unwrap(), [
            (20, false, vec![0.2; 6]),
            (20, true, vec![0.2; 4]),
            (5, false, vec![0.5; 6]),
        ]);
        let mut recycled = 0;
        queue.recycle(|_| recycled += 1);
        assert_eq!(recycled, 3);
    }
}
