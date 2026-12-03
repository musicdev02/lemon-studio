// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 Samrat Dutta
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Audio input capture (One-click audio recording): the audio device's inputs into a WAV file.
//!
//! An ASIO driver's inputs come in its own callback, with its outputs (`device::asio`); any other device's inputs come
//! from a system input stream opened while recording (`InputStream`). Either way the callback pushes stereo frames into
//! one lock-free ring (`capture`), only while a recording is on, and a writer thread (`Recorder`) drains it to disk. At
//! the end the writer turns what it wrote into a WAV, leaving out the frames before the take's start (`Recorder::finish`).
// spec: ui/one-click-recording.md

use std::cell::UnsafeCell;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

mod timing;
pub(crate) use timing::{TakeTick, TakeTiming, TICK_RING};

/// One producer, one consumer ring: the device's callback pushes, the writer thread pops; neither locks.
pub struct Ring<T = f32> {
    buf: Box<[UnsafeCell<T>]>,
    /// Items written and read so far (the slot is the count modulo the length).
    head: AtomicUsize,
    tail: AtomicUsize,
}

// Safety: a slot is written only by the producer before `head` moves past it, and read only by the consumer before
// `tail` moves past it; the counts are published with release / acquire.
unsafe impl<T: Copy + Send> Sync for Ring<T> {}

impl<T: Copy + Default> Ring<T> {
    pub(crate) fn new(len: usize) -> Self {
        Self { buf: (0..len.max(1)).map(|_| UnsafeCell::new(T::default())).collect(), head: AtomicUsize::new(0), tail: AtomicUsize::new(0) }
    }

    /// The total items accepted by the ring, including those already read. Producer only.
    pub(crate) fn written(&self) -> usize {
        self.head.load(Ordering::Relaxed)
    }

    /// The total items drained. Consumer only.
    pub(crate) fn consumed(&self) -> usize {
        self.tail.load(Ordering::Relaxed)
    }

    /// Pushes `n` items, the `k`-th being `at(k)`, as far as there is room; returns how many went in. Producer only.
    pub(crate) fn push_with(&self, n: usize, mut at: impl FnMut(usize) -> T) -> usize {
        let head = self.head.load(Ordering::Relaxed);
        let free = self.buf.len() - (head - self.tail.load(Ordering::Acquire));
        let n = n.min(free);
        for k in 0..n {
            // Safety: the slot is free (the consumer has read past it) and only this producer writes.
            unsafe { *self.buf[(head + k) % self.buf.len()].get() = at(k) };
        }
        self.head.store(head + n, Ordering::Release);
        n
    }

    /// Reads the next item when it is ready. Consumer only.
    pub(crate) fn pop_if(&self, ready: impl FnOnce(T) -> bool) -> Option<T> {
        let tail = self.tail.load(Ordering::Relaxed);
        if tail == self.head.load(Ordering::Acquire) {
            return None;
        }
        // Safety: the producer published this slot and cannot reuse it before the tail moves.
        let item = unsafe { *self.buf[tail % self.buf.len()].get() };
        if !ready(item) {
            return None;
        }
        self.tail.store(tail + 1, Ordering::Release);
        Some(item)
    }

    /// Appends every item waiting to `out`. Consumer only.
    pub(crate) fn pop_into(&self, out: &mut Vec<T>) {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        // Safety: slots between tail and head were written and published by the producer.
        out.extend((tail..head).map(|i| unsafe { *self.buf[i % self.buf.len()].get() }));
        self.tail.store(head, Ordering::Release);
    }

    /// Empties it. Consumer only.
    pub(crate) fn clear(&self) {
        self.tail.store(self.head.load(Ordering::Acquire), Ordering::Release);
    }
}

/// Gaps in a single PCM stream. The producer publishes each marker before its following samples.
pub(crate) struct CaptureLoss {
    gaps: Ring<CaptureGap>,
    pending: AtomicU64,
    count: AtomicU64,
}

impl CaptureLoss {
    pub(crate) fn new() -> Self {
        Self { gaps: Ring::new(1024), pending: AtomicU64::new(0), count: AtomicU64::new(0) }
    }

    fn clear(&self) {
        self.gaps.clear();
        self.pending.store(0, Ordering::Relaxed);
        self.count.store(0, Ordering::Relaxed);
    }

    pub(crate) fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    pub(crate) fn record(&self, frames: u64) {
        self.count.fetch_add(frames, Ordering::Relaxed);
        self.pending.fetch_add(frames, Ordering::Relaxed);
    }

    pub(crate) fn before_audio(&self, accepted: u64) -> bool {
        let pending = self.pending.load(Ordering::Relaxed);
        if pending == 0 {
            return true;
        }
        // If the ring cannot publish the marker yet, the producer extends the outstanding gap.
        if self.gaps.push_with(1, |_| CaptureGap { before: accepted, frames: pending }) == 0 {
            return false;
        }
        self.pending.store(0, Ordering::Relaxed);
        true
    }

    pub(crate) fn drain(&self, accepted: u64, gaps: &mut Vec<CaptureGap>, finished: bool) {
        while let Some(gap) = self.gaps.pop_if(|gap| gap.before <= accepted) {
            gaps.push(gap);
        }
        if finished {
            let pending = self.pending.swap(0, Ordering::Relaxed);
            if pending != 0 {
                gaps.push(CaptureGap { before: accepted, frames: pending });
            }
        }
    }
}

/// The capture the device's callbacks feed: whether a recording is on, which inputs it takes, and what came in.
pub struct Capture {
    ring: Ring,
    /// Accepted sample counter at the beginning of the current generation.
    origin: AtomicUsize,
    loss: CaptureLoss,
    /// Serializes consumer-side operations (`drain` and `start`'s `clear`) so `start` never mutates `tail` while a
    /// `Recorder` thread is inside `pop_into`. Never taken on the audio callback (`push`).
    consumer: Mutex<()>,
    on: AtomicBool,
    writing: AtomicBool,
    generation: AtomicU64,
    /// The first input (0-based) and whether its next one makes a stereo pair (`set_source`).
    first: AtomicU32,
    stereo: AtomicBool,
    /// Stereo frames that came in since `start` (the ones the ring had no room for included), and those lost.
    frames: AtomicU64,
}

