// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Disk recording into mixer tracks: while Record is armed with Audio in its filter and the transport plays, every armed
//! mixer track records into a WAV file of its own, taken where its record source says; when playback stops or pauses
//! (or Record is disarmed) each file becomes an audio clip in the playlist where the take started, its channel on the
//! track it was recorded on.
//!
//! The playback's engine pushes each armed track's audio into a ring of its own (`Takes`, the engine's `RecordTap`), and
//! one writer thread per track (`capture::Recorder`) drains it to disk. If the playback device changes rate,
//! the old take closes at its original rate and recording continues in a separate WAV.
// spec: audio/track-io.md §2.5

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use os_model::{Clip, ClipSource, Id};

use crate::capture::{CaptureGap, CaptureLoss, PunchRanges, RecordedTake, Recorder, Ring, TakeStart, TakeTick, TakeTiming, TICK_RING};
use crate::edit::playlist::{self, Brush, TRACKS};
use crate::record::Opt;
use crate::session::{Session, View};

/// About 20 s of stereo at 48 kHz per track: its writer drains it every few milliseconds.
const RING: usize = 1 << 21;

/// The rings the playback's armed tracks push into: one per track armed when the take started.
pub struct Takes {
    on: AtomicBool,
    /// A WAV receives PCM at the rate of the first engine attached to its tap.
    rate: AtomicU32,
    /// The rate of a replacement engine that could not use this take, or zero.
    next_rate: AtomicU32,
    looping: bool,
    punches: PunchRanges,
    tracks: Vec<TrackRing>,
}

struct TrackRing {
    track: usize,
    ring: Ring,
    starts: Ring<TakeStart>,
    timing: Ring<TakeTick>,
    loss: CaptureLoss,
    /// The last tick accepted by the tap (`u64::MAX`: none yet).
    last_tick: AtomicU64,
    /// A producer in flight when Stop closes the tap. During a source or device change an older queued output may
    /// briefly overlap a mixer producer; only one can write the ring.
    producers: AtomicU64,
    contested: AtomicU64,
}

pub(crate) struct Placement {
    pub path: PathBuf,
    pub frames: u64,
    lost_frames: u64,
    pub position: u32,
    pub region: u32,
    pub timeline_ticks: Option<u32>,
}

impl Placement {
    /// A writer can finish after the project timebase has changed. Move both measured boundaries together.
    pub(crate) fn from_take(take: RecordedTake, position: u32, from: u16, to: u16) -> Self {
        use os_model::rescale_tick;

        let start = rescale_tick(position, from, to);
        let timeline_ticks = take.timeline_ticks.map(|length| {
            if from == to {
                length
            } else {
                let end = rescale_tick(position.saturating_add(length), from, to);
                end.saturating_sub(start).max(1)
            }
        });
        Self { path: take.path, frames: take.frames, lost_frames: take.lost_frames, position: start, region: take.region, timeline_ticks }
    }
}

