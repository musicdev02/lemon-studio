// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! One-click audio recording (spec: ui/one-click-recording.md §2): the toolbar's microphone (and TOOLS > One-click
//! audio recording) picks an input, plays the song with Record armed and turns what came in into a new audio clip
//! channel and its clip in the playlist where playback started, or (Into the audio editor) into Tesla on the master
//! track (spec: plugins/tesla/README.md "Recording into Tesla from Lemon Studio").

use crate::control::command::{ClipIn, Command, LinkIn};
use crate::session::{Session, View};
use os_model::ClipSource;
use crate::capture::{self, capture, Input, InputStream, Recorder};

/// The undo step a take is placed with (as FL's History names it).
pub const RECORDED: &str = "Recorded items";

/// A recording under way, or its file being made.
pub struct AudioRec {
    /// A system input device's stream (`None`: the ASIO driver's inputs, in its output callback).
    stream: Option<InputStream>,
    recorder: Option<Recorder>,
    /// The system input's rate (`None`: the ASIO driver's, the output's).
    rate: Option<u32>,
    /// Where playback started: the clip goes there.
    start_tick: u32,
    ppq: u16,
    start_secs: f64,
    /// Where the song's start falls in what came in: a running sum and count (`one_click_tick`).
    est: (f64, u32),
    /// Taking in has stopped; the writer is making the file.
    pub ending: bool,
    /// The take goes into Tesla on the master track instead of the playlist.
    editor: bool,
    /// Canceled takes still finish on disk, but do not edit the project or the audio editor.
    place: bool,
    unmarked_passes: usize,
    dropped: u64,
}

impl AudioRec {
    /// Taking in has stopped; the file is being made.
    pub fn ending(&self) -> bool {
        self.ending
    }
}

/// `capture::devices`, listed again at most every few seconds (the menu is drawn on every repaint while open).
pub fn devices() -> Vec<(String, bool, u16)> {
    #[cfg(any(test, feature = "test-util"))]
    {
        vec![("Test ASIO".to_string(), true, 2)]
    }
    #[cfg(not(any(test, feature = "test-util")))]
    {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        type Listed = Option<(Instant, Vec<(String, bool, u16)>)>;
        static CACHE: Mutex<Listed> = Mutex::new(None);
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match &*c {
            Some((at, list)) if at.elapsed() < Duration::from_secs(3) => list.clone(),
            _ => {
                let list = capture::devices();
                *c = Some((Instant::now(), list.clone()));
                list
            }
        }
    }
}

/// `begin`'s work for `App::one_click_begin`: `pos` is the song position, where the clip goes.
pub fn begin_in(s: &mut Session, input: Input, stream: Option<InputStream>, editor: bool, pos: u32) -> Result<(), String> {
    if s.audio_rec.as_ref().is_some_and(|r| !r.ending) {
        return Err("Already recording audio".into());
    }
    let rate = stream.as_ref().map(|s| s.rate);
    let dir = crate::data_folder::resolve(&s.project, s.path.as_deref()).or_else(crate::user_dir::theme_dir).unwrap_or_else(std::env::temp_dir).join("Recorded");
    let name = capture::file_name(&crate::backup::project_name(s.path.as_deref()), chrono::Local::now().naive_local());
    let ppq = s.project.ppq.max(1);
    let timing = (!editor).then(|| std::sync::Arc::new(crate::capture::Ring::new(crate::capture::TICK_RING)));
    capture().start(input.first, input.stereo);
    let recorder = match Recorder::start_input(dir.join(name), rate.unwrap_or(48000), ppq, timing.clone()) {
        Ok(r) => r,
        Err(e) => {
            capture().stop();
            return Err(e);
        }
    };
    let start_tick = pos;
    let p = &s.project;
    let tempo = p.tick_tempo(s.tempo().max(1.0));
    let start_secs = os_engine::laws::tick_to_frame(f64::from(start_tick), ppq, tempo, 48000) as f64 / 48000.0;
    s.rec.audio = true;
    let split = !editor && crate::record::Opt::Loop.on(&s.settings);
    let punches = if editor { Default::default() } else { crate::capture::PunchRanges::of(&s.project) };
    s.transport.begin_input_recording(!editor, split, rate, punches, timing);
    if let Some(previous) = s.audio_rec.take() {
        s.audio_rec_finishing.push_back(previous);
    }
    s.audio_rec = Some(AudioRec {
        stream, recorder: Some(recorder), rate, start_tick, ppq, start_secs, est: (0.0, 0), ending: false,
        editor, place: true, unmarked_passes: 0, dropped: 0,
    });
    Ok(())
}

