// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The voices: a note plays its key's slice from its start to the next slice's start (or the sample's end), read with
//! linear interpolation at the sample's own speed times the pitch shift, with the attack / decay fades, the declick
//! fades and a short fade when the note ends.
//!
// spec: plugins/lemon-slicer.md §2

use std::sync::Arc;

use os_engine::sample::Sample;

use crate::state::{H_METHOD, State};

/// Voices at most; the oldest gives way.
pub const VOICES: usize = 32;
/// The fade when a note ends, and the declick fades (s).
const RELEASE_S: f64 = 0.005;
const DECLICK_S: f64 = 0.002;

/// One slice as the voices play it: frames `start..end` of the sample (`next` = where the next slice starts).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub start: usize,
    pub next: usize,
    pub reversed: bool,
}

impl Span {
    fn for_slice(state: &State, frames: usize, index: usize) -> Option<Self> {
        let slice = state.slices.get(index)?;
        let start = (slice.start as usize).min(frames);
        let next = state.slices.get(index + 1).map_or(frames, |s| (s.start as usize).min(frames)).max(start);
        Some(Self { start, next, reversed: slice.reversed() })
    }
}

/// Write the selected source interval in playback direction, with the slice's mapped key as the WAV root note.
pub fn write_slice_wav(out: &mut impl std::io::Write, sample: &Sample, state: &State, index: usize) -> std::io::Result<()> {
    let span = Span::for_slice(state, sample.frames(), index)
        .filter(|span| span.next > span.start)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "The selected slice has no audio"))?;
    let frames = span.next - span.start;
    const SMPL_SIZE: u32 = 36;
    let root = u32::try_from(state.key_of(index)).ok().filter(|&key| key < 128);
    let trailing = if root.is_some() { SMPL_SIZE + 8 } else { 0 };
    os_engine::wav::write_f32_stereo_header_with_trailing_bytes(out, sample.rate, frames as u64, trailing)?;
    let read = SliceRead { sample, start: span.start, end: span.next, reversed: span.reversed };
    for frame in 0..frames {
        for sample in read.at(frame as f64) {
            out.write_all(&sample.to_le_bytes())?;
        }
    }
    if let Some(root) = root {
        out.write_all(b"smpl")?;
        out.write_all(&SMPL_SIZE.to_le_bytes())?;
        let period_ns = 1_000_000_000u32 / sample.rate.max(1);
        // Manufacturer, product, period, MIDI unity note, pitch fraction, SMPTE format/offset, loops, sampler data.
        for field in [0, 0, period_ns, root, 0, 0, 0, 0, 0] {
            out.write_all(&field.to_le_bytes())?;
        }
    }
    Ok(())
}

/// What the voices play: the sample, its slices and which slice each key plays.
#[derive(Clone, Debug)]
pub struct Kit {
    pub sample: Arc<Sample>,
    pub spans: Vec<Span>,
    pub keys: [Option<u16>; 128],
    bpm: f64,
    profile: GrainProfile,
}

impl Kit {
    pub fn new(sample: Arc<Sample>, st: &State) -> Self {
        let frames = sample.frames();
        let spans = (0..st.slices.len()).filter_map(|i| Span::for_slice(st, frames, i)).collect();
        let mut keys = [None; 128];
        for (k, slot) in keys.iter_mut().enumerate() {
            *slot = st.slice_for(k as i32).and_then(|i| u16::try_from(i).ok());
        }
        Kit { sample, spans, keys, bpm: st.bpm(), profile: GrainProfile::from_state(st) }
    }
}

/// The settings a block plays with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block {
    /// Pitch shift, cents.
    pub cents: f64,
    pub attack_ms: f64,
    pub decay_ms: f64,
    pub declick: bool,
    /// PLAY TO END: a slice plays on to the sample's end.
    pub to_end: bool,
    /// Manual length multiplier, independent of pitch.
    pub stretch: f64,
    /// Current project tempo when tempo fitting is enabled.
    pub fit_tempo: Option<f64>,
}

impl Default for Block {
    fn default() -> Self {
        Block { cents: 0.0, attack_ms: 0.0, decay_ms: 4.0, declick: true, to_end: false, stretch: 1.0, fit_tempo: None }
    }
}

