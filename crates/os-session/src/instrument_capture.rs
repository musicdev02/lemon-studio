// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Captures rooted key and velocity zones to a standalone SoundFont. The detached source plays dry.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};
use std::thread::JoinHandle;

use lemon_soundfont::{sf2::{Font, MAX_CYCLE_GROUPS, MAX_ROUND_ROBIN, cycle_ranges_overlap, g}, state::State};
use os_engine::{Instrument, TransportInfo};
use os_host::SharedPlugin;
use os_model::ChannelKind;

use crate::{capture_font::{self, Zone}, session::Session};

mod mapped_font;
pub use mapped_font::read_map;

const RATE: u32 = 48_000;
const BLOCK: usize = 512;
const MAX_ZONES: usize = 24;
const MAX_LAYERS: u8 = 8;
const MAX_CAPTURE_MS: u32 = MAX_ZONES as u32 * 8000;

pub const MAX_MAPPED_ZONES: usize = MAX_ZONES * MAX_LAYERS as usize;
const MAX_MAPPED_FRAMES: usize = (MAX_CAPTURE_MS / 1000 * RATE) as usize;
// Allow two i16 channels and the SoundFont tables, even for the maximum-sized map.
const MAX_BANK_BYTES: usize = MAX_MAPPED_FRAMES * 4 + 1_000_000;
pub const PREVIEW_HOLD: usize = RATE as usize;
pub const PREVIEW_RELEASE: usize = RATE as usize / 2;
const MIN_LOOP_FRAMES: u32 = 32;

/// Portable controls on a pair of SoundFont sample zones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ZoneTone {
    /// Initial attenuation in SoundFont centibels.
    pub attenuation_cb: u16,
    /// Stereo pan from −100 to +100 percent.
    pub pan: i16,
    /// Pitch adjustment from −99 to +99 cents.
    pub fine_cents: i16,
}

impl ZoneTone {
    pub const MAX_ATTENUATION: u16 = 1440;

    fn validate(self) -> Result<(), String> {
        if self.attenuation_cb > Self::MAX_ATTENUATION {
            return Err(format!("Enter attenuation in 0–{} cB", Self::MAX_ATTENUATION));
        }
        if !(-100..=100).contains(&self.pan) {
            return Err("Enter pan in −100–100 percent".into());
        }
        if !(-99..=99).contains(&self.fine_cents) {
            return Err("Enter fine tuning in −99–99 cents".into());
        }
        Ok(())
    }

    pub(super) fn generators(self, side: usize) -> impl Iterator<Item = (u16, i16)> {
        let base = if side == 0 { -500 } else { 500 };
        let pan = (base + 10 * self.pan).clamp(-500, 500);
        [
            Some((g::PAN as u16, pan)),
            (self.attenuation_cb != 0).then_some((g::ATTENUATION as u16, self.attenuation_cb as i16)),
            (self.fine_cents != 0).then_some((g::FINE_TUNE as u16, self.fine_cents)),
        ].into_iter().flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapping {
    pub path: PathBuf,
    pub low: u8,
    pub high: u8,
    pub root: u8,
    pub velocity: [u8; 2],
    /// A forward sustain loop as a half-open frame range.
    pub loop_frames: Option<[u32; 2]>,
    /// Group 0 layers normally. Groups 1–4 cycle in zone list order.
    pub cycle_group: u8,
    pub tone: ZoneTone,
    embedded: Option<EmbeddedSource>,
}

#[derive(Clone)]
struct EmbeddedSource {
    pcm: Arc<Vec<i16>>,
    starts: [usize; 2],
    frames: usize,
    rate: u32,
    zone: usize,
}

impl std::fmt::Debug for EmbeddedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddedSource").field("zone", &self.zone).field("frames", &self.frames).field("rate", &self.rate).finish()
    }
}

impl PartialEq for EmbeddedSource {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pcm, &other.pcm) && self.starts == other.starts && self.frames == other.frames
            && self.rate == other.rate && self.zone == other.zone
    }
}
impl Eq for EmbeddedSource {}

impl Mapping {
    pub fn from_sample(path: PathBuf, default_root: u8) -> Self {
        let root = os_engine::sample::wav_tags(&path).unity_note.unwrap_or(default_root);
        let loop_frames = lemon_sampler::source_info(&path).1.file_loop.and_then(|(start, end)| {
            let end = end.checked_add(1)?;
            (end.saturating_sub(start) >= MIN_LOOP_FRAMES).then_some([start, end])
        });
        Self { path, low: root, high: root, root, velocity: [0, 127], loop_frames, cycle_group: 0, tone: ZoneTone::default(), embedded: None }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.tone.validate()?;
        let [low_velocity, high_velocity] = self.velocity;
        if self.low > self.high || self.high > 127 || self.root > 127 || low_velocity > high_velocity || high_velocity > 127 {
            return Err("Enter ordered MIDI key and velocity ranges in 0–127 and a root key in 0–127".into());
        }
        if self.cycle_group > MAX_CYCLE_GROUPS {
            return Err(format!("Choose a cycle group in 0–{MAX_CYCLE_GROUPS}"));
        }
        if self.loop_frames.is_some_and(|[start, end]| end.saturating_sub(start) < MIN_LOOP_FRAMES) {
            return Err(format!("The loop end must be at least {MIN_LOOP_FRAMES} frames after the start"));
        }
        if self.embedded.is_none() && !self.path.is_file() {
            return Err(format!("Could not find {}", self.path.display()));
        }
        Ok(())
    }

    pub fn label(&self) -> String {
        let name = self.path.file_name().unwrap_or(self.path.as_os_str()).to_string_lossy();
        self.embedded.as_ref().map_or_else(|| name.to_string(), |source| format!("{name} · sample {}", source.zone + 1))
    }
}

pub fn validate_mappings(mappings: &[Mapping]) -> Result<(), String> {
    if !(1..=MAX_MAPPED_ZONES).contains(&mappings.len()) {
        return Err(format!("Add 1–{MAX_MAPPED_ZONES} sample zones"));
    }
    mappings.iter().try_for_each(Mapping::validate)?;
    let mut ranges = Vec::new();
    for group in 1..=MAX_CYCLE_GROUPS {
        let mut takes = mappings.iter().filter(|zone| zone.cycle_group == group);
        let Some(first) = takes.next() else { continue };
        let range = (first.low, first.high, first.velocity);
        if !(2..=MAX_ROUND_ROBIN).contains(&(takes.clone().count() + 1)) {
            return Err(format!("Cycle group {group} needs 2–{MAX_ROUND_ROBIN} zones"));
        }
        if takes.any(|zone| (zone.low, zone.high, zone.velocity) != range) {
            return Err(format!("Cycle group {group} needs matching key and velocity ranges"));
        }
        if let Some((other, _)) = ranges.iter().find(|(_, other_range)| cycle_ranges_overlap(range, *other_range)) {
            return Err(format!("Cycle groups {other} and {group} overlap in both key and velocity"));
        }
        ranges.push((group, range));
    }
    Ok(())
}