/// A take's message, with the frames the disk lost.
pub fn with_lost(placed: String, dropped: u64) -> String {
    match dropped {
        0 => placed,
        lost => format!("{placed} ({lost} frames were lost: the disk was too slow)"),
    }
}

/// Close the input now and let the writer finish its WAVs in the background.
pub fn finish_in(s: &mut Session) {
    let Some(r) = s.audio_rec.as_mut().filter(|r| !r.ending) else { return };
    let t = &s.transport;
    let device = t.opened();
    let rate = r.rate.or(device.as_ref().map(|d| d.rate)).unwrap_or(48000);
    // The input heard with the song's start came in after the output's and the input's latencies (ASIO).
    let latency = match (&r.rate, device.filter(|d| d.host == crate::device::ASIO)) {
        (None, Some(d)) => i64::from(d.latency.unwrap_or(0)) + i64::from(d.input_latency.unwrap_or(0)),
        _ => 0,
    };
    let clock = t.end_input_recording();
    capture().stop();
    let (head, passes) = clock.as_ref().and_then(|c| c.boundaries(rate)).unwrap_or_else(|| {
        let head = if r.est.1 > 0 { (r.est.0 / f64::from(r.est.1)).round() as i64 } else { capture().frames() as i64 };
        (head, Vec::new())
    });
    let timeline_end = clock.as_ref().and_then(crate::transport::InputRecordingClock::timeline_end);
    r.unmarked_passes = clock.map_or(0, |c| c.omitted);
    r.stream = None;
    let tail = capture().finish();
    r.dropped = capture().dropped();
    r.rate = Some(rate);
    if let Some(w) = &r.recorder {
        w.set_rate(rate);
        w.set_head(head.saturating_add(latency));
        w.set_input_end(tail, passes, timeline_end);
        w.finish();
    }
    r.ending = true;
    s.rec.audio = false;
    s.touched.repaint = true;
}

/// Close the old input if Stop was pressed before the next recording tick.
pub fn finish_if_stopped(s: &mut Session) {
    if !s.transport.playing() || s.transport.paused() {
        finish_in(s);
    }
}

/// An input is open or a take is still being finalized or placed.
pub fn busy(s: &Session) -> bool {
    s.audio_rec.is_some() || !s.audio_rec_finishing.is_empty()
}

/// Finish the current input to disk without placing it.
pub fn cancel_in(s: &mut Session) {
    finish_in(s);
    if let Some(mut take) = s.audio_rec.take() {
        take.place = false;
        s.audio_rec_finishing.push_back(take);
    }
}

/// Keep the captured files on disk when the project is replaced.
pub fn finish_without_placing(s: &mut Session) {
    cancel_in(s);
    for take in &mut s.audio_rec_finishing {
        take.place = false;
    }
}

fn complete(r: &AudioRec) -> bool {
    r.ending && r.recorder.as_ref().is_none_or(Recorder::done)
}

/// Tracks the input during playback, closes it on Stop, and places completed recordings in order.
/// A take for the audio editor is returned with its dropped-frame count.
pub fn tick_in(s: &mut Session, lock_len: Option<(os_model::ClipSource, u32)>) -> Option<(std::path::PathBuf, u64)> {
    if let Some(r) = s.audio_rec.as_mut().filter(|r| !r.ending) {
        let t = &s.transport;
        let live = t.playing() && !t.paused() && s.rec.count.is_none();
        let device = t.opened();
        let rate = r.rate.or(device.as_ref().map(|d| d.rate)).unwrap_or(48000);
        if live && t.song() {
            r.est.0 += capture().frames() as f64 - (t.seconds() - r.start_secs) * f64::from(rate);
            r.est.1 += 1;
        }
        if t.playing() && !t.paused() && s.rec.armed {
            return None;
        }
        finish_in(s);
        return None;
    }
    // Adding a previous take during a new recording would feed it back into the live mixer.
    if s.rec.armed && s.transport.playing() && !s.transport.paused() {
        return None;
    }
    let finished = match s.audio_rec_finishing.front() {
        Some(previous) if complete(previous) => s.audio_rec_finishing.pop_front(),
        None if s.audio_rec.as_ref().is_some_and(complete) => s.audio_rec.take(),
        _ => None,
    };
    let r = finished?;
    let rate = r.rate.unwrap_or(48000).max(1);
    let message = match r.recorder.map_or(Err("no recorder".into()), Recorder::join_takes) {
        Ok(_) if !r.place => return None,
        Ok(takes) => {
            let mut made = Vec::new();
            for take in takes {
                if take.frames * 1000 < u64::from(rate) {
                    let _ = std::fs::remove_file(take.path);
                } else {
                    let position = take.tick.and_then(|t| u32::try_from(t).ok()).unwrap_or(r.start_tick);
                    made.push(crate::track_rec::Placement::from_take(take, position, r.ppq, s.project.ppq.max(1)));
                }
            }
            match made.len() {
                0 => "Nothing was recorded".into(),
                1 if r.editor => return made.pop().map(|take| (take.path, r.dropped)),
                1 => {
                    let take = &made[0];
                    with_lost(place_take(s, take, rate, lock_len), r.dropped)
                }
                n => {
                    let placed = crate::track_rec::place_recording(s, [(None, made.as_slice())], rate, None);
                    let mut message = if placed == n {
                        format!("Recorded {n} takes")
                    } else {
                        format!("Placed {placed} of {n} takes. All recorded files are in the Recorded folder")
                    };
                    if r.unmarked_passes > 0 {
                        message.push_str(&format!(". {} additional passes share the final file", r.unmarked_passes));
                    }
                    with_lost(message, r.dropped)
                }
            }
        }
        Err(e) => format!("Audio recording: {e}"),
    };
    s.touched.views.push(View::Message(message));
    s.touched.repaint = true;
    None
}