/// Bounds slice reads for interpolation and for the stretched grains, including reversed slices.
struct SliceRead<'a> {
    sample: &'a Sample,
    start: usize,
    end: usize,
    reversed: bool,
}

impl SliceRead<'_> {
    fn at(&self, pos: f64) -> [f32; 2] {
        let last = self.end - 1;
        let pos = pos.clamp(0.0, (last - self.start) as f64);
        let x = if self.reversed { last as f64 - pos } else { self.start as f64 + pos };
        let k = x.floor() as usize;
        let fraction = (x - k as f64) as f32;
        let next = (k + 1).min(last);
        let a = self.sample.left[k];
        let b = self.sample.left[next];
        let c = self.sample.right.get(k).copied().unwrap_or(a);
        let d = self.sample.right.get(next).copied().unwrap_or(b);
        [a + (b - a) * fraction, c + (d - c) * fraction]
    }
}

/// Short windows preserve transients. Longer searches align low-frequency and sustained material.
#[derive(Clone, Copy, Debug)]
struct GrainProfile {
    hop_seconds: f64,
    search_seconds: f64,
    compare: usize,
}

impl GrainProfile {
    fn from_state(st: &State) -> Self {
        let (hop_seconds, search_seconds, compare) = match st.i32(H_METHOD) {
            0 => (0.016, 0.0, 0),
            1 => (0.022, 0.0, 0),
            2 => (0.020, 0.010, 24),
            3 => (0.010, 0.004, 24),
            5 => (0.030, 0.016, 24),
            6 => (0.026, 0.018, 24),
            7 => (0.016, 0.010, 24),
            _ => (0.012, 0.006, 16),
        };
        Self { hop_seconds, search_seconds, compare }
    }
}

/// Two overlapping grains read at the pitch rate while the source timeline advances at the tempo rate.
/// Every hop starts a new grain near the timeline, aligned to the old grain's waveform to keep the overlap coherent.
#[derive(Clone, Debug)]
struct Grains {
    head: f64,
    tail: f64,
    phase: usize,
    hop: usize,
    first: bool,
    profile: GrainProfile,
}

impl Grains {
    fn new(pos: f64, rate: f64, len: f64, pitch: f64, profile: GrainProfile) -> Self {
        let hop = (rate * profile.hop_seconds).round().min((len - 1.0) / (2.0 * pitch)).max(1.0) as usize;
        Self { head: pos, tail: pos, phase: 0, hop, first: true, profile }
    }

    fn next(&mut self, slice: &SliceRead<'_>, pos: f64, pitch: f64) -> [f32; 2] {
        if self.phase == self.hop {
            self.tail = self.head;
            self.head = self.align(slice, pos, pitch);
            self.phase = 0;
            self.first = false;
        }
        let head = slice.at(self.head);
        let sample = if self.first {
            head
        } else {
            let tail = slice.at(self.tail);
            let mix = self.phase as f32 / self.hop as f32;
            let mix = mix * mix * (3.0 - 2.0 * mix);
            std::array::from_fn(|i| tail[i] + (head[i] - tail[i]) * mix)
        };
        self.head += pitch;
        self.tail += pitch;
        self.phase += 1;
        sample
    }

    fn align(&self, slice: &SliceRead<'_>, pos: f64, pitch: f64) -> f64 {
        let last = (slice.end - slice.start - 1) as f64;
        let radius = f64::from(slice.sample.rate) * self.profile.search_seconds;
        // A new grain is read during this overlap and again while it fades into its successor.
        let max_anchor = (last - 2.0 * pitch * self.hop as f64).max(0.0);
        let center = pos.min(max_anchor);
        if radius == 0.0 {
            return center;
        }
        let lo = (center - radius).max(0.0);
        let hi = (center + radius).min(max_anchor);
        // Use the same alignment for both channels so the stereo image stays in place.
        let error = |candidate: f64| {
            (0..self.profile.compare).map(|i| {
                let offset = pitch * self.hop as f64 * i as f64 / self.profile.compare as f64;
                let src = slice.at(self.tail + offset);
                let tgt = slice.at(candidate + offset);
                (src[0] - tgt[0]).powi(2) + (src[1] - tgt[1]).powi(2)
            }).sum::<f32>()
        };
        let mut best = center;
        let mut score = error(best);
        for k in 0..=48 {
            let candidate = lo + (hi - lo) * f64::from(k) / 48.0;
            let next = error(candidate);
            if next < score {
                best = candidate;
                score = next;
            }
        }
        // Refine within one coarse step, where high notes can change phase within a few source frames.
        let step = (hi - lo) / 48.0;
        let anchor = best;
        for k in -4..=4 {
            let candidate = (anchor + step * f64::from(k) / 4.0).clamp(lo, hi);
            let next = error(candidate);
            if next < score {
                best = candidate;
                score = next;
            }
        }
        best
    }
}