/// Audition the same bank representation and note-off behavior the exported instrument uses.
pub fn preview(mappings: &[Mapping], key: u8, velocity: u8) -> Result<os_engine::sample::Sample, String> {
    preview_in(mappings, key, velocity, &Signals::default())
}

fn preview_in(mappings: &[Mapping], key: u8, velocity: u8, signals: &Signals) -> Result<os_engine::sample::Sample, String> {
    signals.check()?;
    validate_mappings(mappings)?;
    if key > 127 || !(1..=127).contains(&velocity) {
        return Err("Use a preview key in 0–127 and a velocity in 1–127".into());
    }
    let matched: Vec<_> = mappings.iter().filter(|m| (m.low..=m.high).contains(&key) && (m.velocity[0]..=m.velocity[1]).contains(&velocity)).cloned().collect();
    if matched.is_empty() {
        return Err("This key and velocity are outside the mapped zones".into());
    }
    let zones = mapped_zones(matched, signals)?;
    signals.check()?;
    let font = Font::parse(&capture_font::encode("Sample preview", &zones)?)?;
    signals.check()?;
    use lemon_soundfont::dsp::{Engine, Patch};
    let mut engine = Engine::new(RATE as f32);
    engine.set_patch(Some(Arc::new(Patch { font: Arc::new(font), preset: Some(0), overrides: Default::default() })));
    let count = zones.iter().filter(|zone| zone.cycle_group != 0).count();
    let (notes, hold, tail) = if count > 1 { (count, RATE as usize / 8, RATE as usize / 8) }
        else { (1, PREVIEW_HOLD, PREVIEW_RELEASE) };
    let mut left = vec![0.0; notes * (hold + tail)];
    let mut right = vec![0.0; left.len()];
    for (l, r) in left.chunks_mut(hold + tail).zip(right.chunks_mut(hold + tail)) {
        signals.check()?;
        engine.note_on(key, f32::from(velocity) / 128.0, None);
        engine.render(&mut l[..hold], &mut r[..hold]);
        engine.note_off(key, None);
        engine.render(&mut l[hold..], &mut r[hold..]);
    }
    Ok(os_engine::sample::Sample { rate: RATE, left, right })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub low: u8,
    pub high: u8,
    pub width: u8,
    pub velocity: u8,
    pub layers: u8,
    pub hold_ms: u32,
    pub tail_ms: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self { low: 36, high: 83, width: 6, velocity: 100, layers: 1, hold_ms: 750, tail_ms: 250 }
    }
}

impl Settings {
    fn plan(&self) -> Result<Vec<CaptureNote>, String> {
        if self.low > self.high || self.high > 127 || !(1..=24).contains(&self.width) || !(1..=127).contains(&self.velocity) {
            return Err("Use MIDI keys 0–127 in ascending order, zone width 1–24, and velocity 1–127".into());
        }
        if !(10..=4000).contains(&self.hold_ms) || self.tail_ms > 4000 {
            return Err("Use a hold time of 10–4000 ms and a tail of 0–4000 ms".into());
        }
        if !(1..=MAX_LAYERS).contains(&self.layers) || self.layers > self.velocity {
            return Err("Use 1–8 velocity layers, up to the maximum capture velocity".into());
        }
        let ranges = (self.low..=self.high).step_by(self.width.into());
        let zone_count = ranges.len();
        if zone_count > MAX_ZONES {
            return Err(format!("Use at most {MAX_ZONES} zones by widening each zone or shortening the note range"));
        }
        let capture_ms = zone_count as u32 * u32::from(self.layers) * (self.hold_ms + self.tail_ms);
        if capture_ms > MAX_CAPTURE_MS {
            return Err("Shorten the capture or use fewer key zones or velocity layers".into());
        }
        let mut plan = Vec::with_capacity(zone_count * usize::from(self.layers));
        for low in ranges {
            let high = self.high.min(low.saturating_add(self.width - 1));
            let root = low + (high - low) / 2;
            let mut min = 0;
            for layer in 1..=self.layers {
                let velocity = (u16::from(self.velocity) * u16::from(layer)).div_ceil(u16::from(self.layers)) as u8;
                let max = if layer == self.layers { 127 } else { velocity };
                plan.push(CaptureNote { low, high, root, velocity, velocity_range: [min, max] });
                min = max.saturating_add(1);
            }
        }
        Ok(plan)
    }

    pub fn validate(&self) -> Result<(), String> {
        self.plan().map(drop)
    }
}

struct CaptureNote {
    low: u8,
    high: u8,
    root: u8,
    velocity: u8,
    velocity_range: [u8; 2],
}

/// The stock output instrument and a clonable note source must be available.
pub fn available(s: &Session, row: usize) -> bool {
    s.plugins.index_of(crate::soundfont::LEMON_SOUNDFONT).is_some()
        && s.project.channels.get(row).is_some_and(|ch| match ch.kind {
            ChannelKind::Sampler => ch.sample_path.as_ref().is_some_and(|p| !p.is_empty()),
            ChannelKind::Plugin => s.plugins.hosted.contains_key(&row),
            _ => false,
        })
}

#[derive(Default)]
struct Signals {
    cancelled: AtomicBool,
    completed: AtomicUsize,
}

impl Signals {
    fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Relaxed) { Err("Instrument capture cancelled".into()) } else { Ok(()) }
    }
}

/// A read-only authoring task. Discarding it cancels remaining work without joining the worker.
pub struct Preparation<T> {
    worker: Option<JoinHandle<Result<T, String>>>,
    signals: Arc<Signals>,
}

