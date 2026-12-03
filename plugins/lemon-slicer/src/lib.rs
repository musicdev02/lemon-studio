// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Lemon Slicer: Lemon Studio's recreation of Fruity Slicer as a VST3 / CLAP plugin (nih-plug). A loop cut into
//! slices; slice n plays on key C5 + n; the editor dumps the slices to the piano roll (host link).
//!
// spec: plugins/lemon-slicer.md, plugins/fruity-slicer.md, plugins/plugin-formats.md
#![allow(semicolon_in_expressions_from_non_local_macros)]

pub mod dsp;
pub mod dump;
#[cfg(feature = "editor")]
pub mod editor;
pub mod params;
pub mod slicing;
pub mod state;
pub mod view;

use std::num::NonZeroU32;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nih_plug::prelude::*;
use os_engine::sample::Sample;

use params::SlicerParams;
use state::{State, H_BEATS, H_BPM};

/// Source B uses the keys below the existing default Slicer range.
pub const SECOND_KEYS: usize = 60;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Source {
    #[default]
    A,
    B,
}

impl Source {
    pub const ALL: [Self; 2] = [Self::A, Self::B];

    pub fn index(self) -> usize {
        match self {
            Self::A => 0,
            Self::B => 1,
        }
    }
}

/// A source's audio, resolved path, and prepared notes. Each source updates independently.
#[derive(Default)]
pub struct Deck {
    pub kit: Mutex<Option<Arc<dsp::Kit>>>,
    pub kit_version: AtomicU64,
    media: Mutex<(String, Option<Arc<Sample>>)>,
}

impl Deck {
    pub fn sample(&self) -> Option<Arc<Sample>> {
        self.media.lock().ok().and_then(|media| media.1.clone())
    }

    pub fn loaded_path(&self) -> String {
        self.media.lock().map(|media| media.0.clone()).unwrap_or_default()
    }

    fn rebuild(&self, st: &State) {
        let kit = self.sample().map(|s| Arc::new(dsp::Kit::new(s, st)));
        if let Ok(mut current) = self.kit.lock() {
            *current = kit;
        }
        self.kit_version.fetch_add(1, Ordering::AcqRel);
    }

    fn replace_media(&self, path: &str, sample: Option<Arc<Sample>>, st: &State) {
        if let Ok(mut current) = self.media.lock() {
            *current = (path.to_owned(), sample);
        }
        self.rebuild(st);
    }
}

/// What the audio thread and the editor share.
#[derive(Default)]
pub struct Shared {
    pub decks: [Deck; 2],
    /// The source, key, velocity and on/off state of editor preview notes.
    pub previews: Mutex<Vec<(Source, u8, f32, bool)>>,
    /// The project's tempo as the host last gave it (f64 bits; 0 = not known).
    pub tempo: AtomicU64,
    /// Set while an editor is open.
    pub editor_open: AtomicBool,
}

impl Shared {
    pub fn deck(&self, source: Source) -> &Deck {
        &self.decks[source.index()]
    }

    pub fn sample(&self) -> Option<Arc<Sample>> {
        self.deck(Source::A).sample()
    }

    /// The host's tempo, if it gave one.
    pub fn tempo(&self) -> Option<f64> {
        Some(f64::from_bits(self.tempo.load(Ordering::Relaxed))).filter(|t| *t > 0.0)
    }

    pub fn rebuild(&self, params: &SlicerParams) {
        self.deck(Source::A).rebuild(&params.state());
    }

    /// Replaces the saved state of source A and prepares it for playback.
    pub fn set_state(&self, params: &SlicerParams, st: &State) {
        params.set_raw(st.to_bytes());
        self.deck(Source::A).rebuild(st);
    }

    pub fn set_second_state(&self, params: &SlicerParams, st: &State, rebuild: bool) {
        if let Some(path) = params.second_path() {
            params.set_second(path, st);
            if rebuild {
                self.deck(Source::B).rebuild(st);
            }
        }
    }

    /// Opens the saved state with the supplied resolved path. An unavailable source plays silence.
    pub fn open(&self, path: &str, params: &SlicerParams) -> Result<(), String> {
        self.open_source(Source::A, path, &params.state())
    }