#[derive(Clone, Debug)]
struct Voice {
    /// Editor previews have no host address.
    channel: Option<u8>,
    key: u8,
    id: Option<i32>,
    slice: usize,
    /// Frames into the slice (sample frames).
    pos: f64,
    /// Output frames played, independent of the source cursor's speed.
    rendered: u64,
    grains: Option<Grains>,
    gain: f32,
    tuning: f64,
    pan: f32,
    /// Output samples left of the end fade, and its length.
    release: Option<(u32, u32)>,
    age: u64,
}

impl Voice {
    fn matches(&self, channel: Option<u8>, key: u8, id: Option<i32>) -> bool {
        // NIH-plug represents CLAP's channel/key wildcard (-1) as u8::MAX.
        (self.channel == channel || (channel == Some(u8::MAX) && self.channel.is_some()))
            && (key == u8::MAX || self.key == key)
            && (id.is_none() || self.id == id)
    }

    fn host_address(&self) -> Option<(u8, u8, Option<i32>)> {
        self.channel.map(|channel| (channel, self.key, self.id))
    }
}

pub struct Engine {
    rate: f32,
    voices: Vec<Voice>,
    clock: u64,
    ended: Vec<(u8, u8, Option<i32>)>,
}

impl Engine {
    pub fn new(rate: f32) -> Self {
        Engine { rate: rate.max(1.0), voices: Vec::with_capacity(VOICES), clock: 0, ended: Vec::new() }
    }

    pub fn set_rate(&mut self, rate: f32) {
        self.rate = rate.max(1.0);
    }

    pub fn reset(&mut self) {
        self.voices.clear();
    }

    pub fn has_voices(&self) -> bool {
        !self.voices.is_empty()
    }