impl TrackRing {
    fn new(track: usize, capacity: usize) -> Self {
        Self {
            track,
            ring: Ring::new(capacity),
            starts: Ring::new(1024),
            timing: Ring::new(TICK_RING),
            loss: CaptureLoss::new(),
            last_tick: AtomicU64::new(u64::MAX),
            producers: AtomicU64::new(0),
            contested: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    fn push(&self, tick: u64, frames: &[f32], looping: bool, punches: &PunchRanges) {
        self.push_part(tick, false, frames, looping, punches);
    }

    fn push_part(&self, tick: u64, continued: bool, frames: &[f32], looping: bool, punches: &PunchRanges) {
        let last_tick = self.last_tick.load(Ordering::Relaxed);
        let last = (last_tick != u64::MAX).then_some(last_tick);
        let region = punches.at(tick);
        let accepted = (self.ring.written() / 2) as u64;
        let frame = accepted + self.loss.count();
        let new_tick = !continued || last != Some(tick);
        if new_tick && punches.starts_take(last, tick, region, looping) {
            let start = TakeStart {
                frame,
                tick: Some(tick),
                previous_end: last.and_then(|tick| tick.checked_add(1)),
                region,
            };
            if self.starts.push_with(1, |_| start) == 0 {
                self.loss.record((frames.len() / 2) as u64);
                return;
            }
        }
        if new_tick {
            self.last_tick.store(tick, Ordering::Relaxed);
            self.timing.push_with(1, |_| TakeTick { frame, tick });
        }
        let went = if self.loss.before_audio(accepted) {
            self.ring.push_with(frames.len(), |k| frames[k])
        } else {
            0
        };
        if went < frames.len() {
            self.loss.record(((frames.len() - went) / 2) as u64);
        }
    }

    fn drain(&self, out: &mut Vec<f32>, starts: &mut Vec<TakeStart>, points: &mut Vec<TakeTick>, gaps: &mut Vec<CaptureGap>, last: bool) -> Option<u64> {
        if last {
            let gap = self.contested.swap(0, Ordering::Relaxed);
            if gap != 0 {
                self.loss.record(gap);
            }
        }
        self.ring.pop_into(out);
        let accepted = (self.ring.consumed() / 2) as u64;
        self.loss.drain(accepted, gaps, last);
        self.starts.pop_into(starts);
        self.timing.pop_into(points);
        if last {
            self.last_tick.load(Ordering::Relaxed).checked_add(1)
        } else {
            None
        }
    }
}

impl Takes {
    /// Attach on the audio control thread, before any frames at this rate can reach the recorder.
    pub(crate) fn attach_at(&self, rate: u32) -> bool {
        match self.rate.compare_exchange(0, rate, Ordering::AcqRel, Ordering::Acquire) {
            Err(previous) if previous != rate => {
                self.next_rate.store(rate, Ordering::Release);
                false
            }
            _ => true,
        }
    }

    fn rate(&self) -> Option<u32> {
        let rate = self.rate.load(Ordering::Acquire);
        (rate != 0).then_some(rate)
    }
}

impl os_engine::RecordTap for Takes {
    fn push(&self, track: usize, tick: u64, frames: &[f32]) {
        self.push_part(track, tick, false, frames);
    }

    fn push_part(&self, track: usize, tick: u64, continued: bool, frames: &[f32]) {
        if frames.is_empty() || !self.on.load(Ordering::Acquire) {
            return;
        }
        let Some(r) = self.tracks.iter().find(|r| r.track == track) else { return };
        let competing = r.producers.fetch_add(1, Ordering::SeqCst) != 0;
        if self.on.load(Ordering::SeqCst) {
            if competing {
                r.contested.fetch_add((frames.len() / 2) as u64, Ordering::Relaxed);
            } else {
                let gap = r.contested.swap(0, Ordering::Relaxed);
                if gap != 0 {
                    r.loss.record(gap);
                }
                r.push_part(tick, continued, frames, self.looping, &self.punches);
            }
        }
        r.producers.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A take under way, or its files being made.
pub struct TrackRec {
    pub takes: Arc<Takes>,
    /// Per ring of `takes`: the mixer track and its writer.
    recs: Vec<(u16, Option<Recorder>)>,
    rate: u32,
    /// Input alignment measured on the old output before a replacement device changes its block/rate.
    input_delay: u64,
    ppq: u16,
    /// PAT mode: the clips go to the song position the take started at, not to the pattern's ticks.
    song_pos: Option<u32>,
    ending: bool,
    /// Canceled takes finish their WAVs without adding any clips.
    place: bool,
}

/// The take's file for a track: "<project>_<YYYY-MM-DD HH-MM-SS>_<track name>.wav" (spec: audio/track-io.md §1.5), the
/// name with the characters a file name can't hold replaced.
pub fn file_name(project: &str, now: chrono::NaiveDateTime, track: &str) -> String {
    let track: String = track.chars().map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c }).collect();
    crate::capture::recording_name(project, now, &track)
}

pub fn folder(s: &Session) -> std::path::PathBuf {
    crate::data_folder::resolve(&s.project, s.path.as_deref()).or_else(crate::user_dir::theme_dir).unwrap_or_else(std::env::temp_dir).join("Recorded")
}

fn enabled(s: &Session) -> bool {
    s.rec.armed && Opt::Audio.on(&s.settings)
}

pub fn armed_to_record(s: &Session) -> bool {
    enabled(s) && s.project.mixer.iter().any(|m| m.armed)
}

/// Open the writers before the feeder starts. The engine only taps playing ticks, so the same
/// tap can already be attached during count-in without recording the count.
pub fn prepare(s: &mut Session, song_position: u32) {
    if !armed_to_record(s) {
        return;
    }
    if !s.transport.playing() || s.transport.paused() {
        finish_in(s);
    }
    if s.track_rec.as_ref().is_some_and(|r| r.ending) {
        s.track_rec_finishing.push_back(s.track_rec.take().unwrap());
    }
    if s.track_rec.is_none() {
        begin(s, song_position);
    }
}

/// A mixer recording or its WAVs are still in progress.
pub fn busy(s: &Session) -> bool {
    s.track_rec.is_some() || !s.track_rec_finishing.is_empty()
}

fn complete(r: &TrackRec) -> bool {
    r.ending && r.recs.iter().all(|(_, writer)| writer.as_ref().is_none_or(Recorder::done))
}

/// Follow the transport and place completed recording sessions in order. Defer placement during another
/// recording so the newly placed audio cannot feed into the next take.
pub fn tick_in(s: &mut Session, pos: u32, brush: Option<Brush>) {
    let next_rate = s.track_rec.as_ref().filter(|r| !r.ending).map_or(0, |r| r.takes.next_rate.load(Ordering::Acquire));
    if next_rate != 0 {
        finish_in(s);
        s.touched.views.push(View::Message(format!("Audio rate changed to {next_rate} Hz. Finished the previous mixer take.")));
    } else {
        let tempo = s.project.tick_tempo(s.tempo().max(1.0));
        if let Some(r) = s.track_rec.as_mut().filter(|r| !r.ending) {
            refresh_input_delay(&s.transport, tempo, r);
        }
    }
    if enabled(s) && s.transport.playing() && !s.transport.paused() {
        if s.track_rec.as_ref().is_none_or(|r| r.ending) {
            prepare(s, pos);
        }
        return;
    }
    finish_in(s);
    let finished = match s.track_rec_finishing.front() {
        Some(previous) if complete(previous) => s.track_rec_finishing.pop_front(),
        None if s.track_rec.as_ref().is_some_and(complete) => s.track_rec.take(),
        _ => None,
    };
    if let Some(take) = finished {
        place(s, take, brush);
    }
}

/// A take of the tracks armed now (none armed: nothing starts, and a track armed later starts one).
fn begin(s: &mut Session, pos: u32) {
    let armed: Vec<u16> = s.project.mixer.iter().filter(|m| m.armed).map(|m| m.index).collect();
    if armed.is_empty() {
        return;
    }
    let rate = s.transport.opened().map_or(48000, |d| d.rate);
    let dir = folder(s);
    let now = chrono::Local::now().naive_local();
    let project = crate::backup::project_name(s.path.as_deref());
    let tracks = armed.iter().map(|&t| TrackRing::new(usize::from(t), RING)).collect();
    let punches = if s.song_mode() { PunchRanges::of(&s.project) } else { PunchRanges::default() };
    let takes = Arc::new(Takes {
        on: AtomicBool::new(true),
        rate: AtomicU32::new(0),
        next_rate: AtomicU32::new(0),
        looping: Opt::Loop.on(&s.settings),
        punches,
        tracks,
    });
    let mut names: Vec<String> = Vec::new();
    for &t in &armed {
        // Two tracks of one name get files of their own.
        let name = crate::edit::mixer::name(s, t);
        names.push(if names.contains(&name) { format!("{name} ({t})") } else { name });
    }
    let ppq = s.project.ppq.max(1);
    let mut recs = Vec::new();
    for (i, (&t, name)) in armed.iter().zip(&names).enumerate() {
        let takes = takes.clone();
        match Recorder::start_from(dir.join(file_name(&project, now, name)), rate, ppq, move |out, starts, points, gaps, last| {
            let ring = &takes.tracks[i];
            if !takes.on.load(Ordering::SeqCst) {
                while ring.producers.load(Ordering::SeqCst) != 0 {
                    std::thread::yield_now();
                }
            }
            ring.drain(out, starts, points, gaps, last)
        }) {
            Ok(w) => recs.push((t, Some(w))),
            Err(e) => {
                s.touched.views.push(View::Message(format!("Disk recording: {e}")));
                recs.push((t, None));
            }
        }
    }
    let song_pos = (!s.song_mode()).then_some(pos);
    s.transport.record_tracks(Some(takes.clone()));
    let mut recording = TrackRec { takes, recs, rate, input_delay: 0, ppq, song_pos, ending: false, place: true };
    refresh_input_delay(&s.transport, s.project.tick_tempo(s.tempo().max(1.0)), &mut recording);
    s.track_rec = Some(recording);
    s.touched.repaint = true;
}

fn refresh_input_delay(transport: &crate::transport::Transport, tempo: f64, recording: &mut TrackRec) {
    let rate = recording.takes.rate().unwrap_or(recording.rate);
    if transport.opened().is_some_and(|device| device.rate != rate) {
        return;
    }
    let tick = os_engine::laws::tick_to_frame(1.0, recording.ppq, tempo, rate).max(1);
    recording.input_delay = transport.input_delay(tick);
}

/// Close the mixer tap now while its writers finish their WAVs in the background. A track that records an
/// input leaves out the input's delay (spec: audio/track-io.md §2.5 "Where the take goes").
pub fn finish_in(s: &mut Session) {
    let Some(active) = s.track_rec.as_ref().filter(|r| !r.ending) else { return };
    active.takes.on.store(false, Ordering::SeqCst);
    s.transport.record_tracks(None);
    let p = &s.project;
    let tempo = p.tick_tempo(s.tempo().max(1.0));
    let Some(r) = s.track_rec.as_mut() else { return };
    refresh_input_delay(&s.transport, tempo, r);
    r.rate = r.takes.rate().unwrap_or(r.rate);
    let delay = r.input_delay as i64;
    let post_fx_delays: Vec<(u16, i64)> = r.recs.iter().map(|(t, _)| {
        let m = p.mixer.iter().find(|m| m.index == *t);
        let post_fx = m.filter(|m| m.pdc_adjust_recorded && m.rec_source >= 2)
            .map_or(0, |_| s.plugins.track_plugin_latency(p, *t) as i64);
        (*t, post_fx)
    }).collect();
    let p = &s.project;
    let Some(r) = s.track_rec.as_mut() else { return };
    for ((t, w), (_, post_fx)) in r.recs.iter().zip(post_fx_delays) {
        let Some(w) = w else { continue };
        w.set_rate(r.rate);
        let m = p.mixer.iter().find(|m| m.index == *t);
        // "Adjust position of recorded audio": compensate hardware input delay, manual input latency, and
        // active insert plugin latency when recording post-FX/EQ/fader.
        let head = m.filter(|m| m.pdc_adjust_recorded).map_or(0, |m| {
            let ext = if m.audio_in >= 0 {
                delay + (f64::from(m.latency_in) * f64::from(r.rate) / 1000.0).round() as i64
            } else {
                0
            };
            ext + post_fx
        });
        w.set_head(head);
        w.finish();
    }
    r.ending = true;
    s.touched.repaint = true;
}

/// Finish the current recording to disk without placing it.
pub fn cancel_in(s: &mut Session) {
    finish_in(s);
    if let Some(mut take) = s.track_rec.take() {
        take.place = false;
        s.track_rec_finishing.push_back(take);
    }
}

/// Keep unfinished WAVs on disk when the project is replaced.
pub fn finish_without_placing(s: &mut Session) {
    cancel_in(s);
    for take in &mut s.track_rec_finishing {
        take.place = false;
    }
}

/// The take's files as audio clips where it started, each on the first playlist track free there, its channel on
/// the mixer track it was recorded on: one undo step (or, with Auto-create audio clips off, only the files).
fn place(s: &mut Session, r: TrackRec, brush: Option<Brush>) {
    let auto = s.settings.check(&crate::prefs::AUTO_AUDIO_CLIPS);
    let mut made = BTreeMap::<u16, Vec<Placement>>::new();
    let mut errors = Vec::new();
    let mut lost = 0;
    for (i, (t, w)) in r.recs.into_iter().enumerate() {
        let Some(w) = w else { continue };
        let ring = &r.takes.tracks[i];
        lost += ring.loss.count();
        match w.join_takes() {
            Ok(_) if !r.place => {}
            Ok(takes) => {
                for take in takes {
                    // Under a millisecond is nothing.
                    if take.frames * 1000 < u64::from(r.rate) {
                        let _ = std::fs::remove_file(take.path);
                    } else {
                        let position = r.song_pos.or_else(|| take.tick.and_then(|tick| u32::try_from(tick).ok())).unwrap_or(0);
                        made.entry(t).or_default().push(Placement::from_take(take, position, r.ppq, s.project.ppq.max(1)));
                    }
                }
            }
            Err(e) => errors.push(e),
        }
    }
    if !r.place && errors.is_empty() {
        return;
    }
    let files = made.values().map(Vec::len).sum::<usize>();
    let mut msg = match (files, auto) {
        (0, _) => errors.first().map_or_else(|| "Nothing was recorded".to_string(), |e| format!("Disk recording: {e}")),
        (_, false) => format!("Recorded {files} file(s) into the Recorded folder"),
        (_, true) => {
            let placed = place_recording(s, made.iter().map(|(&m, takes)| (Some(m), takes.as_slice())), r.rate, brush);
            if placed < files {
                format!("Placed {placed} of {files} takes. All recorded files are in the Recorded folder")
            } else if files == 1 {
                let path = made.values().next().unwrap()[0].path.as_path();
                format!("Recorded {}", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default())
            } else {
                format!("Recorded {placed} takes")
            }
        }
    };
    if lost > 0 {
        msg = format!("{msg} ({lost} frames were lost: the disk was too slow)");
    }
    if files > 0 && let Some(error) = errors.first() {
        msg.push_str(&format!(". Disk recording: {error}"));
    }
    s.touched.views.push(View::Message(msg));
    s.touched.repaint = true;
}

/// Place one recording per mixer input, with a distinct row for each pass, as one undo step.
pub(crate) fn place_recording<'a>(
    s: &mut Session,
    recordings: impl IntoIterator<Item = (Option<u16>, &'a [Placement])>,
    rate: u32,
    brush: Option<Brush>,
) -> usize {
    use crate::control::command::{Region, Taken};
    let before = Taken::of(s, Region::Project).unwrap();
    let mut used_groups: HashSet<_> = s.project.arrangements.iter().flat_map(|a| &a.clips).filter_map(|c| c.recording.map(|t| t.group)).collect();
    let ticks_per_frame = s.project.tick_tempo(s.tempo().max(1.0)) / 60.0 * f64::from(s.project.ppq.max(1)) / f64::from(rate.max(1));
    let mut placed = 0;
    let mut files = Vec::new();
    for (mixer, takes) in recordings {
        let mixer = mixer.or_else(|| {
            let next = s.project.channels.iter().map(|c| c.mixer_track).max().unwrap_or(0).saturating_add(1);
            Some(next.min(crate::edit::mixer::max_insert(&s.project)))
        });
        let mut regions = BTreeMap::<u32, Vec<(usize, (u64, Reverse<u64>))>>::new();
        for take in takes {
            let clips = regions.entry(take.region).or_default();
            let length = take.timeline_ticks.unwrap_or_else(|| (take.frames as f64 * ticks_per_frame).ceil().max(1.0) as u32);
            let end = take.position.saturating_add(length);
            let next_row = clips.iter().rev().find_map(|&(i, _)| {
                let clip = &playlist::clips(s)[i];
                (clip.position < end && clip.end() > take.position).then_some((clip.track + 1) % TRACKS)
            });
            let preferred = next_row.unwrap_or_else(|| match mixer {
                Some(m) => crate::track_links::record_track(s, m, take.position, end),
                None => playlist::free_track(s, 0, take.position, end),
            });
            let Some(row) = (preferred..TRACKS).chain(0..preferred).find(|&row| {
                let link = crate::track_links::link(s, row);
                let playable = playlist::track_info(s, row).is_none_or(|t| {
                    t.enabled && t.clip_lock.is_none()
                        && (!t.grouped || !(0..row).rev().filter_map(|i| playlist::track_info(s, i))
                            .find(|track| !track.grouped).is_some_and(|track| track.collapsed))
                });
                let free = !playlist::clips(s).iter().any(|c| c.track == row && c.position < end && c.end() > take.position);
                (link.is_none() || (mixer.is_some() && mixer == link.audio_mixer())) && playable && free
            }) else { continue };
            if let Some(index) = playlist::add_audio_clip_on(s, &take.path.to_string_lossy(), row, take.position, mixer, brush) {
                if let Some(ticks) = take.timeline_ticks {
                    playlist::preserve_timeline_length(s, index, ticks);
                }
                clips.push((index, (take.frames.saturating_sub(take.lost_frames), Reverse(take.lost_frames))));
                files.push(take.path.clone());
            }
        }
        for clips in regions.values_mut() {
            placed += clips.len();
            if clips.len() < 2 {
                continue;
            }
            let arrangement = playlist::arr_mut(s);
            clips.sort_by_key(|&(i, _)| arrangement.clips[i].position);
            let mut rest = clips.as_mut_slice();
            // Disjoint regions can come from one continuous recording through a song skip. Keep them audible
            // independently, and give passes that cover the same material one take group.
            while let Some((&(first, _), others)) = rest.split_first() {
                let mut end = arrangement.clips[first].end();
                let count = 1 + others.iter().take_while(|&&(i, _)| {
                    let clip = &arrangement.clips[i];
                    if clip.position >= end {
                        return false;
                    }
                    end = end.max(clip.end());
                    true
                }).count();
                let (passes, later) = rest.split_at_mut(count);
                rest = later;
                if passes.len() < 2 {
                    continue;
                }
                // Prefer more captured audio. Loss padding preserves timing and carries no weight in that count.
                // A cleaner pass wins equal captured lengths, then the latest pass wins.
                passes.sort_by_key(|&(i, _)| i);
                let active = passes.iter().max_by_key(|(_, quality)| *quality).unwrap().0;
                let group = (1..).find(|g| used_groups.insert(*g)).unwrap();
                for (lane, &(i, _)) in passes.iter().enumerate() {
                    arrangement.clips[i].recording = Some(os_model::RecordingTake { group, lane: lane as u32 + 1 });
                    arrangement.clips[i].muted = i != active;
                }
            }
        }
    }
    if placed > 0 {
        crate::control::settle_in(s);
        s.touched.clips = true;
        let undo = crate::control::Command::Put(Box::new(before));
        crate::history::record(s, crate::one_click::RECORDED, crate::history::Snap::Commands(vec![undo]));
        crate::history::remember_recorded_files(s, files);
    }
    placed
}

/// Activate a take lane and silence all alternate passes in its recording.
pub fn activate_take(s: &mut Session, take: os_model::RecordingTake) -> Result<bool, &'static str> {
    let in_group = |c: &os_model::Clip| c.recording.is_some_and(|t| t.group == take.group);
    let muted = |c: &os_model::Clip| c.recording != Some(take);
    let clips = playlist::clips(s);
    if !clips.iter().any(|c| c.recording == Some(take))
        || clips.iter().any(|c| c.recording == Some(take) && !playlist::track_on(s, c.track))
        || !clips.iter().any(|c| in_group(c) && c.muted != muted(c))
    {
        return Ok(false);
    }
    let available = |clip: &Clip| {
        let ClipSource::Channel(channel) = clip.source else { return false };
        s.project.channel(channel).and_then(|ch| ch.sample_path.as_deref())
            .is_some_and(|path| Path::new(&crate::plugins::resolve_sample(&s.settings, path)).is_file())
    };
    if clips.iter().any(|clip| clip.recording == Some(take) && !available(clip)) {
        return Err("The recording sample is unavailable. Relink it to choose this take.");
    }
    playlist::snapshot_as(s, "Choose recording take");
    for clip in playlist::arr_mut(s).clips.iter_mut().filter(|c| in_group(c)) {
        clip.muted = muted(clip);
    }
    s.touched.clips = true;
    s.touched.repaint = true;
    s.dirty = true;
    Ok(true)
}

/// The part of the time selection that this pass can replace. A short pass leaves earlier audio beyond its end.
pub fn take_comp_span(s: &Session, index: usize, (start, end): (u32, u32)) -> Option<(u32, u32)> {
    let clip = playlist::clips(s).get(index)?;
    clip.recording?;
    let start = start.max(clip.position);
    let end = end.min(clip.end());
    (start < end).then_some((start, end))
}

/// Builds a range promotion on the recorded rows. The caller can apply the result with one arrangement command.
pub fn comp_take(s: &Session, index: usize, selection: (u32, u32)) -> Result<Option<Vec<Clip>>, &'static str> {
    let Some((start, end)) = take_comp_span(s, index, selection) else { return Ok(None) };
    let clips = playlist::clips(s);
    let donor = clips[index];
    let group = donor.recording.unwrap().group;
    let track = playlist::track_info(s, donor.track);
    if track.is_some_and(|track| !track.enabled || track.locked) {
        return Err("Enable and unlock the take's Playlist track first");
    }
    let has_audio = |clip: &Clip| match clip.source {
        ClipSource::Channel(ch) => s.project.channel(ch).is_some_and(|channel| playlist::sample_secs(s, channel) > 0.0),
        ClipSource::Pattern(_) => false,
    };
    if !has_audio(&donor) {
        return Err("The recording sample is unavailable");
    }
    let mut out = clips.to_vec();
    let mut clocks = HashMap::new();
    for (i, &clip) in clips.iter().enumerate() {
        let position = start.max(clip.position);
        let limit = end.min(clip.end());
        let mute = i != index;
        let track = playlist::track_info(s, clip.track);
        if !clip.recording.is_some_and(|take| take.group == group)
            || position >= limit || clip.muted == mute || track.is_some_and(|track| !track.enabled)
        {
            continue;
        }
        if track.is_some_and(|track| track.locked) {
            return Err("Unlock the affected recording take tracks first");
        }
        let cut = position != clip.position || limit != clip.end();
        if cut && !has_audio(&clip) {
            return Err("An overlapping take's recording sample is unavailable");
        }
        let timing = match (cut, clip.source, clip.timeline_length) {
            (true, ClipSource::Channel(ch), Some(length)) if length == clip.length =>
                clocks.entry(ch).or_insert_with(|| take_timing(s, ch)).as_deref(),
            _ => None,
        };
        let bounds = [(clip.position, position, clip.muted), (position, limit, mute), (limit, clip.end(), clip.muted)];
        for (part, (a, b, muted)) in bounds.into_iter().filter(|(a, b, _)| a < b).enumerate() {
            let mut piece = take_piece(s, clip, a, b, timing);
            piece.muted = muted;
            if part == 0 {
                out[i] = piece;
            } else {
                piece.id = Id::NONE;
                piece.set_id(0);
                out.push(piece);
            }
        }
    }
    Ok((out != clips).then_some(out))
}