    fn open_source(&self, source: Source, path: &str, st: &State) -> Result<(), String> {
        let loaded = if path.is_empty() { Ok(None) } else { os_engine::sample::load_shared(Path::new(path)).map(Some).map_err(|e| e.to_string()) };
        match loaded {
            Ok(sample) => {
                self.deck(source).replace_media(path, sample, st);
                Ok(())
            }
            Err(error) => {
                self.deck(source).replace_media(path, None, st);
                Err(error)
            }
        }
    }

    pub fn load(&self, path: &str, params: &SlicerParams) -> Result<(), String> {
        self.load_source(Source::A, path, params)
    }

    /// Loads source audio and its WAV cues, otherwise deriving slice markers from transients.
    pub fn load_source(&self, source: Source, path: &str, params: &SlicerParams) -> Result<(), String> {
        let st = match source {
            Source::A => params.state(),
            Source::B => {
                if uses_second_range(&params.state()) {
                    return Err("Source A has assigned keys below MIDI 60. Move them before loading source B.".into());
                }
                params.second_state().unwrap_or_default()
            }
        };
        let (mut st, sample) = file_state(path, st)?;
        match source {
            Source::A => {
                if let Ok(mut p) = params.sample_path.write() {
                    *p = path.to_owned();
                }
                params.set_raw(st.to_bytes());
            }
            Source::B => {
                if !assign_second_keys(&mut st) {
                    return Err("Source B supports up to 60 slices".into());
                }
                params.set_second(path.to_owned(), &st);
            }
        }
        self.deck(source).replace_media(path, Some(sample), &st);
        Ok(())
    }

    pub fn clear_second(&self, params: &SlicerParams) {
        params.clear_second();
        self.deck(Source::B).replace_media("", None, &State::default());
    }
}

fn uses_second_range(st: &State) -> bool {
    (0..st.slices.len()).any(|i| (0..SECOND_KEYS as i32).contains(&st.key_of(i)))
}

fn valid_second(st: &State) -> bool {
    let mut used = [false; SECOND_KEYS];
    st.slices.iter().all(|slice| {
        usize::try_from(slice.root).ok().and_then(|key| used.get_mut(key))
            .is_some_and(|taken| !std::mem::replace(taken, true))
    })
}

/// Assigns free source B keys to new markers while leaving existing assignments in place.
fn assign_second_keys(st: &mut State) -> bool {
    if st.slices.len() > SECOND_KEYS {
        return false;
    }
    let mut used = [false; SECOND_KEYS];
    for slice in &mut st.slices {
        if let Some(taken) = usize::try_from(slice.root).ok().and_then(|key| used.get_mut(key))
            && !std::mem::replace(taken, true)
        {
            continue;
        }
        slice.root = -1;
    }
    let mut free = used.into_iter().enumerate().filter(|&(_, used)| !used).map(|(key, _)| key as i32);
    for slice in st.slices.iter_mut().filter(|slice| slice.root < 0) {
        slice.root = free.next().expect("second source has at most one slice per key");
    }
    true
}

/// State `st` with loop file `path` loaded: its beats and tempo from its `acid` chunk (else guessed), its own slices
/// when it has cue points, else Medium auto slicing (spec: plugins/lemon-slicer.md §3); the settings stay. Also the
/// sample read. The editor's Load, and a new channel for a file sent from Tesla (spec: plugins/tesla/README.md
/// "Sending slices to Lemon Slicer"). The error names the path (once: the decoder's own error starts with it) and why.
pub fn file_state(path: &str, st: State) -> Result<(State, Arc<Sample>), String> {
    slice_file(path, st, false)
}

/// Load a loop whose slice boundaries come from its WAV cue markers.
pub fn marked_file_state(path: &str) -> Result<(State, Arc<Sample>), String> {
    slice_file(path, State::default(), true)
}