impl<T: Send + 'static> Preparation<T> {
    fn start(name: &str, work: impl FnOnce(&Signals) -> Result<T, String> + Send + 'static) -> Result<Self, String> {
        let signals = Arc::new(Signals::default());
        let stop = Arc::clone(&signals);
        let worker = std::thread::Builder::new().name(name.into()).spawn(move || work(&stop)).map_err(|error| error.to_string())?;
        Ok(Self { worker: Some(worker), signals })
    }

    pub fn cancel(&self) {
        self.signals.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn ready(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// Collect a result after `ready`. A late cancellation discards even a finished result.
    pub fn finish(mut self) -> Result<Option<T>, String> {
        let result = self.worker.take().expect("owned authoring worker").join();
        if self.signals.check().is_err() {
            return Ok(None);
        }
        result.map_err(|_| "The SoundFont authoring worker stopped".to_owned())?.map(Some)
    }
}

impl<T> Drop for Preparation<T> {
    fn drop(&mut self) {
        self.signals.cancelled.store(true, Ordering::Relaxed);
    }
}

pub fn prepare_map(path: PathBuf) -> Result<Preparation<Vec<Mapping>>, String> {
    Preparation::start("read-soundfont-map", move |signals| mapped_font::read_map_in(&path, signals))
}

pub fn prepare_preview(mappings: Vec<Mapping>, key: u8, velocity: u8) -> Result<Preparation<os_engine::sample::Sample>, String> {
    Preparation::start("render-soundfont-preview", move |signals| preview_in(&mappings, key, velocity, signals))
}

/// An offline capture owned by the UI. The extra reference keeps the detached plugin's destructor on the UI thread.
pub struct Job {
    _source: Option<SharedPlugin>,
    signals: Arc<Signals>,
    total: usize,
    worker: Option<JoinHandle<Result<Bank, String>>>,
}

impl Job {
    /// Snapshot the live state and activate a detached source on the UI thread, then start its audio worker.
    pub fn start(s: &Session, row: usize, name: &str, target: &Path, settings: Settings) -> Result<Self, String> {
        let plan = settings.plan()?;
        let total = plan.len();
        let source = detached(s, row)?;
        let tempo = s.project.tempo.unwrap_or(130.0).max(1.0);
        let signature = s.project.signature().unwrap_or((4, 4));
        let audio = Arc::clone(&source);
        Self::start_job(name, target, total, Some(source), move |signals| {
            capture(&audio, settings, &plan, tempo, signature, signals)
        })
    }

    /// Stage a mapped instrument from local audio on the capture worker.
    pub fn map(name: &str, target: &Path, mappings: Vec<Mapping>) -> Result<Self, String> {
        validate_mappings(&mappings)?;
        Self::start_job(name, target, mappings.len(), None, move |signals| mapped_zones(mappings, signals))
    }

    fn start_job(
        name: &str, target: &Path, total: usize, source: Option<SharedPlugin>,
        render: impl FnOnce(&Signals) -> Result<Vec<Zone>, String> + Send + 'static,
    ) -> Result<Self, String> {
        let path = std::path::absolute(target).map_err(|e| e.to_string())?;
        if std::fs::symlink_metadata(&path).is_ok() {
            return Err("Choose a new SoundFont file name".into());
        }
        if !path.parent().is_some_and(Path::is_dir) {
            return Err(format!("Could not write {}: the folder is missing", path.display()));
        }
        let stored = path.to_str().filter(|text| text.chars().count() <= usize::from(u8::MAX)
            && text.chars().all(|c| c != '\0' && u8::try_from(c).is_ok()))
            .ok_or("Choose a SoundFont path that fits in 255 Latin-1 characters")?.to_owned();
        let signals = Arc::new(Signals::default());
        let worker = std::thread::Builder::new().name("build-instrument".into()).spawn({
            let signals = Arc::clone(&signals);
            let name = name.to_owned();
            move || {
                let zones = render(&signals)?;
                signals.check()?;
                let bytes = capture_font::encode(&name, &zones)?;
                drop(zones);
                signals.check()?;
                let font = Font::parse(&bytes)?;
                let mut state = State::default();
                state.set_path(&stored);
                state.set_preset(&font, 0);
                drop(font);
                Bank::stage(path, state.to_bytes(), &bytes, &signals)
            }
        }).map_err(|e| e.to_string())?;
        Ok(Self { _source: source, signals, total, worker: Some(worker) })
    }

    pub fn progress(&self) -> (usize, usize) {
        (self.signals.completed.load(Ordering::Relaxed), self.total)
    }

    pub fn cancel(&self) {
        self.signals.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn ready(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// Join after `ready` during the UI tick. A late cancel discards even an already staged result.
    pub fn finish(mut self) -> Result<Option<Bank>, String> {
        let worker = self.worker.take().expect("an owned capture worker");
        let result = worker.join();
        if self.signals.check().is_err() {
            return Ok(None);
        }
        result.map_err(|_| "Instrument capture stopped unexpectedly".to_string())?.map(Some)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.cancel();
            let _ = worker.join();
        }
    }
}

/// A complete bank beside its destination, unpublished until the UI accepts the result.
pub struct Bank {
    staged: PathBuf,
    target: PathBuf,
    state: Vec<u8>,
}

impl Bank {
    fn stage(target: PathBuf, state: Vec<u8>, bytes: &[u8], signals: &Signals) -> Result<Self, String> {
        signals.check()?;
        let staged = crate::replace_file::beside(&target);
        let failure = |target: &Path, error| format!("Could not write {}: {error}", target.display());
        let mut file = File::create_new(&staged).map_err(|e| failure(&target, e))?;
        let bank = Self { staged, target, state };
        let written = (|| {
            for block in bytes.chunks(64 * 1024) {
                signals.check()?;
                file.write_all(block).map_err(|e| failure(&bank.target, e))?;
            }
            file.sync_all().map_err(|e| failure(&bank.target, e))
        })();
        drop(file);
        written?;
        signals.check()?;
        Ok(bank)
    }

    /// Publish without replacing a bank that arrived during capture, then return the channel state.
    pub fn publish(mut self) -> Result<Vec<u8>, String> {
        let result = std::fs::hard_link(&self.staged, &self.target).or_else(|error| {
            if error.kind() == io::ErrorKind::Unsupported { self.copy_exclusive() } else { Err(error) }
        });
        result.map_err(|e| format!("Could not write {}: {e}", self.target.display()))?;
        #[cfg(unix)]
        if let Some(folder) = self.target.parent().and_then(|p| File::open(p).ok()) {
            let _ = folder.sync_all();
        }
        Ok(std::mem::take(&mut self.state))
    }

    fn copy_exclusive(&self) -> io::Result<()> {
        let mut staged = File::open(&self.staged)?;
        let mut output = File::create_new(&self.target)?;
        let written = io::copy(&mut staged, &mut output).and_then(|_| output.sync_all());
        drop(output);
        if written.is_err() {
            let _ = std::fs::remove_file(&self.target);
        }
        written
    }
}

impl Drop for Bank {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.staged);
    }
}

fn mapped_zones(mappings: Vec<Mapping>, signals: &Signals) -> Result<Vec<Zone>, String> {
    let mut zones = Vec::with_capacity(mappings.len());
    let mut frames = 0;
    for mapping in mappings {
        signals.check()?;
        let sample = if let Some(source) = mapping.embedded {
            let [left, right] = source.starts.map(|start| source.pcm[start..start + source.frames].iter()
                .map(|&value| f32::from(value) / f32::from(i16::MAX)).collect());
            os_engine::sample::Sample { rate: source.rate, left, right }
        } else {
            (*os_engine::sample::load_shared(&mapping.path).map_err(|e| e.to_string())?).clone()
        };
        frames += sample.frames();
        if frames > MAX_MAPPED_FRAMES {
            return Err("Shorten the audio or use fewer mapped zones".into());
        }
        if sample.frames() == 0 || sample.rate == 0 {
            return Err(format!("{} contains no audio", mapping.path.display()));
        }
        if mapping.loop_frames.is_some_and(|[_, end]| end as usize > sample.frames()) {
            return Err(format!("The loop end in {} exceeds its {} frames", mapping.path.display(), sample.frames()));
        }
        zones.push(Zone {
            low: mapping.low, high: mapping.high, root: mapping.root, rate: sample.rate,
            velocity: mapping.velocity, loop_frames: mapping.loop_frames, cycle_group: mapping.cycle_group,
            tone: mapping.tone, left: sample.left, right: sample.right,
        });
        signals.completed.fetch_add(1, Ordering::Relaxed);
    }
    Ok(zones)
}

