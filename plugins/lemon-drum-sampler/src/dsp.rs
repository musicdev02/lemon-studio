// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The voices: a note starts every pad on its key; a pad plays its layers whose velocity range holds the note's
//! velocity (one of them, in turn, when the pad's layers take turns), each layer through Lemon Sampler's own voices
//! (`lemon_sampler::dsp::Engine`: its resampler, its declicking, its velocity law) at the pad's and the layer's level,
//! pan and tune. A pad of a cut group stops the pads that group cuts. Pads play their samples to the end (one shot).
//! Muted pads are silent; while a pad is soloed only soloed pads play. The laws are the original's, measured from
//! renders (spec fpc.md §2).
//!
// spec: plugins/lemon-drum-sampler.md §2, plugins/fpc.md §2

use std::f64::consts::{PI, SQRT_2};
use std::sync::Arc;

use lemon_sampler::dsp::{Block, Engine as Voices};
use os_dsp::curve::{Curve, SYNCED, Walk};
use os_engine::sample::Sample;

use crate::state::{Pad, State, OUTPUT_OFFSETS, SW_MUTE, SW_SOLO, SW_TAKE_TURNS};

/// The key every layer's voices are started on (their root): a layer plays its sample at its own pitch plus its tune.
const ROOT: u8 = 60;
/// Room made per layer for voices (more grow when needed).
const ROOM: usize = 8;

/// A pad's or layer's volume value on the shared volume curve: value × 1.28 / 127 (measured, spec fpc.md §2).
fn volume_law(v: i32) -> f64 {
    os_engine::laws::volume_curve(f64::from(v.clamp(0, 1024)) * 1.28 / 127.0)
}

/// A pad volume as a gain, unity at a new pad's 99. The original's product of pad and layer gains was measured
/// relative to these defaults; its absolute level against the host was not (spec fpc.md §2).
pub fn pad_gain(v: i32) -> f32 {
    (volume_law(v) / volume_law(crate::state::NEW_PAD_VOLUME)) as f32
}

/// A layer volume as a gain, unity at a new layer's 127.
pub fn layer_gain(v: i32) -> f32 {
    (volume_law(v) / volume_law(crate::state::NEW_LAYER_VOLUME)) as f32
}

/// A pan field (−128..128) as −1..1; beyond the range it clamps (measured).
pub fn pan_of(v: i32) -> f64 {
    (f64::from(v) / 128.0).clamp(-1.0, 1.0)
}

/// A pan's split: constant power, unity at the centre (√2 at a side).
pub fn split(pan: f64) -> (f64, f64) {
    let a = (pan.clamp(-1.0, 1.0) + 1.0) * PI / 4.0;
    (SQRT_2 * a.cos(), SQRT_2 * a.sin())
}

/// The pad's and the layer's splits multiplied (measured: a pad and a layer both at half right give the product, not
/// the split of the sum) as one pan for the voice and a gain: the voice's own split of that pan times the gain is the
/// product.
pub fn pan_pair(pad: f64, layer: f64) -> (f32, f32) {
    let ((a, b), (c, d)) = (split(pad), split(layer));
    let (l, r) = (a * c, b * d);
    let m = ((l * l + r * r) / 2.0).sqrt();
    if m <= 0.0 {
        return (0.0, 0.0);
    }
    ((r.atan2(l) * 4.0 / PI - 1.0) as f32, m as f32)
}

/// A tune field as cents: ±128 = ±1 octave (measured; the pad's and the layer's add).
pub fn tune_cents(v: i32) -> f64 {
    f64::from(v) * 1200.0 / 128.0
}

/// One layer as the voices play it.
#[derive(Clone, Debug)]
pub struct LayerKit {
    pub sample: Option<Arc<Sample>>,
    pub lo: i32,
    pub hi: i32,
    pub gain: f32,
    pub pan: f64,
    pub cents: f64,
}

/// One pad as the voices play it.
#[derive(Clone, Debug)]
pub struct PadKit {
    pub key: Option<u8>,
    pub gain: f32,
    pub pan: f64,
    pub cents: f64,
    pub cut: i32,
    pub output: usize,
    pub cut_by: i32,
    pub mute: bool,
    pub solo: bool,
    pub take_turns: bool,
    pub layers: Vec<LayerKit>,
    pub envelopes: [Option<Arc<Curve>>; 2],
}