/// About 20 s of stereo at 48 kHz: the writer drains it every few milliseconds.
const RING: usize = 1 << 21;

/// The one capture.
pub fn capture() -> &'static Capture {
    static C: OnceLock<Capture> = OnceLock::new();
    C.get_or_init(|| Capture::new(RING))
}

impl Capture {
    fn new(capacity: usize) -> Self {
        Self {
            ring: Ring::new(capacity),
            origin: AtomicUsize::new(0),
            loss: CaptureLoss::new(),
            consumer: Mutex::new(()),
            on: AtomicBool::new(false),
            writing: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            first: AtomicU32::new(0),
            stereo: AtomicBool::new(true),
            frames: AtomicU64::new(0),
        }
    }

    /// Starts taking inputs `first` (and `first + 1` when `stereo`) from the next block.
    pub fn start(&self, first: u16, stereo: bool) {
        self.stop();
        let _consumer = self.consumer.lock().unwrap_or_else(|e| e.into_inner());
        self.wait_for_writer();
        self.ring.clear();
        self.origin.store(self.ring.written(), Ordering::Relaxed);
        self.loss.clear();
        self.first.store(u32::from(first), Ordering::Relaxed);
        self.stereo.store(stereo, Ordering::Relaxed);
        self.frames.store(0, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.on.store(true, Ordering::Release);
    }

    pub fn stop(&self) {
        self.on.store(false, Ordering::SeqCst);
    }

    pub fn on(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    /// The inputs to take: the first, and whether it is a pair.
    pub fn source(&self) -> (usize, bool) {
        (self.first.load(Ordering::Relaxed) as usize, self.stereo.load(Ordering::Relaxed))
    }

    /// Stereo frames that came in since `start`.
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Acquire)
    }

    pub fn dropped(&self) -> u64 {
        self.loss.count()
    }

    /// A callback's block of `frames` frames: `at(channel, frame)` is an input's sample. Pushes the chosen inputs as
    /// stereo (one input on both sides). The audio callback calls it; it neither locks nor allocates.
    pub fn push(&self, frames: usize, at: impl Fn(usize, usize) -> f32) {
        let generation = self.generation.load(Ordering::SeqCst);
        if !self.on() || self.writing.compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed).is_err() {
            return;
        }
        if self.on.load(Ordering::SeqCst) && self.generation.load(Ordering::SeqCst) == generation {
            let (first, stereo) = self.source();
            let second = if stereo { first + 1 } else { first };
            let accepted = (self.ring.written() - self.origin.load(Ordering::Relaxed)) / 2;
            let went = if self.loss.before_audio(accepted as u64) {
                self.ring.push_with(2 * frames, |k| at(if k % 2 == 0 { first } else { second }, k / 2))
            } else {
                0
            };
            if went < 2 * frames {
                self.loss.record(((2 * frames - went) / 2) as u64);
            }
            self.frames.fetch_add(frames as u64, Ordering::AcqRel);
        }
        self.writing.store(false, Ordering::SeqCst);
    }

    fn drain(&self, generation: u64, out: &mut Vec<f32>, gaps: &mut Vec<CaptureGap>, last: bool) {
        let _consumer = self.consumer.lock().unwrap_or_else(|e| e.into_inner());
        if self.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        let stopped = !self.on.load(Ordering::SeqCst);
        if stopped {
            self.wait_for_writer();
        }
        self.ring.pop_into(out);
        let accepted = (self.ring.consumed() - self.origin.load(Ordering::Relaxed)) / 2;
        self.loss.drain(accepted as u64, gaps, stopped && last);
    }

    /// Close the input and hand its unread frames to its own writer before a new take can use the ring.
    pub(crate) fn finish(&self) -> InputTail {
        self.stop();
        let mut tail = InputTail::default();
        self.drain(self.generation.load(Ordering::SeqCst), &mut tail.samples, &mut tail.gaps, true);
        tail
    }

    fn wait_for_writer(&self) {
        while self.writing.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
    }
}

/// An input to record from: a device (the ASIO driver, or a system input device) and its first channel, alone or as a
/// pair with the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub device: String,
    pub asio: bool,
    pub first: u16,
    pub stereo: bool,
}

impl Input {
    /// "In 1 - In 2", "In 3" (spec §2 The button and the menu).
    pub fn label(&self) -> String {
        let n = self.first + 1;
        if self.stereo { format!("In {n} - In {}", n + 1) } else { format!("In {n}") }
    }

    /// As kept in `settings.txt` (`rec_input`).
    pub fn key(&self) -> String {
        format!("{}|{}|{}|{}", if self.asio { "asio" } else { "system" }, self.first, if self.stereo { "stereo" } else { "mono" }, self.device)
    }

    pub fn parse(key: &str) -> Option<Input> {
        let mut it = key.splitn(4, '|');
        let asio = it.next()? == "asio";
        let first = it.next()?.parse().ok()?;
        let stereo = it.next()? == "stereo";
        Some(Input { device: it.next()?.to_string(), asio, first, stereo })
    }

    /// The inputs of a device with `channels` inputs: its pairs, then each channel.
    pub fn of(device: &str, asio: bool, channels: u16) -> Vec<Input> {
        let d = |first, stereo| Input { device: device.to_string(), asio, first, stereo };
        let pairs = (0..channels / 2).map(|p| d(2 * p, true));
        pairs.chain((0..channels).map(|c| d(c, false))).collect()
    }
}

/// The input picked last (`rec_input`).
pub fn last_input(st: &crate::settings_file::SettingsStore) -> Option<Input> {
    st.get("rec_input").as_deref().and_then(Input::parse)
}

pub fn set_last_input(st: &crate::settings_file::SettingsStore, i: &Input) {
    st.write("rec_input", &i.key());
}

/// The devices to record from, with their input count: the ASIO driver when the output is one (its inputs once it has
/// opened; until then two are assumed and checked at the start), else the system's input devices.
pub fn devices() -> Vec<(String, bool, u16)> {
    let cfg = crate::audio_cfg::AudioCfg::current();
    if let Some(name) = cfg.asio_driver() {
        let opened = crate::device::last().filter(|d| d.host == crate::device::ASIO && d.name == name).map(|d| d.inputs);
        return vec![(name.to_string(), true, opened.unwrap_or(2))];
    }
    #[cfg(feature = "device")]
    return system_inputs();
    #[cfg(not(feature = "device"))]
    Vec::new()
}