fn slice_file(path: &str, mut st: State, require_markers: bool) -> Result<(State, Arc<Sample>), String> {
    let s = os_engine::sample::load_shared(Path::new(path)).map_err(|e| e.to_string())?;
    let info = std::fs::read(path).map(|b| slicing::wav_info(&b)).unwrap_or_default();
    st.set_path(path);
    let seconds = s.frames() as f64 / f64::from(s.rate.max(1));
    let guess = || slicing::guess_tempo(s.frames(), s.rate);
    let (beats, bpm) = match (info.beats, info.bpm) {
        (Some(b), Some(t)) => (b, t),
        (Some(b), None) if seconds > 0.0 => (b, (f64::from(b) * 60.0 / seconds) as f32),
        (None, Some(t)) => {
            let beats = (f64::from(t) * seconds / 60.0) as f32;
            if beats.is_finite() && beats > 0.0 { (beats, t) } else { guess() }
        }
        _ => guess(),
    };
    st.set_f32(H_BEATS, beats);
    st.set_f32(H_BPM, bpm);
    st.slices = slicing::builtin(&info, s.frames());
    if st.slices.is_empty() {
        if require_markers {
            return Err("Choose a WAV loop with slice cue markers".into());
        }
        st.slices = slicing::auto(&s.left, &s.right, s.rate, slicing::AUTO_DB[1]);
    }
    Ok((st, s))
}

/// The file a state's sample is opened from: the host's resolved path, else the stored one (FL's placeholders made
/// real where the factory data is found).
pub fn sample_file(params: &SlicerParams) -> String {
    let given = params.sample_path.read().map(|p| p.clone()).unwrap_or_default();
    if given.is_empty() {
        resolve_file(params.state().path())
    } else {
        resolve_relative(given)
    }
}

pub(crate) fn second_file(params: &SlicerParams) -> String {
    resolve_relative(params.second_path().unwrap_or_default())
}

fn resolve_relative(path: String) -> String {
    if path.starts_with("./") || path.starts_with(".\\") { resolve_file(path) } else { path }
}

fn resolve_file(stored: String) -> String {
    if stored.is_empty() {
        return stored;
    }
    os_engine::SampleLibrary::new(os_engine::SampleLibrary::default_factory_dir())
        .resolve(&stored)
        .map_or(stored, |path| path.to_string_lossy().into_owned())
}


struct Player {
    engine: dsp::Engine,
    kit: Option<Arc<dsp::Kit>>,
    kit_seen: u64,
}

impl Default for Player {
    fn default() -> Self {
        Self { engine: dsp::Engine::new(44_100.0), kit: None, kit_seen: u64::MAX }
    }
}

impl Player {
    fn take_kit(&mut self, deck: &Deck) {
        let version = deck.kit_version.load(Ordering::Acquire);
        if version != self.kit_seen && let Ok(kit) = deck.kit.try_lock() {
            // A held voice cannot move to another source file.
            if self.kit.as_ref().is_some_and(|before| kit.as_ref().is_none_or(|after| !Arc::ptr_eq(&before.sample, &after.sample))) {
                self.engine.all_off();
            }
            self.kit = kit.clone();
            self.kit_seen = version;
        }
    }

    fn plays(&self, key: u8) -> bool {
        self.kit.as_ref().is_some_and(|kit| kit.keys.get(usize::from(key)).is_some_and(Option::is_some))
    }

    fn render(&mut self, left: &mut [f32], right: &mut [f32], block: &dsp::Block) {
        self.engine.render(self.kit.as_deref(), left, right, block);
    }
}

#[derive(Default)]
pub struct LemonSlicer {
    params: Arc<SlicerParams>,
    shared: Arc<Shared>,
    players: [Player; 2],
}

impl LemonSlicer {
    fn take_kit(&mut self) {
        for source in Source::ALL {
            self.players[source.index()].take_kit(self.shared.deck(source));
        }
    }

    fn block(&self) -> dsp::Block {
        let v = self.params.values();
        dsp::Block {
            cents: f64::from(v.pitch), attack_ms: f64::from(v.attack), decay_ms: f64::from(v.decay),
            declick: v.declick, to_end: v.to_end, stretch: params::stretch_factor(v.stretch),
            fit_tempo: v.auto_fit.then(|| self.shared.tempo()).flatten(),
        }
    }
}