fn detached(s: &Session, row: usize) -> Result<SharedPlugin, String> {
    if !available(s, row) {
        return Err("Select a playable instrument or loaded sampler to capture".into());
    }
    let plugins = &s.plugins;
    let (index, state) = if let Some(hosted) = plugins.hosted.get(&row) {
        let source = hosted.lock_for_state().ok_or("The source instrument is busy")?;
        let index = plugins.index_of_uid(&source.desc().uid()).ok_or("The source instrument cannot be reopened")?;
        let state = source.save_state().ok_or("The source instrument did not supply its state")?;
        (index, state)
    } else {
        let index = plugins.index_of(crate::plugins::LEMON_SAMPLER).ok_or("Lemon Sampler is unavailable")?;
        let state = crate::plugins::sampler_state(&s.settings, &s.project.channels[row]);
        (index, state)
    };
    let available = &plugins.available[index];
    let instance = available.lib.clone().create(&available.desc.id)?;
    {
        let mut plugin = instance.lock().map_err(|_| "Could not access the detached instrument")?;
        if !plugin.load_state(&state) {
            return Err("The detached instrument could not restore the source state".into());
        }
        plugin.set_offline(true);
        if !plugin.activate(RATE) {
            return Err("The detached instrument could not start at 48 kHz".into());
        }
    }
    Ok(instance)
}