/// The system's input devices and their channels (on Linux the sound server's, or ALSA's in exclusive mode, as the
/// output): the one Settings > Audio records from (else the system's default) first, asked for on its own so that it
/// is there even when the list leaves it out, then the others. A device that reports no format is listed with none.
#[cfg(feature = "device")]
fn system_inputs() -> Vec<(String, bool, u16)> {
    use cpal::traits::HostTrait;
    use crate::device::system_input::input_config;
    let cfg = crate::audio_cfg::AudioCfg::current();
    let channels = |d: &cpal::Device| input_config(d).inspect_err(|e| eprintln!("audio input {e}")).map_or(0, |c| c.channels());
    let mut v: Vec<(String, bool, u16)> =
        crate::audio_cfg::input_device(&cfg).map(|d| (crate::audio_cfg::device_name(&d), false, channels(&d))).into_iter().collect();
    let host = crate::audio_cfg::host(&cfg);
    for d in host.input_devices().into_iter().flatten().filter(crate::audio_cfg::recordable) {
        let name = crate::audio_cfg::device_name(&d);
        if !v.iter().any(|(n, ..)| *n == name) {
            v.push((name, false, channels(&d)));
        }
    }
    v
}

/// A system input device's stream, recording while it is held.
pub struct InputStream {
    /// Taken when dropped: an ALSA device is let go of before the sound server is given it back.
    #[cfg(feature = "device")]
    stream: Option<cpal::Stream>,
    alsa: bool,
    pub rate: u32,
}

impl Drop for InputStream {
    fn drop(&mut self) {
        #[cfg(feature = "device")]
        drop(self.stream.take());
        if self.alsa {
            crate::device::heal_sound_server();
        }
    }
}

/// Audio input is not in this build: opening a device fails.
#[cfg(not(feature = "device"))]
pub fn open_input(name: &str) -> Result<InputStream, String> {
    Err(format!("{name}: audio input is not in this build"))
}

/// Opens system input device `name` in shared mode at its own rate, pushing into `capture`.
#[cfg(feature = "device")]
pub fn open_input(name: &str) -> Result<InputStream, String> {
    use cpal::traits::StreamTrait;
    use cpal::SampleFormat;
    let host = crate::audio_cfg::host(&crate::audio_cfg::AudioCfg::current());
    let device = crate::audio_cfg::find_input(&host, name).ok_or_else(|| format!("{name} is not there"))?;
    let supported = crate::device::system_input::input_config(&device)?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, &config),
        SampleFormat::F64 => build::<f64>(&device, &config),
        SampleFormat::I16 => build::<i16>(&device, &config),
        SampleFormat::I24 => build::<cpal::I24>(&device, &config),
        SampleFormat::I32 => build::<i32>(&device, &config),
        SampleFormat::U16 => build::<u16>(&device, &config),
        other => Err(format!("unsupported input sample format {other:?}")),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    let alsa = host.id().name() == "ALSA";
    Ok(InputStream { stream: Some(stream), alsa, rate: config.sample_rate })
}