    pub fn sounding(&self) -> impl Iterator<Item = u8> + '_ {
        self.voices.iter().filter(|v| v.release.is_none()).map(|v| v.key)
    }

    /// Hosted voices that ended since the last call (MIDI channel, key, host voice id).
    pub fn take_ended(&mut self) -> Vec<(u8, u8, Option<i32>)> {
        std::mem::take(&mut self.ended)
    }

    /// Starts a voice for `key`; keys without a slice are silent.
    pub fn note_on(&mut self, kit: Option<&Kit>, channel: Option<u8>, key: u8, velocity: f32, id: Option<i32>) {
        let Some(slice) = kit.and_then(|k| k.keys.get(usize::from(key)).copied().flatten()) else { return };
        if self.voices.len() >= VOICES
            && let Some(i) = (0..self.voices.len()).min_by_key(|&i| self.voices[i].age)
        {
            let v = self.voices.remove(i);
            self.ended.extend(v.host_address());
        }
        self.clock += 1;
        self.voices.push(Voice { channel, key, id, slice: usize::from(slice), pos: 0.0, rendered: 0, grains: None, gain: velocity.clamp(0.0, 1.0), tuning: 0.0, pan: 0.0, release: None, age: self.clock });
    }

    /// The note ends: its voices fade out.
    pub fn note_off(&mut self, channel: Option<u8>, key: u8, id: Option<i32>, b: &Block) {
        let n = ((RELEASE_S + if b.declick { DECLICK_S } else { 0.0 }) * f64::from(self.rate)).round().max(1.0) as u32;
        for v in &mut self.voices {
            if v.release.is_none() && v.matches(channel, key, id) {
                v.release = Some((n, n));
            }
        }
    }

    pub fn tune(&mut self, channel: u8, key: u8, id: Option<i32>, semitones: f64) {
        for voice in &mut self.voices {
            if voice.matches(Some(channel), key, id) {
                voice.tuning = if semitones.is_finite() { semitones.clamp(-48.0, 48.0) } else { 0.0 };
            }
        }
    }

    pub fn pan(&mut self, channel: u8, key: u8, id: Option<i32>, pan: f32) {
        for voice in &mut self.voices {
            if voice.matches(Some(channel), key, id) {
                voice.pan = if pan.is_finite() { pan.clamp(-1.0, 1.0) } else { 0.0 };
            }
        }
    }

    /// Cut the addressed host voices immediately.
    pub fn choke(&mut self, channel: u8, key: u8, id: Option<i32>) {
        self.voices.retain(|voice| {
            if voice.matches(Some(channel), key, id) {
                self.ended.extend(voice.host_address());
                false
            } else {
                true
            }
        });
    }

    /// Every voice stops at once.
    pub fn all_off(&mut self) {
        for v in self.voices.drain(..) {
            self.ended.extend(v.host_address());
        }
    }

    /// Adds the voices into `left` / `right`.
    pub fn render(&mut self, kit: Option<&Kit>, left: &mut [f32], right: &mut [f32], b: &Block) {
        let Some(kit) = kit else {
            self.all_off();
            return;
        };
        let s = &kit.sample;
        let sr = f64::from(s.rate.max(1));
        let rate = f64::from(self.rate);
        let native = sr / rate;
        let fit = b.fit_tempo.filter(|t| t.is_finite() && *t > 0.0 && kit.bpm.is_finite() && kit.bpm > 0.0);
        let step = native / (b.stretch * fit.map_or(1.0, |t| kit.bpm / t)).clamp(0.0625, 16.0);
        let output_per_source = 1.0 / step;
        let (att, dec) = (b.attack_ms / 1000.0 * rate, b.decay_ms / 1000.0 * rate);
        let click = if b.declick { DECLICK_S * rate } else { 0.0 };
        let frames = s.frames();
        let mut i = 0;
        while i < self.voices.len() {
            let v = &mut self.voices[i];
            let Some(span) = kit.spans.get(v.slice).copied() else {
                v.pos = f64::MAX;
                i += 1;
                continue;
            };
            let end = if b.to_end { frames } else { span.next };
            let len = end.saturating_sub(span.start) as f64;
            let pitch = native * (b.cents / 1200.0 + v.tuning / 12.0).exp2();
            let balance = [1.0 - v.pan.max(0.0), 1.0 + v.pan.min(0.0)];
            let slice = SliceRead { sample: s, start: span.start, end, reversed: span.reversed };
            if len > 1.0 && v.grains.is_none() && (step - pitch).abs() > 1e-9 {
                v.grains = Some(Grains::new(v.pos, rate, len, pitch, kit.profile));
            }
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                if v.pos >= len {
                    v.pos = len;
                    break;
                }
                let mut g = v.gain;
                let elapsed = v.rendered as f64;
                let remaining = (len - v.pos) * output_per_source;
                for (fade, at) in [(att, elapsed), (dec, remaining), (click, elapsed), (click, remaining)] {
                    if fade > 0.0 && at < fade {
                        g *= (at / fade) as f32;
                    }
                }
                if let Some((n, total)) = v.release.as_mut() {
                    if *n == 0 {
                        v.pos = len;
                        break;
                    }
                    g *= *n as f32 / *total as f32;
                    *n -= 1;
                }
                let [sample_l, sample_r] = match v.grains.as_mut() {
                    Some(grains) => grains.next(&slice, v.pos, pitch),
                    None => slice.at(v.pos),
                };
                *l += g * sample_l * balance[0];
                *r += g * sample_r * balance[1];
                v.pos += step;
                v.rendered += 1;
            }
            i += 1;
        }
        let ended = &mut self.ended;
        self.voices.retain(|v| {
            let len = kit.spans.get(v.slice).map_or(0.0, |sp| ((if b.to_end { frames } else { sp.next }).saturating_sub(sp.start)) as f64);
            let done = v.pos >= len || v.release.is_some_and(|(n, _)| n == 0);
            if done {
                ended.extend(v.host_address());
            }
            !done
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Slice;

    /// A sample whose frame `i` is `i / 1000` (left) and `-i / 1000` (right), at 1000 Hz, cut at 0, 100, 300.
    fn kit() -> Kit {
        let left: Vec<f32> = (0..1000).map(|i| i as f32 / 1000.0).collect();
        let right = left.iter().map(|v| -v).collect();
        let mut st = State::default();
        st.slices = vec![Slice::at(0), Slice::at(100), Slice::at(300)];
        st.slices[2].flags = 1;
        Kit::new(Arc::new(Sample { rate: 1000, left, right }), &st)
    }

    fn plain() -> Block {
        Block { decay_ms: 0.0, declick: false, ..Block::default() }
    }

    fn play(e: &mut Engine, k: &Kit, n: usize, b: &Block) -> Vec<f32> {
        let (mut l, mut r) = (vec![0.0; n], vec![0.0; n]);
        e.render(Some(k), &mut l, &mut r, b);
        l
    }

    #[test]
    fn a_key_plays_its_slice_to_the_next_start() {
        let k = kit();
        assert_eq!((k.keys[60], k.keys[61], k.keys[62], k.keys[63]), (Some(0), Some(1), Some(2), None));
        let mut e = Engine::new(1000.0);
        e.note_on(Some(&k), Some(0), 61, 1.0, None);
        let out = play(&mut e, &k, 250, &plain());
        assert!((out[0] - 0.1).abs() < 1e-6 && (out[10] - 0.11).abs() < 1e-6);
        // The frame before the next marker still belongs to this slice.
        assert_eq!((out[199], out[200]), (0.299, 0.0));
        assert!(!e.has_voices());
        assert_eq!(e.take_ended(), vec![(0, 61, None)]);
        // Keys without a slice are silent.
        e.note_on(Some(&k), Some(0), 63, 1.0, None);
        assert!(!e.has_voices());
    }

    #[test]
    fn reversed_slices_play_backwards_and_pitch_changes_the_read_rate() {
        let k = kit();
        let mut e = Engine::new(1000.0);
        e.note_on(Some(&k), Some(0), 62, 0.5, None);
        let out = play(&mut e, &k, 4, &plain());
        assert!((out[0] - 0.5 * 0.999).abs() < 1e-6 && (out[1] - 0.5 * 0.998).abs() < 1e-6, "{out:?}");
        let mut e = Engine::new(1000.0);
        e.note_on(Some(&k), Some(0), 60, 1.0, None);
        let out = play(&mut e, &k, 4, &Block { cents: 1200.0, ..plain() });
        assert!((out[1] - 0.002).abs() < 1e-6 && (out[2] - 0.004).abs() < 1e-6, "an octave up reads two frames a sample");
    }

    #[test]
    fn marker_boundaries_are_exclusive_when_resampled_reversed_or_played_to_end() {
        let mut state = State::default();
        state.slices = vec![Slice { flags: 1, ..Slice::at(0) }, Slice::at(2), Slice::at(3)];
        let left = vec![0.25, 0.75, 0.625, 0.5];
        let kit = Kit::new(Arc::new(Sample { rate: 1000, right: left.clone(), left }), &state);

        let mut e = Engine::new(2000.0);
        e.note_on(Some(&kit), Some(0), 60, 1.0, Some(7));
        assert_eq!(play(&mut e, &kit, 3, &plain()), [0.75, 0.5, 0.25]);
        assert!(e.take_ended().is_empty());
        assert_eq!(play(&mut e, &kit, 2, &plain()), [0.25, 0.0]);
        assert_eq!(e.take_ended(), [(0, 60, Some(7))]);

        e.set_rate(1000.0);
        e.note_on(Some(&kit), Some(0), 61, 1.0, Some(8));
        assert_eq!(play(&mut e, &kit, 1, &plain()), [0.625]);
        assert_eq!(e.take_ended(), [(0, 61, Some(8))]);

        e.note_on(Some(&kit), Some(0), 61, 1.0, Some(9));
        let to_end = Block { to_end: true, ..plain() };
        assert_eq!(play(&mut e, &kit, 3, &to_end), [0.625, 0.5, 0.0]);
        assert_eq!(e.take_ended(), [(0, 61, Some(9))]);
    }

    #[test]
    fn addressed_gates_keep_other_channels_and_editor_previews() {
        let k = kit();
        let mut e = Engine::new(1000.0);
        e.note_on(Some(&k), Some(1), 61, 1.0, Some(7));
        e.note_on(Some(&k), Some(2), 61, 1.0, Some(7));
        e.note_on(Some(&k), None, 61, 1.0, None);

        e.choke(1, 61, Some(7));
        assert_eq!(e.take_ended(), [(1, 61, Some(7))]);
        assert_eq!(e.sounding().count(), 2);
        e.note_off(Some(2), 61, Some(7), &plain());
        assert_eq!(e.sounding().count(), 1);
        assert!(play(&mut e, &k, 6, &plain())[5] > 0.1, "preview still plays after the host release");
        assert_eq!(e.take_ended(), [(2, 61, Some(7))]);

        e.note_on(Some(&k), Some(3), 62, 1.0, None);
        e.choke(u8::MAX, u8::MAX, None);
        assert_eq!(e.take_ended(), [(3, 62, None)]);
        assert_eq!(e.sounding().collect::<Vec<_>>(), [61]);
        assert!(play(&mut e, &k, 200, &plain()).iter().any(|v| *v > 0.1));
        assert!(!e.has_voices());
        assert!(e.take_ended().is_empty(), "editor previews never report host note ends");
    }

    #[test]
    fn fades_and_note_ends() {
        let k = kit();
        let mut e = Engine::new(1000.0);
        e.note_on(Some(&k), Some(0), 61, 1.0, None);
        // Attack 10 ms: half way up after 5 frames.
        let out = play(&mut e, &k, 6, &Block { attack_ms: 10.0, ..plain() });
        assert!((out[5] - 0.105 * 0.5).abs() < 1e-6, "{}", out[5]);
        // The note ends: 5 ms (5 samples at 1 kHz) to silence.
        e.note_off(Some(0), 61, None, &plain());
        let out = play(&mut e, &k, 8, &plain());
        assert!(out[0] > 0.0 && out[5] == 0.0, "{out:?}");
        assert!(!e.has_voices());
        // PLAY TO END: slice 0 plays on past 100.
        e.note_on(Some(&k), Some(0), 60, 1.0, None);
        let out = play(&mut e, &k, 400, &Block { to_end: true, ..plain() });
        assert!(out[350] > 0.34);
    }

    #[test]
    fn manual_stretch_and_host_tempo_change_duration_independently_of_pitch() {
        let rate = 48000;
        let left: Vec<_> = (0..rate).map(|i| (std::f32::consts::TAU * 440.0 * i as f32 / rate as f32).sin()).collect();
        let right = left.iter().map(|v| -v).collect();
        let mut st = State::default();
        st.set_f32(crate::state::H_BPM, 120.0);
        st.slices.push(Slice::at(0));
        let kit = Kit::new(Arc::new(Sample { rate, left, right }), &st);

        for (b, end, frequency) in [
            (Block { stretch: 2.0, ..plain() }, 96000, 440),
            (Block { fit_tempo: Some(180.0), cents: 1200.0, ..plain() }, 32000, 880),
        ] {
            let mut e = Engine::new(rate as f32);
            e.note_on(Some(&kit), Some(0), 60, 1.0, Some(42));
            let l = play(&mut e, &kit, end + 10, &b);
            assert!(l[end - 40..end - 4].iter().any(|x| x.abs() > 0.4));
            assert!(l[end..].iter().all(|&x| x == 0.0));
            assert_eq!(e.take_ended(), [(0, 60, Some(42))]);
            let period_count = l[4800..14400].windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as i32;
            assert!((period_count * 5 - frequency).abs() < 20, "{period_count} crossings");
        }
    }

    #[test]
    fn the_oldest_voice_gives_way() {
        let k = kit();
        let mut e = Engine::new(1000.0);
        for _ in 0..VOICES + 1 {
            e.note_on(Some(&k), Some(0), 60, 1.0, None);
        }
        assert_eq!(e.voices.len(), VOICES);
        assert_eq!(e.take_ended().len(), 1);
    }
}