/// The take's audio clip channel and clip at `start`, on the first track free over it, which becomes an audio track
/// on the take's mixer track: one undo step.
fn place_take(s: &mut Session, take: &crate::track_rec::Placement, rate: u32, lock_len: Option<(os_model::ClipSource, u32)>) -> String {
    let path = &take.path;
    let start = take.position;
    let timeline_ticks = take.timeline_ticks;
    let p = &s.project;
    let tempo = p.tick_tempo(s.tempo().max(1.0));
    let len = timeline_ticks.unwrap_or_else(|| {
        (take.frames as f64 / f64::from(rate) * tempo / 60.0 * f64::from(p.ppq.max(1))).ceil() as u32
    });
    let track = crate::edit::playlist::free_track(s, 0, start, start.saturating_add(len.max(1)));
    let text = path.to_string_lossy().into_owned();
    if s.samples.wave(&s.settings, &text).is_none() {
        return format!("{text} could not be read");
    }
    let add = Command::AddAudioClip { path: text.clone(), track: track + 1, position: start, mixer: None };
    // The take's track becomes an audio track on the take's mixer track, as the original binds the track it records
    // into to a mixer track (spec: ui/one-click-recording.md §1, ui/playlist.md §6c); a clip of a source the playlist
    // locks the length of gets that length.
    let then = move |s: &Session, r: &[serde_json::Value]| -> Vec<Command> {
        let clip = r.first().and_then(|v| v["clip"].as_u64()).unwrap_or(0) as u32;
        let Some(c) = crate::edit::playlist::clips(s).iter().find(|c| c.id.0 == clip).copied() else { return Vec::new() };
        let mut cmds = Vec::new();
        let locked = lock_len.filter(|&(source, n)| source == c.source && n != c.length);
        if locked.is_some() || timeline_ticks.is_some() {
            let p = &s.project;
            let list = crate::edit::playlist::clips(s)
                .iter()
                .map(|x| {
                    let mut ci = ClipIn::of(x, p);
                    if x.id.0 == clip {
                        if let Some((_, n)) = locked {
                            ci.length = n;
                        } else if let Some(ticks) = timeline_ticks {
                            ci.preserve_timeline_length(ticks);
                        }
                    }
                    ci
                })
                .collect();
            cmds.push(Command::SetClips { clips: list });
        }
        let ClipSource::Channel(ch) = c.source else { return cmds };
        let m = s.project.channel(ch).map_or(0, |x| x.mixer_track);
        if crate::track_links::link(s, c.track).is_none() && m != 0 {
            if let Some(id) = crate::edit::mixer::track(s, m).map(|t| t.id.0) {
                let mut l = Command::set_playlist_track(c.track + 1);
                if let Command::SetPlaylistTrack { link, .. } = &mut l {
                    *link = Some(LinkIn { mixer: Some(id), channel: None });
                }
                cmds.push(l);
            }
        }
        cmds
    };
    match crate::control::apply_then_in(s, &crate::control::By::User, RECORDED, vec![add], then) {
        Ok(_) => {
            crate::history::remember_recorded_files(s, [path.to_path_buf()]);
            format!("Recorded {}", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default())
        }
        Err(e) => format!("{text}: {e}"),
    }
}

#[cfg(any(test, feature = "test-util"))]
mod tests {
    /// The tests that record share the one input capture.
    static RECORDING: std::sync::Mutex<()> = std::sync::Mutex::new(());

}