impl Plugin for LemonSlicer {
    const NAME: &'static str = "Lemon Slicer";
    const VENDOR: &'static str = "Lemon Studio";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: None,
        main_output_channels: NonZeroU32::new(2),
        ..AudioIOLayout::const_default()
    }];
    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    #[cfg(feature = "editor")]
    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        Some(Box::new(editor::SlicerEditor::new(self.params.clone(), self.shared.clone())))
    }

    fn initialize(&mut self, _layout: &AudioIOLayout, config: &BufferConfig, _ctx: &mut impl InitContext<Self>) -> bool {
        let first = self.params.state();
        let second = self.params.second_state();
        for (source, state, path) in [
            (Source::A, Some(first), sample_file(&self.params)),
            (Source::B, second, second_file(&self.params)),
        ] {
            self.players[source.index()].engine.set_rate(config.sample_rate);
            let deck = self.shared.deck(source);
            let state = state.unwrap_or_default();
            if path != deck.loaded_path() || (!path.is_empty() && deck.sample().is_none()) {
                if let Err(e) = self.shared.open_source(source, &path, &state) {
                    nih_log!("Lemon Slicer: {e}");
                }
            } else {
                deck.rebuild(&state);
            }
        }
        self.take_kit();
        true
    }

    fn reset(&mut self) {
        for player in &mut self.players {
            player.engine.reset();
        }
    }

    fn process(&mut self, buffer: &mut Buffer, _aux: &mut AuxiliaryBuffers, ctx: &mut impl ProcessContext<Self>) -> ProcessStatus {
        if let Some(t) = ctx.transport().tempo {
            self.shared.tempo.store(t.to_bits(), Ordering::Relaxed);
        }
        self.take_kit();
        let blk = self.block();
        if let Ok(mut q) = self.shared.previews.try_lock() {
            for (source, key, vel, on) in q.drain(..) {
                let player = &mut self.players[source.index()];
                if on {
                    player.engine.note_on(player.kit.as_deref(), None, key, vel, None);
                } else {
                    player.engine.note_off(None, key, None, &blk);
                }
            }
        }
        let len = buffer.samples();
        let out = buffer.as_slice();
        for ch in out.iter_mut() {
            ch.fill(0.0);
        }
        if out.len() < 2 {
            return ProcessStatus::Normal;
        }
        let (left, right) = out.split_at_mut(1);
        let mut at = 0;
        while let Some(ev) = ctx.next_event() {
            let t = (ev.timing() as usize).min(len);
            if t > at {
                for player in &mut self.players {
                    player.render(&mut left[0][at..t], &mut right[0][at..t], &blk);
                }
                at = t;
            }
            if let NoteEvent::NoteOn { channel, note, velocity, voice_id, .. } = ev {
                // Legacy channel A keeps priority if an outside host supplies a conflicting state.
                if let Some(player) = self.players.iter_mut().find(|player| player.plays(note)) {
                    player.engine.note_on(player.kit.as_deref(), Some(channel), note, velocity, voice_id);
                }
                continue;
            }
            for player in &mut self.players {
                let engine = &mut player.engine;
                match ev {
                    NoteEvent::NoteOff { channel, note, voice_id, .. } => engine.note_off(Some(channel), note, voice_id, &blk),
                    NoteEvent::PolyTuning { channel, note, voice_id, tuning, .. } => engine.tune(channel, note, voice_id, f64::from(tuning)),
                    NoteEvent::PolyPan { channel, note, voice_id, pan, .. } => engine.pan(channel, note, voice_id, pan),
                    NoteEvent::Choke { channel, note, voice_id, .. } => engine.choke(channel, note, voice_id),
                    NoteEvent::MidiCC { cc: 120 | 123, .. } => engine.all_off(),
                    _ => {}
                }
            }
        }
        if at < len {
            for player in &mut self.players {
                player.render(&mut left[0][at..len], &mut right[0][at..len], &blk);
            }
        }
        let last = (len as u32).saturating_sub(1);
        for player in &mut self.players {
            for (channel, note, voice_id) in player.engine.take_ended() {
                ctx.send_event(NoteEvent::VoiceTerminated { timing: last, voice_id, channel, note });
            }
        }
        if self.players.iter().any(|player| player.engine.has_voices()) { ProcessStatus::KeepAlive } else { ProcessStatus::Normal }
    }

}

impl ClapPlugin for LemonSlicer {
    const CLAP_ID: &'static str = "org.lemonstudio.lemon-slicer";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Lemon Studio's loop slicer");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::Instrument, ClapFeature::Sampler, ClapFeature::Stereo];
}

impl Vst3Plugin for LemonSlicer {
    const VST3_CLASS_ID: [u8; 16] = *b"LemonStudioSlicr";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Instrument, Vst3SubCategory::Sampler];
}