/// Whether the sample keeps its capture clock after the channel's source processing.
pub fn has_capture_clock(s: &Session, index: u16) -> bool {
    take_timing(s, index).is_some()
}

pub(crate) fn take_timing(s: &Session, index: u16) -> Option<std::rc::Rc<TakeTiming>> {
    let channel = s.project.channel(index)?;
    let sound = &channel.sound;
    let fx = &sound.fx;
    if !playlist::natural_audio_rate(s, channel) || sound.start_offset() != 0.0 || sound.loop_points.is_some()
        || (fx.flags & os_model::SampleFx::REVERSE != 0 && !playlist::reversible_sample_fx(*fx))
        || fx.trim != 0
        || fx.start() != 0.0 || fx.length() != 1.0 || fx.pogo != 256
    {
        return None;
    }
    let path = channel.sample_path.as_deref()?;
    let wave = s.samples.wave(&s.settings, path)?;
    wave.take_timing(&s.settings, path)
}

fn take_reversed(s: &Session, source: ClipSource) -> bool {
    match source {
        ClipSource::Channel(ch) => s.project.channel(ch).is_some_and(|channel| channel.sound.fx.flags & os_model::SampleFx::REVERSE != 0),
        ClipSource::Pattern(_) => false,
    }
}

pub(crate) fn slip_take_window(s: &Session, clip: &Clip, window: (f64, f64), shift: f64) -> Option<(f64, f64)> {
    let ClipSource::Channel(ch) = clip.source else { return None };
    let timing = take_timing(s, ch)?;
    timing.slipped_window(window, shift, s.project.ppq, take_reversed(s, clip.source))
}