/// What the voices play: the pads, and the pads on each key.
#[derive(Clone, Debug, Default)]
pub struct Kit {
    pub pads: Vec<PadKit>,
    pub by_key: Vec<Vec<u16>>,
    /// Some pad is soloed: only soloed pads play.
    pub solo: bool,
}

impl Kit {
    /// The kit of a saved state; `open(pad, layer, stored path)` gives a layer's sample (`None`: silent).
    pub fn new(st: &State, open: &mut dyn FnMut(usize, usize, &str) -> Option<Arc<Sample>>) -> Kit {
        let pads: Vec<PadKit> = st.pads().iter().enumerate().map(|(i, p)| pad_kit(i, p, open)).collect();
        let solo = pads.iter().any(|p| p.solo);
        let mut by_key = vec![Vec::new(); 128];
        for (i, p) in pads.iter().enumerate() {
            if let Some(k) = p.key
                && p.layers.iter().any(|l| l.sample.is_some())
                && !p.mute
                && (p.solo || !solo)
            {
                by_key[usize::from(k)].push(i as u16);
            }
        }
        Kit { pads, by_key, solo }
    }

    /// Pads that sound on `key`.
    pub fn pads_on(&self, key: u8) -> &[u16] {
        self.by_key.get(usize::from(key)).map_or(&[], |v| v.as_slice())
    }
}

fn pad_kit(i: usize, p: &Pad, open: &mut dyn FnMut(usize, usize, &str) -> Option<Arc<Sample>>) -> PadKit {
    let layers = p
        .layers
        .iter()
        .enumerate()
        .map(|(j, l)| LayerKit {
            sample: if l.path.is_empty() { None } else { open(i, j, &l.path) },
            lo: l.vel_lo,
            hi: l.vel_hi,
            gain: layer_gain(l.volume),
            pan: pan_of(l.pan),
            cents: tune_cents(l.tune),
        })
        .collect();
    PadKit {
        key: u8::try_from(p.key).ok().filter(|&k| k < 128),
        gain: pad_gain(p.volume),
        pan: pan_of(p.pan),
        cents: tune_cents(p.tune),
        cut: p.cut,
        output: usize::try_from(p.output).ok().filter(|&n| n <= OUTPUT_OFFSETS).unwrap_or(0),
        cut_by: p.cut_by,
        mute: p.switches & SW_MUTE != 0,
        solo: p.switches & SW_SOLO != 0,
        take_turns: p.switches & SW_TAKE_TURNS != 0,
        layers,
        envelopes: p.envelopes.clone().map(|c| c.filter(|c| c.enabled).map(Arc::new)),
    }
}

/// The layers of `pad` that hold note velocity `v` (the host's 0..128): `lo <= v < hi`, and a range up to 127 holds
/// every velocity from its low end (measured: 0–63 / 64–127 sounds neither layer at 63; 10–20 sounds at 10, not at
/// 20; 64–127 sounds at 127 and 128). Every layer that holds it plays.
pub fn layers_for(pad: &PadKit, v: i32) -> Vec<usize> {
    (0..pad.layers.len())
        .filter(|&j| {
            let l = &pad.layers[j];
            l.sample.is_some() && l.lo <= v && (v < l.hi || l.hi >= 127)
        })
        .collect()
}

/// A host note still sounding: its own voice id across the layers, its key and host id, and the layers still playing it.
#[derive(Clone, Copy, Debug)]
struct Live {
    id: i32,
    key: u8,
    /// Editor previews do not have a MIDI channel or a host address.
    channel: Option<u8>,
    host: Option<i32>,
    left: u32,
}

impl Live {
    fn matches(&self, channel: u8, key: u8, host: Option<i32>) -> bool {
        // NIH-plug exposes CLAP's wildcard (-1) as u8::MAX for channel and key.
        self.channel.is_some_and(|n| channel == u8::MAX || n == channel)
            && (key == u8::MAX || self.key == key)
            && (host.is_none() || self.host == host)
    }
}