#[cfg(feature = "device")]
fn build<T>(device: &cpal::Device, config: &cpal::StreamConfig) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    use cpal::traits::DeviceTrait;
    let channels = usize::from(config.channels).max(1);
    device
        .build_input_stream::<T, _, _>(
            config.clone(),
            move |data: &[T], _| {
                // An input past the device's channels is its last one.
                capture().push(data.len() / channels, |c, f| data[f * channels + c.min(channels - 1)].to_sample::<f32>());
            },
            |e| eprintln!("audio input stream: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}

/// The take's file name: "<project>_<YYYY-MM-DD HH-MM-SS>_REC.wav" (spec §2 The take).
pub fn file_name(project: &str, now: chrono::NaiveDateTime) -> String {
    recording_name(project, now, "REC")
}

/// Keep the timestamp and room for a recognizable label when both names are long.
pub(crate) fn recording_name(project: &str, now: chrono::NaiveDateTime, label: &str) -> String {
    use crate::pattern_render::{FILE_NAME_BYTES, filename_prefix};
    let time = now.format("%Y-%m-%d %H-%M-%S").to_string();
    let budget = FILE_NAME_BYTES.saturating_sub(time.len() + 2 + ".wav".len());
    let project = if project.len().saturating_add(label.len()) > budget {
        filename_prefix(project, budget - label.len().min(budget / 2))
    } else {
        project
    };
    let label = filename_prefix(label, budget - project.len());
    format!("{project}_{time}_{label}.wav")
}

/// The recording state at an arranger tick. A Start marker also identifies its section across loop passes.
#[derive(Default)]
pub(crate) struct PunchRanges(Vec<(u64, Option<u32>)>);

impl PunchRanges {
    pub fn of(project: &os_model::Project) -> Self {
        use os_model::TimeMarker;
        let mut marks: Vec<_> = project.arrangement().into_iter().flat_map(|a| &a.markers).filter_map(|marker| {
            let region = match marker.kind {
                TimeMarker::PUNCH_IN => Some(marker.position),
                TimeMarker::PUNCH_OUT => None,
                _ => return None,
            };
            Some((u64::from(marker.position), region))
        }).collect();
        marks.sort_by_key(|mark| mark.0);
        let mut recording = true;
        marks.retain(|&(_, region)| {
            let next = region.is_some();
            let changed = recording != next;
            recording = next;
            changed
        });
        Self(marks)
    }

    pub fn at(&self, tick: u64) -> Option<u32> {
        let next = self.0.partition_point(|&(at, _)| at <= tick);
        if next == 0 { Some(0) } else { self.0[next - 1].1 }
    }

    /// The first tick, a change of punch state, or a discontinuity in a recorded section starts a new file.
    pub fn starts_take(&self, previous: Option<u64>, tick: u64, region: Option<u32>, looping: bool) -> bool {
        previous.is_none_or(|last| self.at(last) != region
            || region.is_some() && (tick > last.saturating_add(1) || (looping && tick <= last)))
    }
}

/// A change of recording state at an offset in the captured stream.
#[derive(Clone, Copy)]
pub(crate) struct TakeStart {
    pub frame: u64,
    pub tick: Option<u64>,
    /// Exclusive song or pattern tick of the previous pass when the audio clock reached this boundary.
    pub previous_end: Option<u64>,
    /// None skips the audio until the next boundary. Active sections are grouped separately.
    pub region: Option<u32>,
}

impl Default for TakeStart {
    fn default() -> Self {
        Self { frame: 0, tick: None, previous_end: None, region: Some(0) }
    }
}

/// Missing PCM before an accepted frame number in one recorder's stream.
#[derive(Clone, Copy, Default)]
pub(crate) struct CaptureGap {
    pub before: u64,
    pub frames: u64,
}

pub(crate) struct RecordedTake {
    pub path: PathBuf,
    pub frames: u64,
    pub lost_frames: u64,
    pub tick: Option<u64>,
    pub region: u32,
    pub timeline_ticks: Option<u32>,
}

#[derive(Default)]
pub(crate) struct InputTail {
    samples: Vec<f32>,
    gaps: Vec<CaptureGap>,
}

#[derive(Default)]
struct InputEnd {
    tail: InputTail,
    starts: Vec<TakeStart>,
    timeline_end: Option<u64>,
}

/// The writer drains the capture into a raw file, then makes a WAV for each pass.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    /// The first frame of the take (frames before it are left out), set before `finish`.
    head: Arc<AtomicI64>,
    /// The WAV's rate, set before `finish` when it was not known at the start (an ASIO driver's).
    rate: Arc<AtomicU32>,
    /// Passes timed from the output clock when the input has its own callback.
    input_end: Arc<Mutex<InputEnd>>,
    thread: Option<std::thread::JoinHandle<Result<Vec<RecordedTake>, String>>>,
}

impl Recorder {
    /// Starts writing what the capture takes in into `file` (a WAV at `rate` once finished).
    pub fn start(file: PathBuf, rate: u32) -> Result<Recorder, String> {
        Self::start_input(file, rate, 1, None)
    }

    pub(crate) fn start_input(file: PathBuf, rate: u32, ppq: u16, timing: Option<Arc<Ring<TakeTick>>>) -> Result<Recorder, String> {
        let generation = capture().generation.load(Ordering::SeqCst);
        Recorder::start_from(file, rate, ppq, move |out, _, points, gaps, last| {
            capture().drain(generation, out, gaps, last);
            if let Some(timing) = &timing {
                timing.pop_into(points);
            }
            None
        })
    }

    /// The drain appends stereo samples and take boundaries. On the final drain it can also report
    /// the exclusive timeline tick through which it recorded.
    pub(crate) fn start_from(
        file: PathBuf,
        rate: u32,
        ppq: u16,
        mut drain: impl FnMut(&mut Vec<f32>, &mut Vec<TakeStart>, &mut Vec<TakeTick>, &mut Vec<CaptureGap>, bool) -> Option<u64> + Send + 'static,
    ) -> Result<Recorder, String> {
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let part = file.with_extension("part");
        let (part, raw) = create_unique(
            |collision| suffixed(&part, &format!("{collision}.wav")),
            |path| File::options().write(true).create_new(true).open(path),
        ).map_err(|e| format!("{}: {e}", file.display()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let head = Arc::new(AtomicI64::new(0));
        let rate = Arc::new(AtomicU32::new(rate));
        let input_end = Arc::new(Mutex::new(InputEnd::default()));
        let (s, h, r) = (stop.clone(), head.clone(), rate.clone());
        let input = input_end.clone();
        let raw_path = part.clone();
        let thread = std::thread::Builder::new()
            .name("audio recorder".into())
            .spawn(move || {
                let mut w = BufWriter::new(raw);
                let mut buf = Vec::with_capacity(1 << 16);
                let mut starts = Vec::new();
                let mut points = Vec::new();
                let mut gaps = Vec::new();
                let mut samples = 0u64;
                let mut missing_frames = 0u64;
                let mut losses: Vec<std::ops::Range<u64>> = Vec::new();
                let timeline_end = loop {
                    let last = s.load(Ordering::Acquire);
                    buf.clear();
                    gaps.clear();
                    let mut until = drain(&mut buf, &mut starts, &mut points, &mut gaps, last);
                    if last {
                        let mut end = input.lock().unwrap_or_else(|e| e.into_inner());
                        buf.append(&mut end.tail.samples);
                        gaps.append(&mut end.tail.gaps);
                        if !end.starts.is_empty() {
                            starts = std::mem::take(&mut end.starts);
                        }
                        until = end.timeline_end.or(until);
                    }
                    write_capture(&mut w, &buf, samples / 2, &gaps)
                        .map_err(|e| format!("{}: {e}", raw_path.display()))?;
                    samples += buf.len() as u64;
                    for gap in &gaps {
                        let start = gap.before + missing_frames;
                        let end = start + gap.frames;
                        if let Some(last) = losses.last_mut().filter(|last| last.end == start) {
                            last.end = end;
                        } else {
                            losses.push(start..end);
                        }
                        missing_frames += gap.frames;
                    }
                    if last {
                        break until;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                };
                let raw = w.into_inner().map_err(|e| format!("{}: {e}", raw_path.display()))?;
                let frames = samples / 2 + missing_frames;
                if missing_frames != 0 {
                    // Seeking over a gap leaves it zero-filled, including a gap just before Stop.
                    raw.set_len(frames * 8).map_err(|e| format!("{}: {e}", raw_path.display()))?;
                }
                raw.sync_all().map_err(|e| format!("{}: {e}", raw_path.display()))?;
                drop(raw);
                crate::replace_file::sync_parent(&raw_path);
                let timing = CaptureTiming { ppq, points: &points, losses: &losses };
                let takes = finish_takes(&raw_path, &file, r.load(Ordering::Acquire), h.load(Ordering::Acquire), frames, &starts, timeline_end, timing)
                    .map_err(|e| format!("{}: {e}. Captured audio remains in {}", file.display(), raw_path.display()))?;
                let _ = std::fs::remove_file(raw_path);
                Ok(takes)
            })
            .map_err(|e| {
                let _ = std::fs::remove_file(part);
                e.to_string()
            })?;
        Ok(Recorder { stop, head, rate, input_end, thread: Some(thread) })
    }

    /// The take starts at frame `head` of what came in (negative: that much silence first).
    pub fn set_head(&self, head: i64) {
        self.head.store(head, Ordering::Release);
    }

    pub fn set_rate(&self, rate: u32) {
        self.rate.store(rate, Ordering::Release);
    }

    pub(crate) fn set_input_end(&self, tail: InputTail, starts: Vec<TakeStart>, timeline_end: Option<u64>) {
        *self.input_end.lock().unwrap_or_else(|e| e.into_inner()) = InputEnd { tail, starts, timeline_end };
    }

    /// Stops taking in; the WAV is made on the writer thread (`done`, then `join`).
    pub fn finish(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub fn done(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// The WAV and its frames.
    pub fn join(mut self) -> Result<(PathBuf, u64), String> {
        let take = self.take_results()?.into_iter().next().ok_or("nothing was recorded")?;
        Ok((take.path, take.frames))
    }

    pub(crate) fn join_takes(mut self) -> Result<Vec<RecordedTake>, String> {
        self.take_results()
    }

    fn take_results(&mut self) -> Result<Vec<RecordedTake>, String> {
        self.thread.take().ok_or("already joined")?.join().map_err(|_| "the recorder stopped".to_string())?
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Try the available names until the caller's exclusive creation succeeds.
fn create_unique<T>(
    candidate: impl Fn(&str) -> PathBuf,
    mut create: impl FnMut(&Path) -> io::Result<T>,
) -> io::Result<(PathBuf, T)> {
    for n in 1.. {
        let collision = if n == 1 { String::new() } else { format!(" ({n})") };
        let candidate = candidate(&collision);
        if candidate.symlink_metadata().is_ok() {
            continue;
        }
        match create(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

pub(crate) fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    use crate::pattern_render::{FILE_NAME_BYTES, filename_prefix};
    let stem = path.file_stem().unwrap_or_default();
    let extension = path.extension();
    let reserved = suffix.len() + extension.map_or(0, |ext| ext.len() + 1);
    let mut name = stem.to_str().map_or_else(
        || stem.to_os_string(),
        |text| filename_prefix(text, FILE_NAME_BYTES.saturating_sub(reserved)).into(),
    );
    name.push(suffix);
    if let Some(extension) = extension {
        name.push(".");
        name.push(extension);
    }
    path.with_file_name(name)
}

fn write_capture(w: &mut BufWriter<File>, pcm: &[f32], first: u64, gaps: &[CaptureGap]) -> io::Result<()> {
    let mut offset = 0;
    for gap in gaps {
        let end = (gap.before.saturating_sub(first).min((pcm.len() / 2) as u64) as usize * 2).max(offset);
        for sample in &pcm[offset..end] {
            w.write_all(&sample.to_le_bytes())?;
        }
        w.seek(SeekFrom::Current((gap.frames * 8) as i64))?;
        offset = end;
    }
    for sample in &pcm[offset..] {
        w.write_all(&sample.to_le_bytes())?;
    }
    Ok(())
}

#[derive(Default)]
struct CaptureTiming<'a> {
    ppq: u16,
    points: &'a [TakeTick],
    losses: &'a [std::ops::Range<u64>],
}

impl CaptureTiming<'_> {
    fn lost_frames(&self, from: i64, to: i64) -> u64 {
        let (from, to) = (from.max(0) as u64, to.max(0) as u64);
        let first = self.losses.partition_point(|gap| gap.end <= from);
        self.losses[first..].iter().take_while(|gap| gap.start < to)
            .map(|gap| gap.end.min(to).saturating_sub(gap.start.max(from))).sum()
    }
}

fn finish_takes(
    part: &Path, name: &Path, rate: u32, head: i64, frames: u64, starts: &[TakeStart], timeline_end: Option<u64>, timing: CaptureTiming<'_>,
) -> io::Result<Vec<RecordedTake>> {
    let initial = [TakeStart::default()];
    let starts = if starts.is_empty() { &initial } else { starts };
    let frames = frames as i64;
    let mut raw = File::open(part)?;
    let mut takes = Vec::new();
    for (i, start) in starts.iter().enumerate() {
        let Some(region) = start.region else { continue };
        // Align both ends of each pass with the input latency. The final one only has samples up to Stop.
        let from = (start.frame as i64).saturating_add(head).min(frames);
        let next = starts.get(i + 1);
        let boundary = next.map_or(frames, |next| (next.frame as i64).saturating_add(head));
        let to = boundary.min(frames);
        let n = to.saturating_sub(from).max(0) as u64;
        let end = match next {
            Some(next) if to == boundary => next.previous_end,
            Some(_) => None,
            None => timeline_end,
        };
        let timeline_ticks = end.and_then(|end| {
            let ticks = end.checked_sub(start.tick?)?;
            u32::try_from(ticks).ok().filter(|&ticks| ticks > 0)
        });
        if n == 0 && starts.len() > 1 {
            continue;
        }
        let number = takes.len() + 1;
        let take = if number == 1 { String::new() } else { format!(" - Take {number}") };
        let clock = start.tick.zip(timeline_ticks).and_then(|(tick, len)| TakeTiming::of(rate, timing.ppq, start.frame, tick, len, n, timing.points));
        let (path, ()) = create_unique(
            |collision| suffixed(name, &format!("{take}{collision}")),
            |path| crate::replace_file::write_new(path, |out| write_take(&mut raw, BufWriter::new(out), rate, from, to.max(from), clock.as_ref())),
        )?;
        let lost_frames = timing.lost_frames(from, to);
        takes.push(RecordedTake { path, frames: n, lost_frames, tick: start.tick, region, timeline_ticks });
    }
    Ok(takes)
}

/// WAV of one frame interval. An input with negative latency compensation is padded before frame zero.
fn write_take(raw: &mut File, mut out: impl Write, rate: u32, from: i64, to: i64, clock: Option<&TakeTiming>) -> io::Result<()> {
    let frames = (to - from) as u64;
    let clock = clock.filter(|clock| frames <= u64::from(u32::MAX - 36 - clock.chunk_bytes()) / 8);
    os_engine::wav::write_f32_stereo_header_with_trailing_bytes(&mut out, rate, frames, clock.map_or(0, TakeTiming::chunk_bytes))?;
    let pad = to.min(0) - from.min(0);
    io::copy(&mut io::repeat(0).take(pad as u64 * 8), &mut out)?;
    raw.seek(SeekFrom::Start(from.max(0) as u64 * 8))?;
    let bytes = (to.max(0) - from.max(0)) as u64 * 8;
    if io::copy(&mut raw.take(bytes), &mut out)? != bytes {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "recorded PCM ended before the last frame"));
    }
    if let Some(clock) = clock {
        clock.write(&mut out)?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_keeps_order_and_drops_what_has_no_room() {
        let r = Ring::new(4);
        assert_eq!(r.push_with(3, |k| k as f32), 3);
        let mut out = Vec::new();
        r.pop_into(&mut out);
        assert_eq!(out, [0.0, 1.0, 2.0]);
        assert_eq!(r.push_with(6, |k| 10.0 + k as f32), 4, "four slots");
        out.clear();
        r.pop_into(&mut out);
        assert_eq!(out, [10.0, 11.0, 12.0, 13.0], "wrapped around");
    }

    #[test]
    fn a_recording_wav_keeps_timing_without_changing_its_audio() {
        let dir = std::env::temp_dir().join(format!("lemon-recorded-timing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("raw");
        let source: Vec<_> = (0..32).map(|i| i as f32 / 64.0).collect();
        let bytes: Vec<_> = source.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        std::fs::write(&part, bytes).unwrap();
        let starts = [TakeStart { tick: Some(96), ..TakeStart::default() }];
        let points = [
            TakeTick { frame: 0, tick: 96 }, TakeTick { frame: 6, tick: 97 },
            TakeTick { frame: 12, tick: 98 }, TakeTick { frame: 14, tick: 99 },
        ];
        let timing = CaptureTiming { ppq: 96, points: &points, ..Default::default() };
        let take = finish_takes(&part, &dir.join("timed.wav"), 48000, 0, 16, &starts, Some(100), timing).unwrap().remove(0);
        let wave = os_engine::sample::load(&take.path).unwrap();
        assert_eq!(wave.left, source.iter().step_by(2).copied().collect::<Vec<_>>());
        assert_eq!(wave.right, source.iter().skip(1).step_by(2).copied().collect::<Vec<_>>());
        let clock = TakeTiming::read(&take.path, 48000, 16).unwrap();
        assert_eq!(clock.source_ms(0.0, 2, 192), 6.0 * 1000.0 / 48000.0, "current PPQ can differ from the capture");
        assert_eq!(clock.source_ms(6.0 * 1000.0 / 48000.0, 2, 96), 14.0 * 1000.0 / 48000.0);

        let mut damaged = std::fs::read(&take.path).unwrap();
        let chunk = damaged.windows(4).position(|s| s == b"lmpt").unwrap();
        damaged[chunk + 8] = 2;
        std::fs::write(&take.path, &damaged).unwrap();
        assert!(TakeTiming::read(&take.path, 48000, 16).is_none());
        assert_eq!(os_engine::sample::load(&take.path).unwrap().left, wave.left);
        damaged.pop();
        std::fs::write(&take.path, damaged).unwrap();
        assert!(TakeTiming::read(&take.path, 48000, 16).is_none());
        let timing = CaptureTiming { ppq: 96, points: &points[..3], ..Default::default() };
        let take = finish_takes(&part, &dir.join("interrupted.wav"), 48000, 0, 16, &starts, Some(100), timing).unwrap().remove(0);
        assert!(TakeTiming::read(&take.path, 48000, 16).is_none(), "an incomplete clock does not invalidate the take");
        assert_eq!(os_engine::sample::load(&take.path).unwrap().frames(), 16);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn inputs_their_labels_and_keys() {
        let v = Input::of("Driver", true, 3);
        let labels: Vec<String> = v.iter().map(Input::label).collect();
        assert_eq!(labels, ["In 1 - In 2", "In 1", "In 2", "In 3"]);
        assert_eq!(Input::parse(&v[0].key()), Some(v[0].clone()));
        assert_eq!(Input::parse(&v[3].key()), Some(v[3].clone()));
        let t = chrono::NaiveDate::from_ymd_opt(2026, 10, 19).unwrap().and_hms_opt(21, 48, 43).unwrap();
        assert_eq!(file_name("untitled", t), "untitled_2026-10-19 21-48-43_REC.wav");
    }

    #[test]
    fn long_quick_record_names_keep_colliding_takes_separate() {
        let dir = tempfile_for_recording("long_quick_record");
        let time = chrono::NaiveDate::from_ymd_opt(2026, 10, 19).unwrap().and_hms_opt(21, 48, 43).unwrap();
        let name = file_name(&"夜".repeat(81), time);
        assert!(name.ends_with("_2026-10-19 21-48-43_REC.wav"));
        let start = |pcm| Recorder::start_from(dir.join(&name), 48_000, 96, move |out, cuts, _, _, last| {
            if !last {
                return None;
            }
            out.resize(512, pcm);
            cuts.extend([
                TakeStart { tick: Some(0), ..TakeStart::default() },
                TakeStart { frame: 128, tick: Some(0), previous_end: Some(1), ..TakeStart::default() },
            ]);
            Some(1)
        }).unwrap();
        let first = start(0.2);
        let second = start(0.6);
        let finish = |writer: Recorder| {
            writer.finish();
            writer.join_takes().unwrap()
        };
        let a = finish(first);
        let b = finish(second);
        assert_eq!((a.len(), b.len()), (2, 2));
        assert!(a[1].path.file_stem().unwrap().to_str().unwrap().ends_with(" - Take 2"));
        assert!(b[1].path.file_stem().unwrap().to_str().unwrap().ends_with(" - Take 2 (2)"));
        for (take, value) in a.iter().map(|t| (t, 0.2)).chain(b.iter().map(|t| (t, 0.6))) {
            let samples = os_engine::sample::load(&take.path).unwrap();
            assert_eq!(samples.frames(), 128);
            assert!(samples.left.iter().all(|&sample| sample == value));
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4, "only finished WAV files remain");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The WAV leaves out the frames before the head, or starts with silence for a negative one.
    #[test]
    fn a_wav_from_the_head_on() {
        let dir = std::env::temp_dir().join(format!("lemon_capture_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("t.wav.part");
        let raw: Vec<u8> = (0..8).flat_map(|i| (i as f32).to_le_bytes()).collect();
        std::fs::write(&part, raw).unwrap();
        let wav = dir.join("t.wav");
        let positive = finish_takes(&part, &wav, 48000, 1, 4, &[], None, CaptureTiming::default()).unwrap().remove(0);
        assert_eq!(positive.frames, 3);
        let b = std::fs::read(&positive.path).unwrap();
        let data: Vec<f32> = b[44..].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(data, [2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
        let negative = finish_takes(&part, &wav, 48000, -1, 4, &[], None, CaptureTiming::default()).unwrap().remove(0);
        assert_eq!(negative.frames, 5);
        assert_ne!(positive.path, negative.path, "a second take keeps the first file");
        assert_eq!(std::fs::metadata(positive.path).unwrap().len(), 44 + 3 * 8);
        let b = std::fs::read(&negative.path).unwrap();
        assert_eq!(b.len(), 44 + 5 * 8);
        assert_eq!(&b[44..52], &[0u8; 8]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_short_capture_does_not_publish_over_or_beside_existing_audio() {
        let dir = tempfile_for_recording("short_capture_publication");
        let wav = dir.join("Take.wav");
        let part = dir.join("Take.part");
        os_engine::wav::write_f32_stereo(&mut File::create(&wav).unwrap(), 48_000, &[0.875, -0.875]).unwrap();
        let old = std::fs::read(&wav).unwrap();
        let pcm = [0.25_f32, -0.25, 0.5, -0.5, 0.75, -0.75, 1.0, -1.0];
        let raw = pcm.into_iter().flat_map(f32::to_le_bytes).collect::<Vec<_>>();
        std::fs::write(&part, &raw[..16]).unwrap();

        let error = match finish_takes(&part, &wav, 48_000, 0, 4, &[], None, CaptureTiming::default()) {
            Err(error) => error,
            Ok(incomplete) => panic!("published a {}-byte WAV for four frames instead of reporting a short capture", std::fs::metadata(&incomplete[0].path).unwrap().len()),
        };
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(std::fs::read(&part).unwrap(), &raw[..16]);
        assert_eq!(std::fs::read(&wav).unwrap(), old);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "a failed take leaves no published WAV or temporary output");

        std::fs::write(&part, &raw).unwrap();
        let actual = finish_takes(&part, &wav, 48_000, 0, 4, &[], None, CaptureTiming::default()).unwrap().remove(0);
        assert_eq!(actual.path, dir.join("Take (2).wav"));
        assert_eq!(actual.frames, 4);
        let completed = std::fs::read(&actual.path).unwrap();
        assert_eq!(&completed[44..], &raw);
        let wave = os_engine::sample::load(&actual.path).unwrap();
        assert_eq!(wave.frames(), 4);
        assert_eq!(&wave.left[..], &[0.25, 0.5, 0.75, 1.0]);
        assert_eq!(&wave.right[..], &[-0.25, -0.5, -0.75, -1.0]);
        assert_eq!(std::fs::read(&wav).unwrap(), old);
        assert_eq!(std::fs::read(&part).unwrap(), raw);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn punched_out_samples_do_not_appear_in_either_recorded_section() {
        let dir = std::env::temp_dir().join(format!("lemon_punch_recording_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("sample.raw");
        let raw: Vec<_> = (0..16).flat_map(|i| (i as f32).to_le_bytes()).collect();
        std::fs::write(&part, raw).unwrap();

        let starts = [
            TakeStart { frame: 0, tick: Some(0), ..TakeStart::default() },
            TakeStart { frame: 2, tick: Some(2), previous_end: Some(2), region: None },
            TakeStart { frame: 5, tick: Some(5), previous_end: None, region: Some(5) },
        ];
        let takes = finish_takes(&part, &dir.join("take.wav"), 48000, 1, 8, &starts, Some(8), CaptureTiming::default()).unwrap();
        assert_eq!(
            takes.iter().map(|t| (t.frames, t.tick, t.region, t.timeline_ticks)).collect::<Vec<_>>(),
            [(2, Some(0), 0, Some(2)), (2, Some(5), 5, Some(3))],
        );
        let samples = |path: &Path| {
            std::fs::read(path).unwrap()[44..].chunks_exact(4)
                .map(|value| f32::from_le_bytes(value.try_into().unwrap())).collect::<Vec<_>>()
        };
        assert_eq!(samples(&takes[0].path), [2.0, 3.0, 4.0, 5.0]);
        assert_eq!(samples(&takes[1].path), [12.0, 13.0, 14.0, 15.0]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn splits_the_wave_at_loop_boundaries_with_input_latency() {
        let dir = tempfile_for_recording("loop");
        let part = dir.join("take.raw");
        let raw: Vec<u8> = (0..16).flat_map(|i| (i as f32).to_le_bytes()).collect();
        std::fs::write(&part, &raw).unwrap();
        let starts = [
            TakeStart { frame: 0, tick: Some(20), ..TakeStart::default() },
            TakeStart { frame: 4, tick: Some(16), previous_end: Some(24), ..TakeStart::default() },
        ];
        let takes = finish_takes(&part, &dir.join("take.wav"), 48000, 1, 8, &starts, None, CaptureTiming::default()).unwrap();
        assert_eq!(
            takes.iter().map(|t| (t.frames, t.tick, t.timeline_ticks)).collect::<Vec<_>>(),
            [(4, Some(20), Some(4)), (3, Some(16), None)],
        );
        for (take, samples) in takes.iter().zip([2..10, 10..16]) {
            let bytes = std::fs::read(&take.path).unwrap();
            assert_eq!(&bytes[44..], &raw[samples.start * 4..samples.end * 4]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn tempfile_for_recording(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lemon_capture_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A real input device takes in (needs one: `cargo test -- --ignored`).
    #[cfg(feature = "device")]
    #[test]
    #[ignore]
    fn a_system_input_takes_in() {
        let (name, ..) = system_inputs().into_iter().next().expect("an input device");
        capture().start(0, true);
        let stream = open_input(&name).expect("opens");
        let rate = stream.rate;
        std::thread::sleep(std::time::Duration::from_millis(500));
        drop(stream);
        capture().stop();
        let frames = capture().frames();
        assert!(frames > 0, "{name}: nothing came in");
        eprintln!("{name}: {frames} frames in 0.5 s at {rate} Hz");
    }

    /// Stereo takes a pair; one input goes to both sides.
    #[test]
    fn a_block_goes_in_as_stereo() {
        let c = Capture::new(64);
        c.push(2, |ch, f| (ch * 10 + f) as f32);
        assert_eq!(c.frames(), 0, "off");
        c.start(1, true);
        c.push(2, |ch, f| (ch * 10 + f) as f32);
        c.start(2, false);
        c.push(1, |ch, f| (ch * 10 + f) as f32);
        let mut out = Vec::new();
        c.drain(c.generation.load(Ordering::SeqCst), &mut out, &mut Vec::new(), false);
        assert_eq!(out, [20.0, 20.0], "start empties what came before");
        assert_eq!(c.frames(), 1);
    }

    #[test]
    fn quick_input_keeps_startup_and_stop_aligned_when_its_ring_overflows() {
        let c = Capture::new(500);
        c.start(0, true);
        let generation = c.generation.load(Ordering::SeqCst);
        let mut captured = Vec::new();
        let mut loss = Vec::new();
        c.push(350, |_, _| 0.99);
        c.drain(generation, &mut captured, &mut loss, false);
        let head = c.frames() as i64;
        assert_eq!(head, 350);

        c.push(250, |channel, _| [0.2, 0.1][channel]);
        c.push(250, |_, _| 0.3);
        c.drain(generation, &mut captured, &mut loss, false);
        c.push(250, |channel, f| [0.6, 0.4][channel] + f as f32 / 1000.0);
        c.push(100, |_, _| 0.9);
        let tail = c.finish();
        assert_eq!(c.dropped(), 450);
        assert_eq!(c.frames(), 1200);
        assert_eq!(crate::one_click::with_lost("Recorded".into(), c.dropped()), "Recorded (450 frames were lost: the disk was too slow)");

        c.start(0, true);
        c.push(300, |_, _| 0.7);
        let mut stale = Vec::new();
        c.drain(generation, &mut stale, &mut Vec::new(), false);
        assert!(stale.is_empty(), "an old writer cannot drain the next source");
        let next = c.finish();
        assert_eq!(next.samples, vec![0.7; 500]);
        assert_eq!(next.gaps.iter().map(|gap| (gap.before, gap.frames)).collect::<Vec<_>>(), [(250, 50)]);

        let dir = tempfile_for_recording("quick_drop_alignment");
        let writer = Recorder::start_from(dir.join("Quick capture.wav"), 48000, 96, move |out, _, _, gaps, _| {
            out.append(&mut captured);
            gaps.append(&mut loss);
            None
        }).unwrap();
        writer.set_head(head);
        writer.set_input_end(tail, vec![TakeStart { tick: Some(96), ..TakeStart::default() }], Some(100));
        writer.finish();
        let take = writer.join_takes().unwrap().remove(0);
        assert_eq!((take.frames, take.lost_frames, take.tick, take.timeline_ticks), (850, 350, Some(96), Some(4)));
        let sample = os_engine::sample::load(&take.path).unwrap();
        assert!(sample.left[..250].iter().all(|&v| v == 0.2));
        assert!(sample.right[..250].iter().all(|&v| v == 0.1));
        for (channel, pcm) in [&sample.left, &sample.right].into_iter().enumerate() {
            assert!(pcm[250..500].iter().all(|&v| v == 0.0));
            assert!(pcm[500..750].iter().enumerate().all(|(f, &v)| v == [0.6, 0.4][channel] + f as f32 / 1000.0));
            assert!(pcm[750..].iter().all(|&v| v == 0.0));
        }
        let settings = crate::settings_file::SettingsStore::memory();
        let mut project = crate::projects::default_project(&settings);
        project.ppq = 96;
        project.tempo = Some(120.0);
        let mut session = crate::session::Session::new(project, crate::transport::Transport::new(None), settings);
        let placement = crate::track_rec::Placement::from_take(take, 96, 96, 96);
        assert_eq!(crate::track_rec::place_recording(&mut session, [(None, std::slice::from_ref(&placement))], 48000, None), 1);
        let mut engine = os_engine::Engine::new(&session.project, &mut os_engine::SampleLibrary::default(), 48000, os_engine::PlayMode::Song);
        engine.set_span(0, 100);
        let audio = engine.render_all(512);
        let at = |tick: usize| audio[2 * 250 * tick];
        assert_eq!(at(95), 0.0);
        assert!((at(96) - 0.2).abs() < 1e-5);
        assert_eq!(at(97), 0.0);
        assert!((at(98) - 0.6).abs() < 1e-5);
        assert_eq!(at(99), 0.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Concurrent `start` (clearing) and `drain` serialize the consumer side while `push` remains lock-free.
    #[test]
    fn start_and_drain_do_not_race() {
        let c = Arc::new(Capture::new(256));
        let stop = Arc::new(AtomicBool::new(false));
        let (c1, s1) = (c.clone(), stop.clone());
        let prod = std::thread::spawn(move || {
            while !s1.load(Ordering::Relaxed) {
                c1.push(16, |ch, f| (ch + f) as f32);
            }
        });
        let (c2, s2) = (c.clone(), stop.clone());
        let cons = std::thread::spawn(move || {
            let mut buf = Vec::with_capacity(256);
            let mut gaps = Vec::new();
            while !s2.load(Ordering::Relaxed) {
                buf.clear();
                gaps.clear();
                c2.drain(c2.generation.load(Ordering::SeqCst), &mut buf, &mut gaps, false);
                assert_eq!(buf.len() % 2, 0, "always whole stereo frames");
            }
        });
        for i in 0..200u16 {
            c.start(i % 2, i % 2 == 0);
            std::thread::yield_now();
        }
        stop.store(true, Ordering::Release);
        prod.join().unwrap();
        cons.join().unwrap();
    }
}