pub(crate) fn extend_take_window(s: &Session, clip: &Clip, delta: i64) -> Option<(i64, (f64, f64))> {
    let ClipSource::Channel(ch) = clip.source else { return None };
    let timing = take_timing(s, ch)?;
    let (start, end) = playlist::window(s, clip);
    let edge = if delta < 0 { start } else { end };
    let (applied, source) = timing.extend_edge(edge, delta, s.project.ppq, take_reversed(s, clip.source))?;
    let span = if delta < 0 { (source, end) } else { (start, source) };
    Some((applied, span))
}

pub(crate) fn take_window(s: &Session, original: &Clip, start: u32, end: u32, timing: Option<&TakeTiming>) -> (f64, f64) {
    let reversed = timing.is_some() && take_reversed(s, original.source);
    let (source_start, source_end) = playlist::window(s, original);
    let source_at = |tick| {
        if tick == original.position {
            source_start
        } else if tick == original.end() {
            source_end
        } else if let Some(timing) = timing.filter(|_| source_start.is_finite() && source_start <= source_end) {
            let offset = tick - original.position;
            let source = if reversed {
                timing.reversed_source_ms(source_start, offset, s.project.ppq)
            } else {
                timing.source_ms(source_start, offset, s.project.ppq)
            };
            source.clamp(source_start, source_end)
        } else {
            source_start + playlist::clip_to_src(s, original, f64::from(tick - original.position))
        }
    };
    (source_at(start), source_at(end))
}