struct PadEnvelopeVoice {
    id: i32,
    walks: [Option<Walk>; 2],
}

/// Each layer keeps its own envelope progress for every overlapping note.
pub struct LayerVoices {
    sampler: Voices,
    envelopes: [Option<Arc<Curve>>; 2],
    active: Vec<PadEnvelopeVoice>,
    rate: f32,
    beats_per_second: f64,
}

impl LayerVoices {
    fn new(rate: f32, sample: Option<Arc<Sample>>) -> Self {
        let mut sampler = Voices::with_room(rate, ROOM);
        sampler.sample = sample;
        Self { sampler, envelopes: [None, None], active: Vec::with_capacity(ROOM), rate, beats_per_second: 2.0 }
    }

    fn set_envelopes(&mut self, envelopes: &[Option<Arc<Curve>>; 2]) {
        if self.envelopes != *envelopes {
            self.envelopes = envelopes.clone();
            self.active.clear();
        }
    }

    fn start(&mut self, id: i32, velocity: f32, pan: f32, volume: f32, block: &Block) {
        self.sampler.note_on_id(ROOT, velocity, Some(id), block);
        self.sampler.volume(Some(id), ROOT, volume);
        self.sampler.pan(Some(id), ROOT, pan);
        if self.envelopes.iter().any(Option::is_some) {
            let walks = std::array::from_fn(|k| self.envelopes[k].as_ref().map(|c| Walk::new(c, 1.0 / f64::from(self.rate), 0.0, true)));
            self.active.push(PadEnvelopeVoice { id, walks });
        }
    }

    fn release(&mut self, id: i32) {
        if let Some(note) = self.active.iter_mut().find(|note| note.id == id) {
            for (walk, curve) in note.walks.iter_mut().zip(&self.envelopes) {
                if let (Some(walk), Some(curve)) = (walk, curve) {
                    walk.release(curve);
                }
            }
        }
    }

    pub fn render(&mut self, left: &mut [f32], right: &mut [f32], block: &Block) {
        if self.active.is_empty() {
            self.sampler.render(left, right, block);
            return;
        }
        let dt = self.beats_per_second;
        let active = &mut self.active;
        let envelopes = &self.envelopes;
        self.sampler.render_shaped(left, right, block, |id, left, right| {
            let Some(note) = id.and_then(|id| active.iter_mut().find(|note| note.id == id)) else { return Some((left, right)) };
            let mut value = [1.0, 0.5];
            for (k, (walk, curve)) in note.walks.iter_mut().zip(envelopes).enumerate() {
                if let (Some(walk), Some(curve)) = (walk, curve) {
                    value[k] = walk.out.clamp(0.0, 1.0);
                    walk.advance(curve, if curve.flags & SYNCED != 0 { dt } else { 1.0 });
                    if k == 0 && value[0] <= 0.0 && walk.finished() {
                        return None;
                    }
                }
            }
            let (l, r) = split(2.0 * f64::from(value[1]) - 1.0);
            Some((left * value[0] * l as f32, right * value[0] * r as f32))
        });
    }
}

pub struct Engine {
    rate: f32,
    kit: Option<Arc<Kit>>,
    /// Voices per pad, per layer, and the settings each layer plays with.
    voices: Vec<Vec<LayerVoices>>,
    beats_per_second: f64,
    blocks: Vec<Vec<Block>>,
    /// The next layer of each pad whose layers take turns.
    turn: Vec<usize>,
    live: Vec<Live>,
    next_id: i32,
    ended: Vec<(u8, u8, Option<i32>)>,
}

impl Engine {
    pub fn new(rate: f32) -> Self {
        Engine { rate: rate.max(1.0), kit: None, voices: Vec::new(), beats_per_second: 2.0, blocks: Vec::new(), turn: Vec::new(), live: Vec::new(), next_id: 0, ended: Vec::new() }
    }

    pub fn set_rate(&mut self, rate: f32) {
        self.rate = rate.max(1.0);
        let kit = self.kit.take();
        self.voices.clear();
        self.set_kit(kit);
    }