// Built as a plugin module: the C entry points hosts look for. Linked into Lemon Studio (`linked` feature): only the
// symbol-free table, so several Lemon plugins fit in one program (spec: plugins/plugin-formats.md).
#[cfg(not(feature = "linked"))]
nih_export_clap!(LemonSlicer);
#[cfg(not(feature = "linked"))]
nih_export_vst3!(LemonSlicer);
os_plugkit::linked_clap_entry!(LemonSlicer);

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A loop file: 2 s of 44.1 kHz stereo 16-bit clicks every half second, with `extra` chunks.
    pub(crate) fn loop_file(name: &str, extra: &[Vec<u8>]) -> std::path::PathBuf {
        let frames = 88200usize;
        let mut data = Vec::with_capacity(frames * 4);
        for i in 0..frames {
            let v: i16 = if i % 22050 < 200 { if i % 2 == 0 { 20000 } else { -20000 } } else { 0 };
            data.extend(v.to_le_bytes());
            data.extend(v.to_le_bytes());
        }
        let mut fmt = Vec::new();
        fmt.extend(1u16.to_le_bytes());
        fmt.extend(2u16.to_le_bytes());
        fmt.extend(44100u32.to_le_bytes());
        fmt.extend((44100u32 * 4).to_le_bytes());
        fmt.extend(4u16.to_le_bytes());
        fmt.extend(16u16.to_le_bytes());
        let mut body = b"WAVE".to_vec();
        for (id, b) in [(b"fmt ", &fmt), (b"data", &data)] {
            body.extend(id);
            body.extend((b.len() as u32).to_le_bytes());
            body.extend(b);
        }
        for e in extra {
            body.extend(e);
        }
        let mut file = b"RIFF".to_vec();
        file.extend((body.len() as u32).to_le_bytes());
        file.extend(body);
        let p = std::env::temp_dir().join(format!("lemon-slicer-{}-{name}.wav", std::process::id()));
        std::fs::write(&p, file).unwrap();
        p
    }

    #[test]
    fn loading_a_loop_slices_it_and_keys_play_the_slices() {
        let p = loop_file("hits", &[]);
        let params = SlicerParams::default();
        let sh = Shared::default();
        sh.load(&p.to_string_lossy(), &params).unwrap();
        let st = params.state();
        // No acid chunk: 2 s taken as 4 beats at 120 BPM; Medium auto slicing finds the four clicks.
        assert_eq!((st.beats(), st.bpm()), (4.0, 120.0));
        let starts: Vec<u32> = st.slices.iter().map(|s| s.start).collect();
        assert_eq!(starts, [0, 22050, 44100, 66150]);
        assert_eq!(st.path(), p.to_string_lossy());
        assert_eq!(*params.sample_path.read().unwrap(), p.to_string_lossy());
        let kit = sh.deck(Source::A).kit.lock().unwrap().clone().unwrap();
        assert_eq!(kit.keys[63], Some(3));
        let mut e = dsp::Engine::new(44100.0);
        e.note_on(Some(&kit), Some(0), 61, 1.0, None);
        let (mut l, mut r) = (vec![0.0; 300], vec![0.0; 300]);
        e.render(Some(&kit), &mut l, &mut r, &dsp::Block::default());
        assert!(l.iter().any(|v| v.abs() > 0.3));
        let _ = std::fs::remove_file(p);
    }

    #[cfg(feature = "editor")]
    #[test]
    fn replacing_the_editor_loop_does_not_reuse_a_held_notes_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name, marker: usize, silence: usize, stereo: [f32; 2]| {
            let mut bytes = Vec::new();
            let data: Vec<_> = (0..4096).flat_map(|frame| if frame < marker + silence { [0.0; 2] } else { stereo }).collect();
            os_engine::wav::write_f32_stereo(&mut bytes, 48000, &data).unwrap();
            for chunk in slicing::tests_support::cue_chunks(&[(0, "Intro"), (marker as u32, "Start")]) {
                bytes.extend(chunk);
            }
            let size = (bytes.len() - 8) as u32;
            bytes[4..8].copy_from_slice(&size.to_le_bytes());
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let first = make("Before.wav", 128, 0, [0.25, 0.125]);
        let next = make("After.wav", 512, 8, [0.5, -0.125]);
        let before_bytes = std::fs::read(&first).unwrap();
        let next_bytes = std::fs::read(&next).unwrap();
        let mut plugin = LemonSlicer::default();
        plugin.players[0].engine.set_rate(48000.0);
        let mut editor = editor::Logic::new(plugin.params.clone(), plugin.shared.clone(), None);
        let block = dsp::Block { decay_ms: 0.0, declick: false, ..Default::default() };
        let render = |plugin: &mut LemonSlicer| {
            let (mut left, mut right) = ([0.0; 64], [0.0; 64]);
            plugin.take_kit();
            plugin.players[0].engine.render(plugin.players[0].kit.as_deref(), &mut left, &mut right, &block);
            left.into_iter().zip(right).collect::<Vec<_>>()
        };
        editor.load(first.to_str().unwrap());
        plugin.take_kit();
        plugin.players[0].engine.note_on(plugin.players[0].kit.as_deref(), Some(2), 61, 1.0, Some(14));
        assert_eq!(render(&mut plugin), vec![(0.25, 0.125); 64]);

        let old_state = plugin.params.state().to_bytes();
        editor.load(dir.path().join("Absent.wav").to_str().unwrap());
        assert_eq!(plugin.params.state().to_bytes(), old_state);
        assert_eq!(render(&mut plugin), vec![(0.25, 0.125); 64]);
        assert!(plugin.players[0].engine.take_ended().is_empty());

        let mut renamed = plugin.params.state();
        renamed.slices[1].name = b"Tone".to_vec();
        plugin.shared.set_state(&plugin.params, &renamed);
        assert_eq!(render(&mut plugin), vec![(0.25, 0.125); 64]);
        assert!(plugin.players[0].engine.take_ended().is_empty());

        editor.load(next.to_str().unwrap());
        assert_eq!(plugin.params.state().slices[1].start, 512);
        let replaced = render(&mut plugin);
        eprintln!("Slicer output immediately after replacing a held loop: {:?}", &replaced[..4]);
        assert_eq!(replaced, vec![(0.0, 0.0); 64]);
        assert_eq!(plugin.players[0].engine.take_ended(), [(2, 61, Some(14))]);

        plugin.players[0].engine.note_on(plugin.players[0].kit.as_deref(), Some(2), 61, 1.0, Some(15));
        let new_note = render(&mut plugin);
        assert_eq!(new_note[..8], [(0.0, 0.0); 8]);
        assert_eq!(new_note[8..], [(0.5, -0.125); 56]);
        assert_eq!(std::fs::read(first).unwrap(), before_bytes);
        assert_eq!(std::fs::read(next).unwrap(), next_bytes);
    }

    #[test]
    fn a_files_markers_and_tempo_win() {
        let mut extra = slicing::tests_support::cue_chunks(&[(0, "Kick"), (44100, "Snare")]);
        extra.push(slicing::tests_support::acid(8, 240.0));
        let p = loop_file("markers", &extra);
        let params = SlicerParams::default();
        let sh = Shared::default();
        sh.load(&p.to_string_lossy(), &params).unwrap();
        let st = params.state();
        assert_eq!((st.beats(), st.bpm()), (8.0, 240.0));
        assert_eq!(st.slices.iter().map(|s| s.name()).collect::<Vec<_>>(), ["Kick", "Snare"]);
        // A restored state opens its sample and keeps its slices.
        let q = SlicerParams::default();
        q.set_raw(params.raw_copy());
        let sh2 = Shared::default();
        sh2.open(&sample_file(&q), &q).unwrap();
        assert_eq!(sh2.deck(Source::A).kit.lock().unwrap().as_ref().unwrap().spans.len(), 2);
        assert!(sh2.open("Z:\\nowhere.wav", &q).is_err());
        assert!(sh2.deck(Source::A).kit.lock().unwrap().is_none());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn one_shot_tags_do_not_supply_loop_tempo() {
        let mut acid = slicing::tests_support::acid(3, 90.0);
        acid[8] = 1; // ACID one-shot, even though both timing fields are populated.
        let p = loop_file("one-shot-tag", &[acid]);
        let (state, _) = file_state(p.to_str().unwrap(), State::default()).unwrap();
        assert_eq!((state.beats(), state.bpm()), (4.0, 120.0));
        std::fs::remove_file(p).unwrap();
    }
}
