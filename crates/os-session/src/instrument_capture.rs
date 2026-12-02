// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Captures rooted key and velocity zones to a standalone SoundFont. The detached source plays dry.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};
use std::thread::JoinHandle;

use lemon_soundfont::{sf2::Font, state::State};
use os_engine::{Instrument, TransportInfo};
use os_host::SharedPlugin;
use os_model::ChannelKind;

use crate::{capture_font::{self, Zone}, session::Session};

const RATE: u32 = 48_000;
const BLOCK: usize = 512;
const MAX_ZONES: usize = 24;
const MAX_LAYERS: u8 = 8;
const MAX_CAPTURE_MS: u32 = MAX_ZONES as u32 * 8000;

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

/// An offline capture owned by the UI. The extra reference keeps the detached plugin's destructor on the UI thread.
pub struct Job {
    _source: SharedPlugin,
    signals: Arc<Signals>,
    total: usize,
    worker: Option<JoinHandle<Result<Bank, String>>>,
}

impl Job {
    /// Snapshot the live state and activate a detached source on the UI thread, then start its audio worker.
    pub fn start(s: &Session, row: usize, name: &str, target: &Path, settings: Settings) -> Result<Self, String> {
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
        let plan = settings.plan()?;
        let total = plan.len();
        let source = detached(s, row)?;
        let tempo = s.project.tempo.unwrap_or(130.0).max(1.0);
        let signature = s.project.signature().unwrap_or((4, 4));
        let signals = Arc::new(Signals::default());
        let worker = std::thread::Builder::new().name("capture-instrument".into()).spawn({
            let audio = Arc::clone(&source);
            let signals = Arc::clone(&signals);
            let name = name.to_owned();
            move || {
                let zones = capture(&audio, settings, &plan, tempo, signature, &signals)?;
                signals.check()?;
                let bytes = capture_font::encode(&name, RATE, &zones);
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
        zones.push(Zone { low, high, root, velocity: velocity_range, left, right });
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