    /// Plays `kit` from now on: layers keeping their sample keep their voices; the others start silent.
    pub fn set_kit(&mut self, kit: Option<Arc<Kit>>) {
        let pads = kit.as_ref().map_or(0, |k| k.pads.len());
        self.voices.resize_with(pads, Vec::new);
        self.blocks.resize_with(pads, Vec::new);
        self.turn.resize(pads, 0);
        if let Some(k) = &kit {
            for (i, p) in k.pads.iter().enumerate() {
                let vs = &mut self.voices[i];
                vs.truncate(p.layers.len());
                for (j, l) in p.layers.iter().enumerate() {
                    let same = vs.get(j).is_some_and(|v| match (&v.sampler.sample, &l.sample) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    });
                    if !same {
                        let v = LayerVoices::new(self.rate, l.sample.clone());
                        if j < vs.len() {
                            vs[j] = v;
                        } else {
                            vs.push(v);
                        }
                    }
                    vs[j].set_envelopes(&p.envelopes);
                }
                self.blocks[i] = p.layers.iter().map(|l| Block { cents: p.cents + l.cents, ..Block::default() }).collect();
            }
        }
        self.kit = kit;
    }

    pub fn reset(&mut self) {
        for v in self.voices.iter_mut().flatten() {
            v.sampler.reset();
            v.active.clear();
        }
        self.live.clear();
        self.ended.clear();
    }

    pub fn has_voices(&self) -> bool {
        self.voices.iter().flatten().any(|v| v.sampler.has_voices())
    }

    /// Host voices that ended since the last call (channel, key, host voice id).
    pub fn take_ended(&mut self) -> Vec<(u8, u8, Option<i32>)> {
        std::mem::take(&mut self.ended)
    }

    /// A note starts every pad on its key. The incoming address is kept for release and choke.
    pub fn note_on(&mut self, channel: u8, key: u8, velocity: f32, host: Option<i32>) {
        self.start_note(Some(channel), key, velocity, host);
    }

    pub fn preview(&mut self, key: u8, velocity: f32) {
        self.start_note(None, key, velocity, None);
    }

    fn start_note(&mut self, channel: Option<u8>, key: u8, velocity: f32, host: Option<i32>) {
        let Some(kit) = self.kit.clone() else {
            self.ended.extend(channel.map(|channel| (channel, key, host)));
            return;
        };
        let pads = kit.pads_on(key);
        if pads.is_empty() {
            self.ended.extend(channel.map(|channel| (channel, key, host)));
            return;
        }
        self.next_id = self.next_id.wrapping_add(1) & 0x3fff_ffff;
        let id = self.next_id;
        let v128 = (velocity.clamp(0.0, 1.0) * 128.0).round() as i32;
        let mut left = 0;
        for &p in pads {
            let p = usize::from(p);
            let pad = &kit.pads[p];
            // A pad of a cut group stops the pads that group cuts (itself too, when it is one of them).
            if pad.cut >= 0 {
                for (q, other) in kit.pads.iter().enumerate() {
                    if other.cut_by == pad.cut {
                        for (v, b) in self.voices[q].iter_mut().zip(&self.blocks[q]) {
                            v.sampler.choke(None, ROOT, b);
                        }
                    }
                }
            }
            let mut layers = layers_for(pad, v128);
            if pad.take_turns && layers.len() > 1 {
                let n = layers.len();
                let pick = layers[self.turn[p] % n];
                self.turn[p] = (self.turn[p] + 1) % n;
                layers = vec![pick];
            }
            for j in layers {
                let l = &pad.layers[j];
                let (v, b) = (&mut self.voices[p][j], &self.blocks[p][j]);
                let (pan, g) = pan_pair(pad.pan, l.pan);
                v.start(id, velocity, pan, pad.gain * l.gain * g, b);
                left += 1;
            }
        }
        if left == 0 {
            self.ended.extend(channel.map(|channel| (channel, key, host)));
        } else {
            self.live.push(Live { id, key, channel, host, left });
        }
    }

    pub fn note_off(&mut self, channel: u8, key: u8, host: Option<i32>) {
        for note in self.live.iter().filter(|note| note.matches(channel, key, host)) {
            for layer in self.voices.iter_mut().flatten() {
                layer.release(note.id);
            }
        }
    }

    /// Stop the requested host voice or matching notes across all their layers.
    pub fn choke(&mut self, channel: u8, key: u8, host: Option<i32>) {
        for note in self.live.iter().filter(|note| note.matches(channel, key, host)) {
            for (voices, blocks) in self.voices.iter_mut().zip(&self.blocks) {
                for (voice, block) in voices.iter_mut().zip(blocks) {
                    voice.sampler.choke(Some(note.id), ROOT, block);
                }
            }
        }
    }

    pub fn set_tempo(&mut self, bpm: f64) {
        if bpm.is_finite() && bpm > 0.0 {
            self.beats_per_second = bpm / 60.0;
        }
    }

    /// Every voice stops with a short fade.
    pub fn all_off(&mut self) {
        for v in self.voices.iter_mut().flatten() {
            v.sampler.all_off();
        }
    }

    /// Adds the voices into `left` / `right`.
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.render_outputs(|_, voice, block| voice.render(left, right, block));
    }

    /// Renders each active layer into the stereo output selected by its pad.
    pub fn render_outputs(&mut self, mut render: impl FnMut(usize, &mut LayerVoices, &Block)) {
        let Some(kit) = &self.kit else { return };
        for (pad, (vs, bs)) in self.voices.iter_mut().zip(&self.blocks).enumerate() {
            let output = kit.pads[pad].output;
            for (v, b) in vs.iter_mut().zip(bs) {
                if v.sampler.has_voices() {
                    v.beats_per_second = self.beats_per_second;
                    render(output, v, b);
                }
                for (_, id) in v.sampler.take_ended() {
                    let Some(id) = id else { continue };
                    v.active.retain(|voice| voice.id != id);
                    if let Some(i) = self.live.iter().position(|n| n.id == id) {
                        self.live[i].left -= 1;
                        if self.live[i].left == 0 {
                            let n = self.live.remove(i);
                            self.ended.extend(n.channel.map(|channel| (channel, n.key, n.host)));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{self, State};

    fn tone(rate: u32, frames: usize, amp: f32) -> Arc<Sample> {
        let v: Vec<f32> = (0..frames).map(|i| (i as f32 * 0.07).sin() * amp).collect();
        Arc::new(Sample { rate, left: v.clone(), right: v })
    }

    /// A kit whose layers are tones: the kick pad (key 36) one, pad 1 (key 37) a soft and a hard one.
    fn kit() -> Arc<Kit> {
        let st = state::tests::kit("kick.wav", "soft.wav", "hard.wav");
        Arc::new(Kit::new(&st, &mut |_, _, p| Some(tone(44100, 4410, if p == "soft.wav" { 0.1 } else { 0.5 }))))
    }

    fn peak(e: &mut Engine, n: usize) -> f32 {
        let (mut l, mut r) = (vec![0.0; n], vec![0.0; n]);
        e.render(&mut l, &mut r);
        l.iter().chain(&r).fold(0.0f32, |m, v| m.max(v.abs()))
    }

    #[test]
    fn a_pads_key_plays_its_sample_and_other_keys_are_silent() {
        let mut e = Engine::new(44100.0);
        e.set_kit(Some(kit()));
        e.note_on(0, 60, 1.0, Some(7));
        assert_eq!(e.take_ended(), [(0, 60, Some(7))], "no pad on C5: the note ends at once");
        assert!(peak(&mut e, 512) == 0.0);
        e.note_on(0, 36, 100.0 / 127.0, Some(8));
        let p = peak(&mut e, 512);
        assert!(p > 0.3 && p < 0.7, "{p}");
        // The sample plays to its end, then the note's end is reported.
        for _ in 0..20 {
            peak(&mut e, 512);
        }
        assert!(!e.has_voices());
        assert_eq!(e.take_ended(), [(0, 36, Some(8))]);
    }

    #[test]
    fn chokes_respect_midi_channels_and_report_only_hosted_voices() {
        let mut e = Engine::new(44100.0);
        e.set_kit(Some(kit()));
        e.preview(36, 1.0);
        e.note_on(4, 36, 1.0, Some(7));
        e.note_on(9, 36, 1.0, Some(8));
        assert!(peak(&mut e, 256) > 0.1);

        e.choke(9, 36, Some(7)); // A matching key and ID on a different channel are insufficient.
        peak(&mut e, 512);
        assert!(e.take_ended().is_empty());
        e.choke(9, 36, None);
        peak(&mut e, 512);
        assert_eq!(e.take_ended(), [(9, 36, Some(8))]);
        e.choke(u8::MAX, u8::MAX, None);
        peak(&mut e, 512);
        assert_eq!(e.take_ended(), [(4, 36, Some(7))]);
        assert!(peak(&mut e, 512) > 0.1, "the private preview is still playing");
        e.all_off();
        peak(&mut e, 512);
        assert!(!e.has_voices());
        assert!(e.take_ended().is_empty());
    }

    #[test]
    fn an_enabled_pad_volume_envelope_shapes_only_that_pads_voices() {
        let mut st = state::tests::kit("kick.wav", "soft.wav", "hard.wav");
        let sample = tone(44100, 44100, 0.5);
        let make = |st: &State| Arc::new(Kit::new(st, &mut |_, _, _| Some(sample.clone())));
        let mut engine = Engine::new(44100.0);
        engine.set_kit(Some(make(&st)));
        engine.note_on(0, 36, 1.0, None);
        let untreated = peak(&mut engine, 1024);
        assert!(untreated > 0.4);
        engine.reset();
        st.set_envelope_enabled(1, 0, true);
        let st = State::parse(&st.to_bytes()).unwrap();
        assert!(st.pad(1).unwrap().envelopes[0].as_ref().unwrap().enabled);
        engine.set_kit(Some(make(&st)));
        engine.note_on(0, 36, 1.0, Some(8));
        assert!(peak(&mut engine, 1024) < untreated * 0.2);
        engine.note_on(0, 37, 1.0, None);
        assert!(peak(&mut engine, 1024) > untreated * 0.9);
    }

    #[test]
    fn pad_outputs_keep_the_main_and_offset_layers_separate() {
        let mut st = state::tests::kit("kick.wav", "soft.wav", "hard.wav");
        st.set_pad(1, state::PAD_OUTPUT, 2);
        let kit = Arc::new(Kit::new(&st, &mut |_, _, _| Some(tone(44100, 4410, 0.5))));
        let mut e = Engine::new(44100.0);
        e.set_kit(Some(kit));
        e.note_on(0, 36, 1.0, Some(7));
        let mut outputs = [[[0.0; 512]; 2]; 3];
        e.render_outputs(|port, voice, block| {
            let [l, r] = &mut outputs[port];
            voice.render(l, r, block);
        });
        assert!(outputs[0].iter().flatten().all(|&s| s == 0.0));
        assert!(outputs[1].iter().flatten().all(|&s| s == 0.0));
        assert!(outputs[2].iter().flatten().any(|s| s.abs() > 0.1));
    }

    #[test]
    fn velocity_picks_the_layer() {
        let mut e = Engine::new(44100.0);
        e.set_kit(Some(kit()));
        e.note_on(0, 37, 40.0 / 128.0, None);
        let soft = peak(&mut e, 512);
        e.reset();
        e.note_on(0, 37, 1.0, None);
        let hard = peak(&mut e, 512);
        assert!(soft > 0.0 && hard > 4.0 * soft, "{soft} {hard}");
        // Soft 0–63, hard 64–127: 63 is in neither (the high end is not held), 127 and 128 in the hard one.
        let k = kit();
        let at = |v| layers_for(&k.pads[0], v);
        assert_eq!((at(0), at(62), at(63), at(64), at(127), at(128)), (vec![0], vec![0], vec![], vec![1], vec![1], vec![1]));
    }

    #[test]
    fn a_cut_group_stops_the_pads_it_cuts() {
        let mut st = state::tests::kit("kick.wav", "soft.wav", "hard.wav");
        st.set_sample(2, "hat.wav");
        st.set_sample(6, "open.wav");
        // Closed hat (pad 3) and open hat (pad 7) in group 0, cut by group 0.
        for p in [2, 6] {
            st.set_pad(p, state::PAD_CUT, 0);
            st.set_pad(p, state::PAD_CUT_BY, 0);
        }
        let kit = Arc::new(Kit::new(&st, &mut |_, _, _| Some(tone(44100, 44100, 0.5))));
        let mut e = Engine::new(44100.0);
        e.set_kit(Some(kit));
        e.note_on(0, 46, 1.0, Some(1));
        e.note_on(0, 36, 1.0, Some(2));
        peak(&mut e, 256);
        e.note_on(0, 42, 1.0, Some(3));
        for _ in 0..8 {
            peak(&mut e, 256);
        }
        // The open hat ended (cut); the kick and the closed hat play on.
        assert_eq!(e.take_ended(), [(0, 46, Some(1))]);
    }

    #[test]
    fn layers_taking_turns_play_one_at_a_time() {
        let mut st = State::default();
        st.set_sample(1, "a.wav");
        if let Some(state::Node::Tree(_, kids)) = st.nodes.get_mut(1) {
            let at = kids.iter().position(|n| n.id() == state::P_LAYER).unwrap() + 1;
            kids.insert(at, state::new_layer("b.wav"));
        }
        st.set_pad(1, state::PAD_SWITCHES, SW_TAKE_TURNS);
        let kit = Arc::new(Kit::new(&st, &mut |_, j, _| Some(tone(44100, 4410, if j == 0 { 0.1 } else { 0.5 }))));
        let mut e = Engine::new(44100.0);
        e.set_kit(Some(kit));
        let mut peaks = Vec::new();
        for _ in 0..3 {
            e.note_on(0, 36, 100.0 / 127.0, None);
            peaks.push(peak(&mut e, 256));
            e.reset();
        }
        assert!(peaks[0] < 0.2 && peaks[1] > 0.3 && peaks[2] < 0.2, "{peaks:?}");
    }

    /// The measured laws: volumes on the shared curve at value × 1.28 / 127, pans multiplied, ±128 = ±1 octave.
    #[test]
    fn the_laws_match_the_measurements() {
        let db = |g: f32| 20.0 * g.log10();
        // Pad volume 25 / 50 / 75 / 200 and layer volume 32 / 64 / 96 / 200 (dB against the defaults).
        for (v, m) in [(25, -21.57), (50, -12.54), (75, -5.75), (200, 21.96)] {
            assert!((db(pad_gain(v)) - m).abs() < 0.03, "pad {v}: {}", db(pad_gain(v)));
        }
        for (v, m) in [(32, -24.90), (64, -14.89), (96, -6.99), (200, 15.67)] {
            assert!((db(layer_gain(v)) - m).abs() < 0.03, "layer {v}: {}", db(layer_gain(v)));
        }
        assert_eq!(pad_gain(0), 0.0);
        // Pad and layer both at half right: L −10.67 dB, R +4.65 dB.
        let (pan, g) = pan_pair(pan_of(64), pan_of(64));
        let (l, r) = split(f64::from(pan));
        assert!((db(l as f32 * g) + 10.67).abs() < 0.02 && (db(r as f32 * g) - 4.65).abs() < 0.02, "{pan} {g}");
        let (pan, g) = pan_pair(0.0, 0.0);
        assert!(pan.abs() < 1e-6 && (g - 1.0).abs() < 1e-6, "{pan} {g}");
        assert!((tune_cents(100) - 937.5).abs() < 1e-9 && tune_cents(-128) == -1200.0);
    }

    #[test]
    fn muted_pads_are_silent_and_a_solo_silences_the_others() {
        let mut st = state::tests::kit("kick.wav", "soft.wav", "hard.wav");
        st.set_pad(1, state::PAD_SWITCHES, state::SW_MUTE);
        let k = Kit::new(&st, &mut |_, _, _| Some(tone(44100, 4410, 0.5)));
        assert!(k.pads_on(36).is_empty() && !k.pads_on(37).is_empty());
        st.set_pad(1, state::PAD_SWITCHES, state::SW_SOLO);
        let k = Kit::new(&st, &mut |_, _, _| Some(tone(44100, 4410, 0.5)));
        assert!(!k.pads_on(36).is_empty() && k.pads_on(37).is_empty());
    }
}