pub(crate) fn take_piece(s: &Session, original: Clip, start: u32, end: u32, timing: Option<&TakeTiming>) -> Clip {
    if start == original.position && end == original.end() {
        return original;
    }
    let mut piece = original;
    (piece.position, piece.length) = (start, end - start);
    piece.window = Some(take_window(s, &original, start, end, timing));
    piece.timeline_length = (original.timeline_length == Some(original.length)).then_some(piece.length);
    // Like Slice, retain each fade at its original edge. The new joins have separate fade handles.
    if start != original.position {
        piece.set_fade_in(None);
    }
    if end != original.end() {
        piece.set_fade_out(None);
    }
    piece
}

#[cfg(test)]
mod tests {
    use super::*;
    use os_engine::RecordTap;

    #[test]
    fn a_clean_loop_pass_wins_over_an_equally_long_loss_padded_pass() {
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::ClipSource;

        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-clean-take-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let track = TrackRing::new(1, 500);
        let punches = PunchRanges::default();
        let (mut pcm, mut starts, mut points, mut gaps) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for tick in 0..3 {
            track.push(tick, &[0.2; 500], true, &punches);
            track.drain(&mut pcm, &mut starts, &mut points, &mut gaps, false);
        }
        track.push(0, &[0.6; 500], true, &punches);
        track.push(1, &[0.6; 500], true, &punches);
        track.drain(&mut pcm, &mut starts, &mut points, &mut gaps, false);
        track.push(2, &[0.6; 500], true, &punches);
        assert_eq!(track.loss.count(), 250);
        let writer = Recorder::start_from(dir.join("Loop.wav"), RATE, 96, move |out, changes, timing, losses, last| {
            out.append(&mut pcm);
            changes.append(&mut starts);
            timing.append(&mut points);
            losses.append(&mut gaps);
            track.drain(out, changes, timing, losses, last)
        }).unwrap();
        writer.finish();
        let takes = writer.join_takes().unwrap();
        assert_eq!(takes.iter().map(|take| (take.frames, take.lost_frames, take.timeline_ticks)).collect::<Vec<_>>(),
            [(750, 0, Some(3)), (750, 250, Some(3))]);
        let alternate = os_engine::sample::load(&takes[1].path).unwrap();
        assert_eq!(alternate.left[0], 0.6);
        assert_eq!(alternate.left[250], 0.0);
        assert_eq!(alternate.left[500], 0.6);

        let settings = crate::settings_file::SettingsStore::memory();
        let mut project = crate::projects::default_project(&settings);
        project.ppq = 96;
        project.tempo = Some(120.0);
        let mut s = Session::new(project, crate::transport::Transport::new(None), settings);
        let placements = takes.into_iter().map(|take| Placement::from_take(take, 0, 96, 96)).collect::<Vec<_>>();
        assert_eq!(place_recording(&mut s, [(Some(1), placements.as_slice())], RATE, None), 2);
        let clips = playlist::clips(&s);
        let lanes = clips.iter().map(|clip| clip.recording.unwrap()).collect::<Vec<_>>();
        assert_eq!(lanes[0].group, lanes[1].group);
        assert_eq!((lanes[0].lane, lanes[1].lane), (1, 2));
        assert!(clips.iter().all(|c| matches!(c.source, ClipSource::Channel(_)) && c.timeline_length == Some(3)));

        let render = |s: &Session| {
            let mut engine = Engine::new(&s.project, &mut SampleLibrary::default(), RATE, PlayMode::Song);
            engine.set_span(0, 3);
            engine.render_all(512)
        };
        let clean = render(&s);
        assert!((clean[250 * 2] - 0.2).abs() < 1e-5, "the default plays the clean middle tick, heard {}", clean[250 * 2]);
        assert_eq!((clips[0].muted, clips[1].muted), (false, true));
        assert!(activate_take(&mut s, lanes[1]).unwrap());
        let selected = render(&s);
        assert!((selected[0] - 0.6).abs() < 1e-5);
        assert_eq!(selected[250 * 2], 0.0);
        assert!((selected[500 * 2] - 0.6).abs() < 1e-5);
        assert_eq!(crate::history::undo_in(&mut s).as_deref(), Some("Choose recording take"));
        assert_eq!(render(&s), clean);
        let path = dir.join("Loop takes.lemon");
        crate::project_io::save(&mut s, &path).0.unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        let project = crate::projects::default_project(&settings);
        let mut reopened = Session::new(project, crate::transport::Transport::new(None), settings);
        crate::project_io::open_headless(&mut reopened, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.loading.is_none());
        assert_eq!(render(&reopened), clean);
        assert!(activate_take(&mut reopened, lanes[1]).unwrap());
        assert_eq!(render(&reopened), selected);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mixer_recording_keeps_the_time_of_audio_after_a_ring_overflow() {
        use os_engine::{Engine, PlayMode, SampleLibrary};

        const RATE: u32 = 48000;
        let dir = std::env::temp_dir().join(format!("lemon-mixer-overflow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut buffered = Vec::new();
        let track = TrackRing::new(1, 500);
        track.push(0, &[0.2; 500], false, &PunchRanges::default());
        track.push(1, &[0.3; 500], false, &PunchRanges::default());
        track.ring.pop_into(&mut buffered);
        track.push(2, &[0.6; 500], false, &PunchRanges::default());
        track.push(3, &[0.9; 500], false, &PunchRanges::default());
        assert_eq!(track.loss.count(), 500);
        let writer = Recorder::start_from(dir.join("Overloaded.wav"), RATE, 96, move |out, starts, timing, gaps, last| {
            out.append(&mut buffered);
            track.drain(out, starts, timing, gaps, last)
        }).unwrap();
        writer.finish();
        let mut takes = writer.join_takes().unwrap();
        assert_eq!(takes.len(), 1);
        let take = takes.pop().unwrap();
        assert_eq!((take.tick, take.timeline_ticks), (Some(0), Some(4)));
        let samples = os_engine::sample::load(&take.path).unwrap();
        assert_eq!(samples.frames(), 1000, "surviving PCM stays aligned with the captured clock");
        assert!(samples.left[..250].iter().all(|&v| v == 0.2));
        assert!(samples.left[250..500].iter().all(|&v| v == 0.0));
        assert!(samples.left[500..750].iter().all(|&v| v == 0.6));

        assert!(samples.left[750..].iter().all(|&v| v == 0.0));

        let settings = crate::settings_file::SettingsStore::memory();
        let mut project = crate::projects::default_project(&settings);
        project.ppq = 96;
        project.tempo = Some(120.0);
        let mut s = Session::new(project, crate::transport::Transport::new(None), settings);
        let placement = Placement::from_take(take, 0, 96, 96);
        assert_eq!(place_recording(&mut s, [(Some(1), std::slice::from_ref(&placement))], RATE, None), 1);
        let clip = playlist::clips(&s)[0];
        assert_eq!((clip.position, clip.length, clip.timeline_length), (0, 4, Some(4)));
        let mut engine = Engine::new(&s.project, &mut SampleLibrary::default(), RATE, PlayMode::Song);
        engine.set_span(0, 4);
        let heard = engine.render_all(512);
        assert!((heard[0] - 0.2).abs() < 1e-5);
        assert_eq!(heard[250 * 2], 0.0);
        assert!((heard[500 * 2] - 0.6).abs() < 1e-5);
        assert_eq!(heard[750 * 2], 0.0);
        let path = dir.join("Overflow.lemon");
        crate::project_io::save(&mut s, &path).0.unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        let project = crate::projects::default_project(&settings);
        let mut reopened = Session::new(project, crate::transport::Transport::new(None), settings);
        crate::project_io::open_headless(&mut reopened, &path).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.loading.is_some() && std::time::Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(reopened.loading.is_none());
        let mut engine = Engine::new(&reopened.project, &mut SampleLibrary::default(), RATE, PlayMode::Song);
        engine.set_span(0, 4);
        assert_eq!(engine.render_all(512), heard);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_forward_song_skip_places_mixer_audio_at_its_destination() {
        use os_engine::{Engine, PlayMode, SampleLibrary};
        use os_model::TimeMarker;
        use std::path::Path;
        use std::time::{Duration, Instant};

        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-mixer-take-skip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        let mut project = crate::projects::default_project(&settings);
        project.ppq = 96;
        project.tempo = Some(120.0);
        project.data_folder = Some(os_model::DataFolder { choice: os_model::DataFolder::RELATIVE, folder: String::new() });
        project.mixer[1].armed = true;
        let mixer = project.mixer[1].index;
        let mut s = Session::new(project, crate::transport::Transport::new(None), settings);
        s.path = Some(dir.join("Playback skip.lemon"));
        s.set_song_mode(true);
        for (name, position, level) in [("Before", 0, 0.2), ("After", 192, 0.6)] {
            let path = dir.join(format!("{name}.wav"));
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), RATE, &vec![level; RATE as usize]).unwrap();
            let clip = playlist::add_audio_clip_on(&mut s, path.to_str().unwrap(), 0, position, Some(mixer), None).unwrap();
            assert_eq!(playlist::clips(&s)[clip].length, 96);
        }
        playlist::arr_mut(&mut s).markers = vec![
            TimeMarker { kind: TimeMarker::SKIP, ..TimeMarker::new(96, "Skip") },
            TimeMarker::new(192, "Resume"),
        ];
        let steps = s.history.done();
        let originals = playlist::clips(&s).iter().map(|clip| clip.source).collect::<Vec<_>>();
        begin(&mut s, 0);
        let tap = s.track_rec.as_ref().unwrap().takes.clone();
        let mut playback = Engine::new(&s.project, &mut SampleLibrary::default(), RATE, PlayMode::Song);
        playback.set_looping(true);
        playback.set_record_tap(Some(tap));
        let positions = (0..192).map(|_| playback.next_tick().unwrap().1 as u32).collect::<Vec<_>>();
        assert_eq!(&positions[94..98], &[94, 95, 192, 193]);
        assert_eq!(positions[191], 287);

        let deadline = Instant::now() + Duration::from_secs(3);
        while busy(&s) && Instant::now() < deadline {
            tick_in(&mut s, 0, None);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!busy(&s));
        let recorded = &playlist::clips(&s)[2..];
        let spans = recorded.iter().map(|clip| (clip.position, clip.end(), clip.timeline_length)).collect::<Vec<_>>();
        assert_eq!(spans, [(0, 96, Some(96)), (192, 288, Some(96))], "the skipped section stays empty");
        assert!(recorded.iter().all(|clip| !clip.muted && clip.recording.is_none()));
        for (clip, level) in recorded.iter().zip([0.2, 0.6]) {
            let ClipSource::Channel(ch) = clip.source else { panic!("audio clip") };
            let path = s.project.channel(ch).unwrap().sample_path.as_deref().unwrap();
            let path = crate::plugins::resolve_sample(&s.settings, path);
            let audio = os_engine::sample::load(Path::new(&path)).unwrap();
            assert_eq!(audio.frames(), RATE as usize / 2);
            assert_eq!(playlist::window(&s, clip), (0.0, 500.0));
            assert!((audio.left[0] - level).abs() < 1e-5);
            assert!((audio.left[audio.frames() - 1] - level).abs() < 1e-5);
        }

        let render = |s: &Session| {
            let mut recorded_project = (*s.project).clone();
            let arr = recorded_project.arrangement_mut().unwrap();
            arr.clips.retain(|clip| !originals.contains(&clip.source));
            arr.markers.clear();
            let mut play = Engine::new(&recorded_project, &mut SampleLibrary::default(), RATE, PlayMode::Song);
            play.set_span(0, 288);
            play.render_all(512)
        };
        let audio = render(&s);
        let at = |tick: usize| audio[2 * tick * 250];
        assert!((at(48) - 0.2).abs() < 1e-5);
        assert_eq!(at(144), 0.0);
        assert!((at(192) - 0.6).abs() < 1e-5);
        assert_eq!(s.history.done(), steps + 1);
        assert_eq!(crate::history::undo_in(&mut s).as_deref(), Some(crate::one_click::RECORDED));
        assert_eq!(playlist::clips(&s).len(), 2);
        assert_eq!(crate::history::redo_in(&mut s).as_deref(), Some(crate::one_click::RECORDED));
        assert_eq!(render(&s), audio);
        let path = s.path.clone().unwrap();
        crate::project_io::save(&mut s, &path).0.unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        let project = crate::projects::default_project(&settings);
        let mut reopened = Session::new(project, crate::transport::Transport::new(None), settings);
        crate::project_io::open_headless(&mut reopened, &path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while reopened.loading.is_some() && Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(reopened.loading.is_none());
        assert_eq!(render(&reopened), audio);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disjoint_sections_keep_separate_loop_take_groups() {
        let dir = std::env::temp_dir().join(format!("lemon-mixer-take-groups-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Take.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&file).unwrap(), 48000, &vec![0.25; 48_000]).unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        let project = crate::projects::default_project(&settings);
        let mut s = Session::new(project, crate::transport::Transport::new(None), settings);
        // Recording starts after a skip. The next two passes also record the earlier section.
        let takes = [(220, 68, 17_000), (0, 96, 24_000), (192, 96, 24_000), (0, 96, 24_000)].map(|(position, length, frames)| Placement {
            path: file.clone(), frames, lost_frames: 0, position, region: 0, timeline_ticks: Some(length),
        });
        assert_eq!(place_recording(&mut s, [(Some(1), takes.as_slice())], 48000, None), 4);
        let clips = playlist::clips(&s);
        let lanes = clips.iter().map(|clip| (clip.recording.unwrap(), clip.muted)).collect::<Vec<_>>();
        assert_eq!((lanes[0].0.group, lanes[1].0.group), (lanes[2].0.group, lanes[3].0.group));
        assert_ne!(lanes[0].0.group, lanes[1].0.group);
        assert_eq!(lanes.iter().map(|(take, muted)| (take.lane, *muted)).collect::<Vec<_>>(),
            [(1, true), (1, true), (2, false), (2, false)]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mixer_take_follows_a_timebase_change_before_its_writer_finishes() {
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!("lemon-mixer-take-ppq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let settings = crate::settings_file::SettingsStore::memory();
        let mut project = crate::projects::default_project(&settings);
        project.ppq = 96;
        project.data_folder = Some(os_model::DataFolder { choice: os_model::DataFolder::RELATIVE, folder: String::new() });
        project.mixer[1].armed = true;
        let mixer = usize::from(project.mixer[1].index);
        let mut s = Session::new(project, crate::transport::Transport::new(None), settings);
        s.path = Some(dir.join("Retimed.lemon"));
        s.set_song_mode(true);

        begin(&mut s, 0);
        let take = s.track_rec.as_ref().unwrap();
        take.takes.push(mixer, 97, &[0.2; 512]);
        take.takes.push(mixer, 98, &[0.3; 512]);
        s.transport.stop();
        crate::history::timebase(&mut s);
        crate::projects::retime_in(&mut s, 96, 72);

        let deadline = Instant::now() + Duration::from_secs(3);
        while busy(&s) && Instant::now() < deadline {
            tick_in(&mut s, 0, None);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!busy(&s), "the WAV writer must finish and place the take");
        let clips = playlist::clips(&s);
        assert_eq!(clips.len(), 1);
        // At 96 PPQ the measured span was [97, 99). At 72 PPQ the endpoints round to [73, 74).
        let measured = (clips[0].position, clips[0].end(), clips[0].timeline_length);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(measured, (73, 74, Some(1)));
    }

    #[test]
    fn mixer_recording_aligns_pre_and_post_effect_audio_to_playback() {
        use os_engine::{Engine, HostedEffect, PlayMode, SampleLibrary};
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        const RATE: u32 = 48_000;
        const DELAY: usize = 613;
        const STOP: usize = 4003;
        struct Delay(VecDeque<[f32; 2]>);
        impl HostedEffect for Delay {
            fn process_fx(&mut self, _: u32, left: &mut [f32], right: &mut [f32]) {
                for (l, r) in left.iter_mut().zip(right) {
                    self.0.push_back([*l, *r]);
                    [*l, *r] = self.0.pop_front().unwrap();
                }
            }
            fn reported_delay_fx(&self) -> u32 { DELAY as u32 }
        }

        let dir = std::env::temp_dir().join(format!("lemon-mixer-pdc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("Dry pulse.wav");
        let pcm = (0..RATE).flat_map(|frame| match frame {
            250..330 => [0.2, 0.1],
            3932..4007 => [0.3, -0.2],
            _ => [0.0; 2],
        }).collect::<Vec<_>>();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&source).unwrap(), RATE, &pcm).unwrap();

        let record = |name: &str, point, punch, source_track: u16| {
            let settings = crate::settings_file::SettingsStore::memory();
            let mut project = crate::projects::default_project(&settings);
            project.ppq = 96;
            project.tempo = Some(120.0);
            project.data_folder = Some(os_model::DataFolder { choice: os_model::DataFolder::RELATIVE, folder: String::new() });
            project.mixer[1].armed = true;
            project.mixer[1].rec_source = point;
            if source_track != 1 {
                project.mixer[usize::from(source_track)].routes = vec![1];
            }
            let mut session = Session::new(project, crate::transport::Transport::new(None), settings);
            session.path = Some(dir.join(name));
            session.set_song_mode(true);
            assert!(playlist::add_audio_clip_on(&mut session, source.to_str().unwrap(), 0, 0, Some(source_track), None).is_some());
            if punch {
                use os_model::TimeMarker;
                playlist::arr_mut(&mut session).markers = vec![
                    TimeMarker { kind: TimeMarker::PUNCH_OUT, ..TimeMarker::new(4, "Stop recording") },
                    TimeMarker { kind: TimeMarker::PUNCH_IN, ..TimeMarker::new(8, "Start recording") },
                ];
            }
            begin(&mut session, 0);
            let tap = session.track_rec.as_ref().unwrap().takes.clone();
            let mut engine = Engine::new(&session.project, &mut SampleLibrary::default(), RATE, PlayMode::Song);
            engine.set_effect(usize::from(source_track), 0, Arc::new(Mutex::new(Delay(VecDeque::from(vec![[0.0; 2]; DELAY])))));
            engine.set_record_tap(Some(tap));
            let mut played = vec![0.0; STOP * 2];
            for block in played.chunks_mut(742) {
                engine.process(block);
            }
            let heard = played.chunks_exact(2).position(|f| f[0] > 0.1);
            assert_eq!(heard, Some(250), "the player compensates the inserted effect");
            assert!(played[2 * (STOP - 1)] > 0.2, "the delay tail is still audible at Stop");
            finish_in(&mut session);
            let deadline = Instant::now() + Duration::from_secs(5);
            while busy(&session) && Instant::now() < deadline {
                tick_in(&mut session, 0, None);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(!busy(&session));
            let mut takes = playlist::clips(&session)[1..].to_vec();
            takes.sort_by_key(|c| c.position);
            let expected = if punch { vec![(0, 0..1000), (8, 2000..STOP)] } else { vec![(0, 0..STOP)] };
            assert_eq!(takes.len(), expected.len());
            for (clip, (tick, range)) in takes.iter().zip(expected) {
                assert_eq!(clip.position, tick);
                let ClipSource::Channel(channel) = clip.source else { panic!("audio clip") };
                let wav = session.project.channel(channel).unwrap().sample_path.as_ref().unwrap();
                let audio = os_engine::sample::load(std::path::Path::new(wav)).unwrap();
                assert_eq!(audio.frames(), range.len(), "{name}: exact physical WAV duration");
                let difference = audio.left.iter().zip(&audio.right).zip(played[2 * range.start..2 * range.end].chunks_exact(2))
                    .position(|((&l, &r), expected)| [l, r] != [expected[0], expected[1]]);
                assert_eq!(difference, None, "{name}: recorded stereo PCM differs from the heard range {range:?}");
            }
            assert!(crate::history::undo_in(&mut session).is_some());
            assert_eq!(playlist::clips(&session).len(), 1);
        };
        record("Pre effects.lemon", 1, false, 1);
        record("Post effects.lemon", os_model::REC_POST_EQ, false, 1);
        record("Punch points.lemon", os_model::REC_POST_EQ, true, 1);
        record("Routed mixer input.lemon", 1, false, 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mixer_recording_survives_long_unicode_names_and_reopens() {
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!("lemon-long-audio-take-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        if !Opt::Loop.on(&settings) {
            Opt::Loop.toggle(&settings);
        }
        let mut project = crate::projects::default_project(&settings);
        project.ppq = 96;
        project.tempo = Some(120.0);
        project.data_folder = Some(os_model::DataFolder { choice: os_model::DataFolder::RELATIVE, folder: String::new() });
        project.mixer[1].name = Some(format!("Vocals {}", "🎙".repeat(30)));
        project.mixer[1].armed = true;
        let mixer = usize::from(project.mixer[1].index);
        let mut s = Session::new(project, crate::transport::Transport::new(None), settings);
        s.set_song_mode(true);
        let path = dir.join(format!("Session {}.lemon", "夜".repeat(66)));
        // The project leaf and track name are individually valid.
        crate::project_io::save(&mut s, &path).0.unwrap();
        begin(&mut s, 0);
        let take = s.track_rec.as_ref().unwrap();
        assert!(take.recs[0].1.is_some(), "Record must open a writer for both names together");
        for pcm in [0.2, 0.6] {
            for tick in 0..2 {
                take.takes.push(mixer, tick, &[pcm; 500]);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while busy(&s) && Instant::now() < deadline {
            tick_in(&mut s, 0, None);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!busy(&s));
        let samples = |s: &Session| {
            playlist::clips(s).iter().map(|clip| {
                let ClipSource::Channel(channel) = clip.source else { panic!("audio clip") };
                let path = s.project.channel(channel).unwrap().sample_path.as_ref().unwrap();
                let file = std::path::Path::new(path);
                let name = file.file_name().unwrap().to_str().unwrap();
                assert!(name.starts_with("Session 夜") && name.contains("Vocals 🎙"));
                assert!(name.len() <= 255);
                let sample = os_engine::sample::load(file).unwrap();
                assert_eq!(sample.left.len(), 500);
                (file.to_path_buf(), sample.left[0], clip.timeline_length)
            }).collect::<Vec<_>>()
        };
        let captures = samples(&s);
        assert_eq!(captures.iter().map(|(_, pcm, length)| (*pcm, *length)).collect::<Vec<_>>(), [(0.2, Some(2)), (0.6, Some(2))]);
        assert_ne!(captures[0].0, captures[1].0);
        assert!(captures[1].0.file_stem().unwrap().to_str().unwrap().ends_with(" - Take 2"));
        assert_eq!(crate::history::undo_in(&mut s).as_deref(), Some(crate::one_click::RECORDED));
        assert!(playlist::clips(&s).is_empty());
        assert!(!captures[0].0.exists());
        std::fs::write(&captures[0].0, b"another file").unwrap();
        assert_eq!(crate::history::redo_in(&mut s).as_deref(), Some(crate::one_click::RECORDED));
        let restored = samples(&s);
        assert_ne!(restored[0].0, captures[0].0);
        assert!(restored[0].0.file_stem().unwrap().to_str().unwrap().ends_with(" (2)"));
        assert_eq!(std::fs::read(&captures[0].0).unwrap(), b"another file");
        assert_eq!((restored[0].1, restored[0].2), (0.2, Some(2)));
        assert_eq!(restored[1], captures[1]);
        crate::project_io::save(&mut s, &path).0.unwrap();
        let settings = crate::settings_file::SettingsStore::memory();
        let project = crate::projects::default_project(&settings);
        let mut reopened = Session::new(project, crate::transport::Transport::new(None), settings);
        crate::project_io::open_headless(&mut reopened, &path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while reopened.loading.is_some() && Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(reopened.loading.is_none());
        assert_eq!(samples(&reopened), restored);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_names_carry_the_track() {
        let at = chrono::NaiveDate::from_ymd_opt(2026, 10, 29).unwrap().and_hms_opt(14, 5, 9).unwrap();
        assert_eq!(file_name("Song", at, "Vocals"), "Song_2026-10-29 14-05-09_Vocals.wav");
        assert_eq!(file_name("Song", at, "A/B: mic?"), "Song_2026-10-29 14-05-09_A_B_ mic_.wav");
    }

    /// The tap: only its tracks, only while on, the first tick kept, what has no room counted.
    #[test]
    fn the_tap_fills_each_tracks_ring() {
        let tr = |t| TrackRing::new(t, 8);
        let takes = Takes { on: AtomicBool::new(true), rate: AtomicU32::new(0), next_rate: AtomicU32::new(0), looping: false, punches: PunchRanges::default(), tracks: vec![tr(1), tr(3)] };
        takes.push(3, 40, &[0.5, 0.25]);
        takes.push(1, 41, &[0.1, 0.2, 0.3, 0.4]);
        takes.push(2, 41, &[1.0, 1.0]);
        takes.push(3, 42, &[0.5; 8]);
        let mut out = Vec::new();
        takes.tracks[0].ring.pop_into(&mut out);
        assert_eq!(out, [0.1, 0.2, 0.3, 0.4]);
        out.clear();
        takes.tracks[1].ring.pop_into(&mut out);
        assert_eq!(out.len(), 8, "the ring holds 8");
        let mut starts = Vec::new();
        takes.tracks[1].starts.pop_into(&mut starts);
        assert_eq!((starts[0].tick, takes.tracks[1].loss.count()), (Some(40), 1));
        takes.on.store(false, Ordering::Release);
        takes.push(1, 50, &[0.5, 0.5]);
        out.clear();
        takes.tracks[0].ring.pop_into(&mut out);
        assert!(out.is_empty(), "off: nothing taken");
    }

    #[test]
    fn a_loop_boundary_is_stamped_at_the_first_frame_of_the_next_pass() {
        let takes = Takes { on: AtomicBool::new(true), rate: AtomicU32::new(0), next_rate: AtomicU32::new(0), looping: true, punches: PunchRanges::default(), tracks: vec![TrackRing::new(1, 32)] };
        takes.push(1, 64, &[0.1; 4]);
        takes.push(1, 65, &[0.2; 6]);
        takes.push(1, 64, &[0.3; 8]);
        let mut starts = Vec::new();
        takes.tracks[0].starts.pop_into(&mut starts);
        let locations: Vec<_> = starts.iter().map(|start| (start.frame, start.tick)).collect();
        assert_eq!(locations, [(0, Some(64)), (5, Some(64))]);
    }
}