fn capture(source: &SharedPlugin, settings: Settings, plan: &[CaptureNote], tempo: f64, signature: (u16, u16), signals: &Signals) -> Result<Vec<Zone>, String> {
    let _audio = os_engine::parallel::AudioScope::enter();
    let mut source = source.lock().map_err(|_| "Could not access the detached instrument")?;
    let hold = (settings.hold_ms * (RATE / 1000)) as usize;
    let total = hold + (settings.tail_ms * (RATE / 1000)) as usize;
    let latency = (source.latency() as usize).min(RATE as usize);
    let frames = total + latency;
    let beats_per_bar = f64::from(signature.0.max(1)) * 4.0 / f64::from(signature.1.max(1));
    let mut zones = Vec::with_capacity(plan.len());
    for &CaptureNote { low, high, root, velocity, velocity_range } in plan {
        signals.check()?;
        source.reset();
        let mut left = vec![0.0; frames];
        let mut right = vec![0.0; frames];
        source.note_on(0, root, f32::from(velocity) / 127.0);
        let mut start = 0;
        while start < frames {
            signals.check()?;
            let mut end = (start + BLOCK).min(frames);
            if start < hold {
                end = end.min(hold);
            } else if start == hold {
                source.note_off(0, root);
            }
            let beats = start as f64 * tempo / (f64::from(RATE) * 60.0);
            let bar = (beats / beats_per_bar).floor();
            source.transport(&TransportInfo {
                playing: true, tempo, frame: start as u64, beats, bar_start: bar * beats_per_bar, bar: bar as i32,
                numerator: signature.0, denominator: signature.1, looping: None,
            });
            Instrument::process(&mut *source, RATE, &mut left[start..end], &mut right[start..end]);
            if source.stopped().is_some() {
                return Err("The detached instrument stopped while capturing audio".into());
            }
            start = end;
        }
        for side in [&mut left, &mut right] {
            side.drain(..latency);
            for sample in side.iter_mut().filter(|sample| !sample.is_finite()) {
                *sample = 0.0;
            }
            let fade = side.len().min((RATE / 200) as usize);
            for (i, sample) in side.iter_mut().rev().take(fade).enumerate() {
                *sample *= i as f32 / fade as f32;
            }
        }
        zones.push(Zone { low, high, root, rate: RATE, loop_frames: None, velocity: velocity_range, cycle_group: 0, tone: ZoneTone::default(), left, right });
        signals.completed.fetch_add(1, Ordering::Relaxed);
    }
    if !zones.iter().any(|z| z.left.iter().chain(&z.right).any(|sample| sample.abs() > 1.0 / 32_767.0)) {
        return Err("The detached instrument produced no audio in this range".into());
    }
    Ok(zones)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lemon_soundfont::sf2::g;
    use std::path::PathBuf;

    const TWO_ZONES: Settings = Settings { low: 48, high: 71, width: 12, velocity: 100, layers: 1, hold_ms: 100, tail_ms: 50 };

    fn export(s: &Session, row: usize, name: &str, path: &Path, settings: Settings) -> Result<Vec<u8>, String> {
        Job::start(s, row, name, path, settings)?.finish()?.ok_or_else(|| "Capture cancelled".to_string())?.publish()
    }

    fn fixture(name: &str) -> (PathBuf, Session) {
        let path = std::env::temp_dir().join(format!("lemon-capture-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        let samples: Vec<f32> = (0..6000).flat_map(|frame| {
            let wave = (frame as f32 * std::f32::consts::TAU * 440.0 / RATE as f32).sin();
            [0.5 * wave, -0.2 * wave]
        }).collect();
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo(&mut wav, RATE, &samples).unwrap();
        let source = path.join("source.wav");
        std::fs::write(&source, wav).unwrap();
        let mut p = crate::projects::test_project();
        p.channels.truncate(1);
        p.channels[0].sample_path = Some(source.to_str().unwrap().into());
        (path, session(p))
    }

    fn session(project: os_model::Project) -> Session {
        let mut s = Session::new(project, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
        s.plugins = crate::plugins::Plugins::builtins();
        s.plugins.set_rate(RATE);
        s
    }

    fn frequency(frames: &[f32]) -> f32 {
        assert!(frames.iter().any(|n| n.abs() > 0.03));
        let count = frames.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        count as f32 * RATE as f32 / frames.len() as f32
    }

    #[test]
    fn mapped_round_robin_repeats_abc_after_reopen_and_exports_fixed_programs() {
        let (dir, mut s) = fixture("cycle");
        let zones: Vec<_> = [440.0, 660.0, 880.0, 220.0].into_iter().enumerate().map(|(i, hz)| {
            let path = dir.join(format!("Take {}.wav", i + 1));
            let frames: Vec<_> = (0..4096).flat_map(|frame| {
                let sample = (frame as f32 * std::f32::consts::TAU * hz / RATE as f32).sin() * 0.6;
                [sample, sample * 0.5]
            }).collect();
            os_engine::wav::write_f32_stereo(&mut File::create(&path).unwrap(), RATE, &frames).unwrap();
            let velocity = if i == 3 { [0, 127] } else { [32, 112] };
            Mapping { cycle_group: u8::from(i != 3), velocity, ..Mapping::from_sample(path, if i == 3 { 61 } else { 60 }) }
        }).collect();
        assert!(preview(&zones, 60, 113).is_err());
        let preview = preview(&zones, 60, 112).unwrap();
        let interval = RATE as usize / 4;
        for (at, hz) in [440.0, 660.0, 880.0].into_iter().enumerate() {
            assert!((frequency(&preview.left[at * interval..at * interval + 2048]) - hz).abs() < 25.0);
        }
        assert!(validate_mappings(&zones[..1]).is_err());
        let mut mismatch = zones.clone();
        mismatch[1].high += 1;
        assert!(validate_mappings(&mismatch).is_err());
        let file = dir.join("Cycle.sf2");
        let state = Job::map("Cycle", &file, zones).unwrap().finish().unwrap().unwrap().publish().unwrap();
        let font = Font::open(&file).unwrap();
        assert_eq!(font.round_robin.as_ref().unwrap().groups[0].zones, [0, 1, 2]);
        for program in 0..3 {
            assert_eq!(font.voices(program, 60, 112).iter().map(|v| v.sample).collect::<Vec<_>>(), [program * 2, program * 2 + 1]);
            assert_eq!(font.voices(program, 61, 127).iter().map(|v| v.sample).collect::<Vec<_>>(), [6, 7]);
        }
        assert_eq!(read_map(&file).unwrap().iter().map(|m| m.cycle_group).collect::<Vec<_>>(), [1, 1, 1, 0]);

        let row = crate::projects::add_plugin_channel_in(&mut s, crate::soundfont::FILE_NAME, "Cycle".into(), state);
        let project = dir.join("Cycle.lemon");
        let before = s.project.clone();
        crate::project_io::write_in(&mut s, &project, before, Vec::new(), crate::project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = crate::project_io::read(&project).unwrap();
        let mut back = session(reopened);
        crate::soundfont::sync_soundfont(&mut back);
        let mut plugin = back.plugins.hosted[&row].plugin.lock().unwrap();
        for (key, hz) in [(60, 440.0), (60, 660.0), (61, 220.0), (60, 880.0), (60, 440.0)] {
            let (mut left, mut right) = ([0.0; 2048], [0.0; 2048]);
            plugin.note_on(0, key, 112.0 / 128.0);
            Instrument::process(&mut *plugin, RATE, &mut left, &mut right);
            assert!((frequency(&left) - hz).abs() < 25.0, "key {key}: wanted {hz}, got {}", frequency(&left));
            plugin.note_off(0, key);
            Instrument::process(&mut *plugin, RATE, &mut left, &mut right);
        }
        drop(plugin);
        drop(back);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mapped_cycle_groups_advance_independently_and_keep_edited_order_in_project() {
        let (dir, mut s) = fixture("cycle-groups");
        let takes = [(440.0, 1), (330.0, 3), (660.0, 1), (550.0, 3), (880.0, 1), (220.0, 0)];
        let zones: Vec<_> = takes.into_iter().enumerate().map(|(i, (hz, cycle_group))| {
            let path = dir.join(format!("Group Take {i}.wav"));
            let frames: Vec<_> = (0..4096).flat_map(|frame| {
                let sample = (frame as f32 * std::f32::consts::TAU * hz / RATE as f32).sin() * 0.6;
                [sample, sample * 0.5]
            }).collect();
            os_engine::wav::write_f32_stereo(&mut File::create(&path).unwrap(), RATE, &frames).unwrap();
            let velocity = match cycle_group {
                1 => [1, 63],
                3 => [64, 127],
                _ => [0, 127],
            };
            Mapping { cycle_group, velocity, ..Mapping::from_sample(path, if cycle_group == 0 { 61 } else { 60 }) }
        }).collect();

        let mut overlap = zones.clone();
        overlap[1].velocity[0] = 63;
        overlap[3].velocity[0] = 63;
        assert_eq!(validate_mappings(&overlap).unwrap_err(), "Cycle groups 1 and 3 overlap in both key and velocity");
        let preview = preview(&zones, 60, 64).unwrap();
        let step = RATE as usize / 4;
        assert_eq!(preview.frames(), 2 * step);
        assert!((frequency(&preview.left[..2048]) - 330.0).abs() < 25.0);
        assert!((frequency(&preview.left[step..step + 2048]) - 550.0).abs() < 25.0);

        let bank = dir.join("Groups.sf2");
        Job::map("Groups", &bank, zones).unwrap().finish().unwrap().unwrap().publish().unwrap();
        let font = Font::open(&bank).unwrap();
        let groups = &font.round_robin.as_ref().unwrap().groups;
        assert_eq!((groups[0].id, groups[0].zones.as_slice()), (1, &[0, 2, 4][..]));
        assert_eq!((groups[1].id, groups[1].zones.as_slice()), (3, &[1, 3][..]));
        assert_eq!(font.presets.len(), 4);
        for (program, (soft, hard)) in [(0, 1), (2, 1), (4, 1), (0, 3)].into_iter().enumerate() {
            for (key, velocity, zone) in [(60, 63, soft), (60, 64, hard), (61, 100, 5)] {
                assert_eq!(font.voices(program, key, velocity).iter().map(|voice| voice.sample).collect::<Vec<_>>(), [zone * 2, zone * 2 + 1]);
            }
        }

        let mut reopened = read_map(&bank).unwrap();
        assert_eq!(reopened.iter().map(|m| m.cycle_group).collect::<Vec<_>>(), [1, 3, 1, 3, 1, 0]);
        reopened.swap(0, 4);
        let edited = dir.join("Reordered.sf2");
        let state = Job::map("Reordered", &edited, reopened).unwrap().finish().unwrap().unwrap().publish().unwrap();
        let row = crate::projects::add_plugin_channel_in(&mut s, crate::soundfont::FILE_NAME, "Reordered".into(), state);
        let project = dir.join("Groups.lemon");
        let snapshot = s.project.clone();
        crate::project_io::write_in(&mut s, &project, snapshot, Vec::new(), crate::project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = crate::project_io::read(&project).unwrap();
        let mut back = session(reopened);
        crate::soundfont::sync_soundfont(&mut back);
        let mut plugin = back.plugins.hosted[&row].plugin.lock().unwrap();
        for (key, velocity, hz) in [(60, 63u8, 880.0), (60, 64, 330.0), (60, 64, 550.0), (60, 63, 660.0),
            (61, 100, 220.0), (60, 64, 330.0), (60, 63, 440.0), (60, 63, 880.0)] {
            let (mut left, mut right) = ([0.0; 2048], [0.0; 2048]);
            plugin.note_on(0, key, f32::from(velocity) / 128.0);
            Instrument::process(&mut *plugin, RATE, &mut left, &mut right);
            let got = frequency(&left);
            assert!((got - hz).abs() < 25.0, "key {key}, velocity {velocity}: wanted {hz}, got {got}");
            plugin.note_off(0, key);
            Instrument::process(&mut *plugin, RATE, &mut left, &mut right);
        }
        drop(plugin);
        drop(back);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mapped_zone_tone_changes_audible_pitch_and_stereo_on_preview_and_reexport() {
        let (dir, _) = fixture("zone-tone");
        let zones: Vec<_> = [880.0, 660.0].into_iter().enumerate().map(|(i, hz)| {
            let path = dir.join(format!("Tone {i}.wav"));
            let frames: Vec<_> = (0..12000).flat_map(|frame| {
                let sample = (frame as f32 * std::f32::consts::TAU * hz / RATE as f32).sin() * 0.4;
                [sample, sample * 0.7]
            }).collect();
            os_engine::wav::write_f32_stereo(&mut File::create(&path).unwrap(), RATE, &frames).unwrap();
            Mapping { cycle_group: 1, velocity: [32, 127], ..Mapping::from_sample(path, 60) }
        }).collect();
        let rms = |frames: &[f32]| (frames.iter().map(|v| v * v).sum::<f32>() / frames.len() as f32).sqrt();
        let window = 768..5376;
        let original = preview(&zones, 60, 100).unwrap();
        let original_bytes = {
            let path = dir.join("Original.sf2");
            Job::map("Tone", &path, zones).unwrap().finish().unwrap().unwrap().publish().unwrap();
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        };
        let mut draft = read_map(&original_bytes.0).unwrap();
        assert_eq!(draft[0].tone, ZoneTone::default());
        draft[0].tone.attenuation_cb = 360;
        let lowered = preview(&draft, 60, 100).unwrap();
        for (after, before) in [(&lowered.left, &original.left), (&lowered.right, &original.right)] {
            let ratio = rms(&after[window.clone()]) / rms(&before[window.clone()]);
            assert!((0.15..0.32).contains(&ratio), "attenuation ratio {ratio}");
        }

        draft[0].tone.pan = 100;
        draft[0].tone.fine_cents = 90;
        let heard = preview(&draft, 60, 100).unwrap();
        let tuned = 880.0 * 2.0f32.powf(90.0 / 1200.0);
        assert!((frequency(&heard.right[window.clone()]) - tuned).abs() < 12.0);
        assert!(rms(&heard.left[window.clone()]) < 0.001);
        assert!(rms(&heard.right[window.clone()]) > 0.05);
        let second = 12_000 + window.start..12_000 + window.end;
        assert_eq!(heard.left[second.clone()], original.left[second.clone()]);
        assert_eq!(heard.right[second.clone()], original.right[second]);

        let updated = dir.join("Edited.sf2");
        Job::map("Tone", &updated, draft).unwrap().finish().unwrap().unwrap().publish().unwrap();
        let fixed = Font::open(&updated).unwrap();
        let controls = |program| fixed.voices(program, 60, 100).iter().map(|voice| {
            [voice.gens[g::ATTENUATION], voice.gens[g::PAN], voice.gens[g::FINE_TUNE]]
        }).collect::<Vec<_>>();
        assert_eq!(controls(0), [[360, 500, 90], [360, 500, 90]]);
        assert_eq!(controls(1), [[0, -500, 0], [0, 500, 0]]);
        let replay = read_map(&updated).unwrap();
        assert_eq!(replay[0].tone, ZoneTone { attenuation_cb: 360, pan: 100, fine_cents: 90 });
        let reproduced = preview(&replay, 60, 100).unwrap();
        assert_eq!(reproduced.left, heard.left);
        assert_eq!(reproduced.right, heard.right);
        assert_eq!(std::fs::read(original_bytes.0).unwrap(), original_bytes.1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelled_preparation_discards_even_a_finished_read_and_can_retry() {
        let (dir, _) = fixture("prepare-map");
        let source = dir.join("source.wav");
        let bank = dir.join("Published.sf2");
        Job::map("Published", &bank, vec![Mapping::from_sample(source.clone(), 60)])
            .unwrap().finish().unwrap().unwrap().publish().unwrap();
        let published = std::fs::read(&bank).unwrap();
        let loading = prepare_map(bank.clone()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !loading.ready() {
            assert!(std::time::Instant::now() < deadline, "SoundFont preparation timed out");
            std::thread::yield_now();
        }
        loading.cancel();
        assert!(loading.finish().unwrap().is_none());
        let mappings = prepare_map(bank.clone()).unwrap().finish().unwrap().unwrap();
        let rendering = prepare_preview(mappings.clone(), 60, 100).unwrap();
        rendering.cancel();
        assert!(rendering.finish().unwrap().is_none());
        let heard = prepare_preview(mappings, 60, 100).unwrap().finish().unwrap().unwrap();
        assert!(heard.left.iter().any(|sample| sample.abs() > 0.02));
        assert_eq!(std::fs::read(bank).unwrap(), published);
        assert!(source.is_file());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sf2_export_checks_generator_limit_without_narrowing_default_zone_maps() {
        let mut zones: Vec<_> = (0..MAX_MAPPED_ZONES).map(|i| {
            let cycle_group = if i < 32 { (i / 8 + 1) as u8 } else { 0 };
            let root = 60 + cycle_group;
            Zone {
                low: root, high: root, root, rate: RATE, cycle_group, velocity: [1, 127],
                loop_frames: Some([32, 96]), tone: ZoneTone::default(), left: vec![0.5; 128], right: vec![0.5; 128],
            }
        }).collect();
        let bank = capture_font::encode("Full bank", &zones).unwrap();
        assert_eq!(Font::parse(&bank).unwrap().presets.len(), 29);
        for zone in &mut zones {
            zone.tone.attenuation_cb = 90;
            zone.tone.fine_cents = 12;
        }
        assert!(capture_font::encode("Full bank with tone", &zones).unwrap_err().contains("too many zone generators"));
        zones.truncate(152);
        assert!(Font::parse(&capture_font::encode("Reduced bank", &zones).unwrap()).unwrap().round_robin.is_some());
    }

    #[test]
    fn detached_sampler_capture_builds_stretch_for_the_current_tempo_before_its_first_note() {
        let (dir, fixture) = fixture("offline-tempo");
        let mut project = fixture.project.clone();
        project.tempo = Some(300.0);
        project.channels[0].sound.stretch[3] = os_model::stretch_mode::AUTO as u32;
        project.channels[0].sound.set_stretch_time(1.0);
        let s = session(project);
        let bank = dir.join("At 300 BPM.sf2");
        let settings = Settings { low: 60, high: 60, hold_ms: 420, tail_ms: 0, ..TWO_ZONES };
        export(&s, 0, "At 300 BPM", &bank, settings).unwrap();
        let font = Font::open(&bank).unwrap();
        let first = &font.samples[0];
        let samples = &font.data[first.start as usize..first.end as usize];
        assert!(samples[3000..6500].iter().any(|sample| sample.abs() > 500));
        // One quarter at 300 BPM is 0.2 s. The default sampler tempo would leave audio until about 0.46 s.
        let late = samples[12000..15000].iter().map(|sample| sample.unsigned_abs()).max().unwrap();
        assert!(late < 25, "the first capture kept a stale tempo, peak {late}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mapped_user_audio_previews_velocity_zones_and_plays_from_reopened_bank() {
        let (dir, mut s) = fixture("mapping");
        let mut low = Mapping::from_sample(dir.join("source.wav"), 60);
        (low.low, low.high, low.velocity) = (57, 67, [0, 63]);
        let alternate = dir.join("alternate.wav");
        let rate = 24_000;
        let audio: Vec<_> = (0..3000).flat_map(|i| {
            let v = (std::f32::consts::TAU * i as f32 * 880.0 / rate as f32).sin() * 0.4;
            [v, -v * 0.5]
        }).collect();
        os_engine::wav::write_f32_stereo(&mut File::create(&alternate).unwrap(), rate, &audio).unwrap();
        let high = Mapping { path: alternate, velocity: [64, 127], ..low.clone() };
        let zone_map = vec![low, high];
        let crossings = |a: &[f32]| a.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        let previewed = |velocity| {
            let sample = preview(&zone_map, 60, velocity).unwrap();
            crossings(&sample.left[..2048])
        };
        let (low_preview, high_preview) = (previewed(63), previewed(64));
        assert!((high_preview as isize - 2 * low_preview as isize).abs() <= 2 && low_preview > 10);
        assert!(preview(&zone_map, 68, 64).is_err());

        let target = dir.join("Map.sf2");
        let state = Job::map("Map", &target, zone_map).unwrap().finish().unwrap().unwrap().publish().unwrap();
        let font = Font::open(&target).unwrap();
        assert_eq!(font.samples.iter().map(|sample| (sample.root, sample.rate)).collect::<Vec<_>>(),
            [(60, 48_000), (60, 48_000), (60, 24_000), (60, 24_000)]);
        assert_ne!(font.voices(0, 60, 63)[0].sample, font.voices(0, 60, 64)[0].sample);
        let row = crate::projects::add_plugin_channel_in(&mut s, crate::soundfont::FILE_NAME, "Map".into(), state);
        let path = dir.join("Mapped.lemon");
        let before = s.project.clone();
        crate::project_io::write_in(&mut s, &path, before, Vec::new(), crate::project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = crate::project_io::read(&path).unwrap();
        let mut back = session(reopened);
        crate::soundfont::sync_soundfont(&mut back);
        let mut plug = back.plugins.hosted[&row].plugin.lock().unwrap();
        for (velocity, wanted) in [(63, low_preview), (64, high_preview)] {
            plug.reset();
            plug.note_on(0, 60, f32::from(velocity as u8) / 127.0);
            let (mut l, mut r) = ([0.0; 2048], [0.0; 2048]);
            Instrument::process(&mut *plug, RATE, &mut l, &mut r);
            assert!(r.iter().any(|x| x.abs() > 0.01));
            assert!((crossings(&l) as isize - wanted as isize).abs() <= 2);
        }
        drop(plug);
        drop(back);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn authored_sustain_wraps_while_held_and_plays_the_tail_after_reopen() {
        let (dir, mut s) = fixture("sustain");
        let source = dir.join("Sustain.wav");
        let samples: Vec<_> = (0..6000).flat_map(|i| {
            let hz = if i < 1536 { 440.0 } else { 880.0 };
            let sample = (std::f32::consts::TAU * i as f32 * hz / RATE as f32).sin() * 0.4;
            [sample, -sample * 0.7]
        }).collect();
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo(&mut wav, RATE, &samples).unwrap();
        let mut smpl = [0u8; 60];
        smpl[12..16].copy_from_slice(&60u32.to_le_bytes());
        smpl[28..32].copy_from_slice(&1u32.to_le_bytes());
        smpl[44..48].copy_from_slice(&480u32.to_le_bytes());
        smpl[48..52].copy_from_slice(&1439u32.to_le_bytes());
        wav.extend_from_slice(b"smpl");
        wav.extend_from_slice(&(smpl.len() as u32).to_le_bytes());
        wav.extend(smpl);
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        std::fs::write(&source, wav).unwrap();

        let mut map = Mapping::from_sample(source.clone(), 50);
        assert_eq!((map.root, map.loop_frames), (60, Some([480, 1440])));
        map.loop_frames = Some([576, 1536]);
        let check = |sound: &[f32]| {
            let hz = |from, to| {
                let part: &[f32] = &sound[from..to];
                assert!(part.iter().any(|sample| sample.abs() > 0.04));
                part.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64 * f64::from(RATE) / (to - from) as f64
            };
            // The source is only 125 ms. At 500 ms a held voice still repeats the 440 Hz section.
            assert!((hz(24000, 26400) - 440.0).abs() < 30.0);
            // After note-off, the voice exits the loop and continues into the 880 Hz tail.
            assert!((hz(PREVIEW_HOLD + 1680, PREVIEW_HOLD + 3120) - 880.0).abs() < 45.0);
            assert!(sound[PREVIEW_HOLD + 9600..].iter().all(|x| x.abs() < 0.001));
        };
        let sound = preview(std::slice::from_ref(&map), 60, 127).unwrap();
        check(&sound.left);

        let bank = dir.join("Loop.sf2");
        let short = Mapping { loop_frames: Some([1500, 1510]), ..map.clone() };
        assert!(Job::map("Short", &bank, vec![short]).err().unwrap().contains("at least 32 frames"));
        let outside = Mapping { loop_frames: Some([576, 8000]), ..map.clone() };
        assert!(Job::map("Outside", &bank, vec![outside]).unwrap().finish().err().unwrap().contains("exceeds its 6000 frames"));
        assert!(!bank.exists());
        Job::map("Loop", &bank, vec![map]).unwrap().finish().unwrap().unwrap().publish().unwrap();
        let font = Font::open(&bank).unwrap();
        assert!(font.samples.iter().all(|s| [s.loop_start - s.start, s.loop_end - s.start] == [576, 1536]));
        assert!(font.voices(0, 60, 127).iter().all(|voice| voice.gens[g::SAMPLE_MODES] == 3));
        let original = std::fs::read(&bank).unwrap();
        std::fs::remove_file(source).unwrap();
        let mut mappings = read_map(&bank).unwrap();
        let authored = &mut mappings[0];
        assert_eq!((authored.low, authored.high, authored.root, authored.velocity, authored.loop_frames), (60, 60, 60, [0, 127], Some([576, 1536])));
        authored.high = 64;
        check(&preview(&mappings, 60, 127).unwrap().left);
        let edited = dir.join("Loop Edit.sf2");
        let state = Job::map("Loop Edit", &edited, mappings).unwrap().finish().unwrap().unwrap().publish().unwrap();
        let back_font = Font::open(&edited).unwrap();
        assert_eq!(font.data, back_font.data);
        assert_eq!(back_font.voices(0, 64, 127).len(), 2);
        assert!(back_font.voices(0, 65, 127).is_empty());
        assert_eq!(std::fs::read(&bank).unwrap(), original);
        let row = crate::projects::add_plugin_channel_in(&mut s, crate::soundfont::FILE_NAME, "Loop".into(), state);
        let project = dir.join("Loop.lemon");
        let before = s.project.clone();
        crate::project_io::write_in(&mut s, &project, before, Vec::new(), crate::project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = crate::project_io::read(&project).unwrap();
        let mut back = session(reopened);
        crate::soundfont::sync_soundfont(&mut back);
        let mut plug = back.plugins.hosted[&row].plugin.lock().unwrap();
        let mut left = vec![0.0; PREVIEW_HOLD + PREVIEW_RELEASE];
        let mut right = vec![0.0; left.len()];
        plug.note_on(0, 60, 1.0);
        let render = |plug: &mut dyn Instrument, left: &mut [f32], right: &mut [f32]| {
            for (l, r) in left.chunks_mut(512).zip(right.chunks_mut(512)) {
                plug.process(RATE, l, r);
            }
        };
        render(&mut *plug, &mut left[..PREVIEW_HOLD], &mut right[..PREVIEW_HOLD]);
        plug.note_off(0, 60);
        render(&mut *plug, &mut left[PREVIEW_HOLD..], &mut right[PREVIEW_HOLD..]);
        check(&left);
        drop(plug);
        drop(back);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn captured_layers_keep_stereo_octaves_and_velocity_after_native_save_and_reopen() {
        use std::sync::Arc;
        let (dir, mut s) = fixture("pitches");
        let sampler = crate::plugins::sampler_state(&s.settings, &s.project.channels[0]);
        let index = s.plugins.index_of(crate::plugins::LEMON_SAMPLER).unwrap();
        s.plugins.create_with(0, index, Some(&sampler)).unwrap();
        let live = s.plugins.hosted[&0].plugin.clone();
        let live_state = s.plugins.state(0).unwrap();

        let sf2 = dir.join("Captured.sf2");
        let state = export(&s, 0, "Captured", &sf2, Settings { layers: 2, ..TWO_ZONES }).unwrap();
        assert!(Arc::ptr_eq(&s.plugins.hosted[&0].plugin, &live));
        assert_eq!(s.plugins.state(0).unwrap(), live_state);
        let font = Font::open(&sf2).unwrap();
        let captured = read_map(&sf2).unwrap();
        assert_eq!(captured.iter().map(|m| (m.low, m.high, m.root, m.velocity)).collect::<Vec<_>>(),
            [(48, 59, 53, [0, 50]), (48, 59, 53, [51, 127]), (60, 71, 65, [0, 50]), (60, 71, 65, [51, 127])]);
        for (key, root) in [(48, 53), (59, 53), (60, 65), (71, 65)] {
            let quiet = font.voices(0, key, 50);
            let loud = font.voices(0, key, 51);
            for voices in [&quiet, &loud] {
                assert_eq!(voices.len(), 2);
                assert!(voices.iter().all(|voice| font.samples[voice.sample].root == root));
                assert_eq!([voices[0].gens[g::PAN], voices[1].gens[g::PAN]], [-500, 500]);
                assert!(voices[0].mods.iter().any(|m| m.src == 0x0502 && m.dest == g::ATTENUATION as u16 && m.amount == 0));
            }
            assert_ne!(quiet[0].sample, loud[0].sample, "the velocity boundary selects another capture");
        }
        assert!(font.voices(0, 47, 100).is_empty() && font.voices(0, 72, 100).is_empty());

        let row = crate::projects::add_plugin_channel_in(&mut s, crate::soundfont::FILE_NAME, "Captured".into(), state);
        let path = dir.join("Project.lemon");
        let before = s.project.clone();
        crate::project_io::write_in(&mut s, &path, before, Vec::new(), crate::project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, reopened, _) = crate::project_io::read(&path).unwrap();
        let mut back = session(reopened);
        crate::soundfont::sync_soundfont(&mut back);
        let mut synth = back.plugins.hosted[&row].plugin.lock().unwrap();
        let mut played = |key, velocity| {
            synth.reset();
            synth.note_on(0, key, f32::from(velocity) / 127.0);
            let (mut l, mut r) = (vec![0.0f32; 2048], vec![0.0f32; 2048]);
            Instrument::process(&mut *synth, RATE, &mut l, &mut r);
            let peak = |samples: &[f32]| samples.iter().fold(0.0f32, |p, n| p.max(n.abs()));
            assert!(peak(&l) > 0.001 && peak(&r) > 0.001, "key {key}, velocity {velocity}: stereo peaks {} / {}", peak(&l), peak(&r));
            assert!(peak(&l) > peak(&r) * 1.5, "the stereo balance survives");
            let crossings = l.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
            (crossings, peak(&l))
        };
        let (low, loud) = played(53, 100u8);
        let (high, _) = played(65, 100u8);
        assert!((high as isize - 2 * low as isize).abs() <= 2, "low {low}, high {high}");
        let (_, quiet) = played(53, 50u8);
        let (_, same_layer) = played(53, 25u8);
        assert!(loud > quiet * 1.35, "captured dynamics: {quiet} vs {loud}");
        assert!((quiet - same_layer).abs() < quiet * 0.04, "the player applies the captured level: {quiet} vs {same_layer}");
        drop(synth);
        drop(back);
        drop(live);
        drop(s);
        crate::plugins::sweep_retired();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failures_leave_the_source_and_destination_usable_for_retry() {
        let (dir, s) = fixture("retry");
        let target = dir.join("missing-dir").join("Blocked.sf2");
        let before = s.project.clone();
        let write_error = export(&s, 0, "Blocked", &target, TWO_ZONES).unwrap_err();
        assert!(write_error.starts_with("Could not write"), "{write_error}");
        assert_eq!(s.project, before);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no partial bank or scratch file");
        let retry = dir.join("Retry.sf2");
        export(&s, 0, "Retry", &retry, TWO_ZONES).unwrap();
        let bytes = std::fs::read(&retry).unwrap();
        assert!(export(&s, 0, "Retry", &retry, TWO_ZONES).unwrap_err().contains("new SoundFont"));
        assert_eq!(std::fs::read(&retry).unwrap(), bytes);

        let mut missing = before;
        missing.channels[0].sample_path = Some(dir.join("missing.wav").to_str().unwrap().into());
        let s = session(missing);
        let absent = dir.join("No audio.sf2");
        let capture_error = export(&s, 0, "No audio", &absent, TWO_ZONES).unwrap_err();
        assert!(capture_error.contains("no audio"), "{capture_error}");
        assert!(!absent.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn capture_cancels_even_after_staging_and_protects_a_concurrent_destination() {
        let (dir, s) = fixture("cancel");
        let ready = |job: &Job| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !job.ready() {
                assert!(std::time::Instant::now() < until, "capture worker did not finish");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };

        let early = dir.join("Early.sf2");
        let worker = Job::start(&s, 0, "Early", &early, TWO_ZONES).unwrap();
        worker.cancel();
        ready(&worker);
        assert!(worker.finish().unwrap().is_none());
        assert!(!early.exists());

        let late = dir.join("Late.sf2");
        let worker = Job::start(&s, 0, "Late", &late, TWO_ZONES).unwrap();
        ready(&worker);
        assert_eq!(worker.progress(), (2, 2));
        assert!(!late.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "the complete bank was staged beside its destination");
        worker.cancel();
        assert!(worker.finish().unwrap().is_none());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "both cancelled captures left only the source");

        let collision = dir.join("Collision.sf2");
        let worker = Job::start(&s, 0, "Collision", &collision, TWO_ZONES).unwrap();
        std::fs::write(&collision, b"concurrent writer").unwrap();
        assert!(worker.finish().unwrap().unwrap().publish().is_err());
        assert_eq!(std::fs::read(&collision).unwrap(), b"concurrent writer");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
