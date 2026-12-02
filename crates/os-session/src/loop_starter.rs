// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Prepare a set of local loops and send it to the arrangement in one edit.

#![allow(deprecated)] // model changes are the app's single project history edit

use std::path::Path;

use os_model::{Arrangement, Channel, Clip, ClipSource, PlaylistTrack, Project, TrackLink};

use crate::{edit::{patterns, playlist as pl}, session::Session};

pub const MAX_LOOPS: usize = 8;
pub const STEP: &str = "Send loops to Arranger";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Separate,
    #[default]
    Group,
    Pattern,
}

impl Layout {
    pub const ALL: [Self; 3] = [Self::Separate, Self::Group, Self::Pattern];

    pub fn label(self) -> &'static str {
        match self {
            Self::Separate => "Don't group tracks",
            Self::Group => "Group tracks",
            Self::Pattern => "Always create a track for the pattern clip",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    pub fallback_quarters: f64,
    pub layout: Layout,
    pub target_root: Option<u8>,
    pub tempo: Option<f64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { fallback_quarters: 4.0, layout: Layout::Group, target_root: None, tempo: None }
    }
}

impl Settings {
    fn check(self) -> Result<(), String> {
        if self.tempo.is_some_and(|tempo| !(10.0..=522.0).contains(&tempo)) {
            return Err("Use a project tempo of 10–522 BPM".into());
        }
        if self.target_root.is_some_and(|root| root >= 12) {
            return Err("Choose a target root from C through B".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    path: String,
    pub name: String,
    pub quarters: Option<u32>,
    pub root: Option<u8>,
    pub one_shot: bool,
    frames: usize,
    rate: u32,
    /// The first valid `smpl` loop, expressed as a half-open frame range.
    region: Option<(usize, usize)>,
}

impl Source {
    pub fn open(s: &Session, path: &str) -> Result<Self, String> {
        let path = crate::plugins::resolve_sample(&s.settings, path);
        let disk = Path::new(&path);
        let name = disk.file_stem().map_or_else(|| "Audio loop".into(), |n| n.to_string_lossy().into_owned());
        let Some(wave) = disk.is_file().then(|| s.samples.wave(&s.settings, &path)).flatten().filter(|wave| wave.frames > 0) else {
            return Err(format!("Could not read {name} as audio"));
        };
        let tags = os_engine::sample::wav_tags(disk);
        let region = lemon_sampler::source_info(disk).1.file_loop.and_then(|(start, last)| {
            let (start, last) = (start as usize, last as usize);
            (start < last && last < wave.frames).then(|| (start, last + 1))
        }).filter(|&(start, end)| start != 0 || end != wave.frames);
        Ok(Self {
            path, name, quarters: tags.beats, root: tags.unity_note.map(|key| key % 12), one_shot: false,
            frames: wave.frames, rate: wave.rate, region,
        })
    }

    pub fn same_file(&self, other: &Self) -> bool {
        self.path == other.path
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    fn reopen(&self, s: &Session) -> Result<Self, String> {
        Ok(Self { one_shot: self.one_shot, ..Self::open(s, &self.path)? })
    }

    /// The tagged quarters and the selected source window give its tempo in the project's beat unit.
    pub fn tempo(&self, project: &Project) -> Option<f64> {
        if self.one_shot {
            return None;
        }
        let quarters = f64::from(self.quarters?);
        let (start, end) = self.region.unwrap_or((0, self.frames));
        let quarter_tempo = quarters * 60.0 * f64::from(self.rate) / (end - start) as f64;
        let tempo = (quarter_tempo / project.tick_tempo(1.0) * 1000.0).round() / 1000.0;
        (10.0..=522.0).contains(&tempo).then_some(tempo)
    }
}

struct Fit {
    length: u32,
    whole_quarters: f64,
    window: Option<(f64, f64)>,
    pitch: Option<i32>,
}

impl Fit {
    fn for_loop(source: &Source, settings: Settings, ppq: u32) -> Result<Self, String> {
        let quarters = source.quarters.map_or(settings.fallback_quarters, f64::from);
        if !(0.25..=128.0).contains(&quarters) {
            return Err(format!("Use a loop length of 0.25–128 quarter notes for {}", source.name));
        }
        let length = (quarters * f64::from(ppq)).round() as u32;
        let (start, end) = source.region.unwrap_or((0, source.frames));
        let whole_quarters = f64::from(length) / f64::from(ppq) * source.frames as f64 / (end - start) as f64;
        let ms = |frame| frame as f64 * 1000.0 / f64::from(source.rate.max(1));
        let window = source.region.map(|(start, end)| (ms(start), ms(end)));
        let pitch = settings.target_root.zip(source.root).map(|(target, root)| {
            let delta = i32::from(target) - i32::from(root);
            ((delta + 6).rem_euclid(12) - 6) * 100
        });
        Ok(Self { length, whole_quarters, window, pitch })
    }

    fn apply(&self, channel: &mut Channel) {
        channel.sound.stretch[3] = os_model::stretch_mode::STRETCH as u32;
        channel.sound.set_stretch_time(self.whole_quarters);
        if let Some(pitch) = self.pitch {
            channel.pitch_cents = pitch;
            channel.misc.main_pitch = false;
        }
    }
}

/// The same fitted source window as Send uses, in a temporary song on the preview stream.
pub fn audition(s: &Session, source: &Source, settings: Settings) -> Result<Project, String> {
    settings.check()?;
    let source = source.reopen(s)?;
    let mut ch = pl::audio_clip_channel();
    let tempo = settings.tempo.unwrap_or_else(|| s.tempo());
    let ppq = pl::ppq(s);
    let (length, window) = if source.one_shot {
        let seconds = source.frames as f64 / f64::from(source.rate.max(1));
        let ticks = seconds * s.project.tick_tempo(tempo) / 60.0 * f64::from(ppq);
        ch.misc.main_pitch = false;
        ((ticks.ceil() as u32).max(1), None)
    } else {
        let fit = Fit::for_loop(&source, settings, ppq)?;
        fit.apply(&mut ch);
        (fit.length, fit.window)
    };
    ch.sample_path = Some(source.path);
    let mut clip = Clip::new(0, length, 0, ClipSource::Channel(ch.index));
    clip.window = window;
    clip.set_gain(1.0);
    Ok(Project {
        ppq: s.project.ppq, bar: s.project.bar, tempo: Some(tempo), main_pitch: s.project.main_pitch,
        channels: vec![ch], arrangements: vec![Arrangement { clips: vec![clip], ..Default::default() }],
        ..Default::default()
    })
}

/// Placement starts at zero in an empty arrangement and at the song playhead otherwise.
pub fn position(s: &Session) -> u32 {
    if pl::clips(s).is_empty() { 0 } else { s.song_pos }
}

pub fn default_quarters(s: &Session) -> f64 {
    let at = position(s);
    let len = pl::Bars::new(s).lines(at, at.saturating_add(1)).first().map_or(s.project.bar_ticks(), |&(_, _, len)| len);
    f64::from(len) / f64::from(pl::ppq(s))
}

struct Place {
    source: Source,
    track: u16,
    fit: Fit,
}

pub struct Plan {
    position: u32,
    layout: Layout,
    tempo: Option<f64>,
    sources: Vec<Place>,
    one_shots: Vec<Source>,
    companion: Option<(u16, u16, u32)>,
}

impl Plan {
    /// Check the audio and choose unused tracks before editing any project data.
    pub fn prepare(s: &Session, sources: &[Source], settings: Settings) -> Result<Self, String> {
        settings.check()?;
        let layout = settings.layout;
        if sources.is_empty() || sources.len() > MAX_LOOPS {
            return Err(format!("Choose 1–{MAX_LOOPS} local sounds"));
        }
        let loop_count = sources.iter().filter(|source| !source.one_shot).count();
        let needs_pattern = loop_count != sources.len() || layout == Layout::Pattern;
        let empty_tracks: Vec<_> = crate::track_links::new_tracks(s).filter(|&track| {
            !pl::is_group_track(s, track) && pl::track_info(s, track)
                .is_none_or(|info| *info == PlaylistTrack::new(u32::from(track) + 1))
        }).collect();
        let needed = loop_count + usize::from(needs_pattern);
        let tracks = if layout == Layout::Separate {
            empty_tracks.get(..needed)
        } else {
            empty_tracks.windows(needed).find(|run| usize::from(run[needed - 1] - run[0]) == needed - 1)
        }.ok_or("There are not enough unused arranger tracks for this layout")?;
        let first_index = s.project.channels.iter().map(|channel| usize::from(channel.index) + 1).max().unwrap_or(0);
        if first_index + sources.len() > usize::from(u16::MAX) {
            return Err("There are not enough free channel indices for these loops".into());
        }
        let position = position(s);
        let ppq = pl::ppq(s);
        let mut places = Vec::with_capacity(loop_count);
        let mut one_shots = Vec::with_capacity(sources.len() - loop_count);
        for source in sources {
            // Check again in case the selected file disappeared while the dialog was open.
            let source = source.reopen(s)?;
            if source.one_shot {
                one_shots.push(source);
                continue;
            }
            let fit = Fit::for_loop(&source, settings, ppq)?;
            if position.saturating_add(fit.length) > 1 << 30 {
                return Err("Move the playhead earlier to make room for these loops".into());
            }
            places.push(Place { source, track: tracks[places.len()], fit });
        }
        let companion = if needs_pattern {
            let pattern = (1..=patterns::MAX).find(|&n| s.project.pattern(n).is_none()
                && !s.project.arrangements.iter().flat_map(|arr| &arr.clips).any(|clip| clip.source == ClipSource::Pattern(n)))
                .ok_or("There is no free pattern number for the companion clip")?;
            let length = places.iter().map(|p| p.fit.length).max().unwrap_or_else(|| (default_quarters(s) * f64::from(ppq)).round() as u32);
            if position.saturating_add(length) > 1 << 30 {
                return Err("Move the playhead earlier to make room for the pattern".into());
            }
            Some((pattern, tracks[needed - 1], length))
        } else {
            None
        };
        Ok(Self { position, layout, tempo: settings.tempo, sources: places, one_shots, companion })
    }

    /// Commit immediately after `prepare`. Every path is cached and every destination is free.
    pub fn apply(self, s: &mut Session) -> (usize, usize) {
        let counts = (self.sources.len(), self.one_shots.len());
        if let Some(tempo) = self.tempo {
            s.set_tempo(tempo);
        }
        for (n, Place { source, track, fit }) in self.sources.into_iter().enumerate() {
            let clip = pl::add_audio_clip_on(s, &source.path, track, self.position, None, None).expect("prepared loop");
            let channel = s.project.get_mut().channels.last_mut().expect("new audio channel");
            fit.apply(channel);
            let mixer = channel.mixer_track;

            let arr = pl::arr_mut(s);
            arr.clips[clip].length = fit.length;
            arr.clips[clip].window = fit.window;
            let lane = &mut arr.tracks[usize::from(track)];
            lane.name = Some(source.name);
            lane.grouped = self.layout != Layout::Separate && n > 0;
            if mixer > 0 {
                lane.link = TrackLink::audio(mixer);
            }
        }
        if let Some((pattern, track, length)) = self.companion {
            let data = patterns::pat_mut(s, pattern);
            data.name = Some("Loop Starter pattern".into());
            data.length = Some(length);
            add_steps(s, pattern, length, self.one_shots);
            pl::place_in(s, ClipSource::Pattern(pattern), track, self.position, None);
            let lane = &mut pl::arr_mut(s).tracks[usize::from(track)];
            lane.name = Some("Loop Starter pattern".into());
            lane.grouped = self.layout != Layout::Separate && counts.0 > 0;
        }
        s.touched.clips = true;
        counts
    }
}

fn add_steps(s: &mut Session, pattern: u16, length: u32, one_shots: Vec<Source>) {
    let beat = u32::from(s.project.bar().1);
    let step = crate::edit::rack::per_step(s);
    for (i, source) in one_shots.into_iter().enumerate() {
        let project = s.project.get_mut();
        let row = crate::projects::add_channel(project);
        let channel = &mut project.channels[row];
        channel.name = Some(source.name);
        channel.sample_path = Some(source.path);
        channel.misc.main_pitch = false;
        let index = channel.index;
        let (offset, every) = match i % 3 {
            0 => (0, beat),
            1 => (beat, beat * 2),
            _ => (beat / 2, beat),
        };
        let end = length.div_ceil(step);
        for n in (offset.min(end - 1)..end).step_by(every as usize) {
            crate::edit::rack::set_step_in(s, pattern, index, n, true, false);
        }
        s.touched.views.push(crate::session::View::RackAutosize);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use os_engine::{Engine, PlayMode, SampleLibrary};
    use std::path::PathBuf;

    const RATE: u32 = 24_000;

    fn tone(path: &Path, hz: f32, quarters: Option<u32>) {
        let frames = RATE as usize;
        let pcm: Vec<f32> = (0..frames).flat_map(|i| {
            let sample = (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin() * 0.4;
            [sample; 2]
        }).collect();
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo(&mut wav, RATE, &pcm).unwrap();
        if let Some(quarters) = quarters {
            let mut acid = [0u8; 24];
            acid[12..16].copy_from_slice(&quarters.to_le_bytes());
            wav.extend_from_slice(b"acid");
            wav.extend_from_slice(&(acid.len() as u32).to_le_bytes());
            wav.extend(acid);
            let riff_len = (wav.len() - 8) as u32;
            wav[4..8].copy_from_slice(&riff_len.to_le_bytes());
        }
        std::fs::write(path, wav).unwrap();
    }

    fn fixture(test: &str) -> (PathBuf, Session, Vec<Source>) {
        let dir = std::env::temp_dir().join(format!("lemon-loop-starter-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tagged = dir.join("Tagged.wav");
        let untagged = dir.join("Untagged.wav");
        tone(&tagged, 440.0, Some(4));
        tone(&untagged, 660.0, None);
        let p = crate::projects::test_project();
        let s = Session::new(p, crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
        let sounds = [tagged, untagged].map(|p| Source::open(&s, p.to_str().unwrap()).unwrap());
        (dir, s, sounds.into())
    }

    #[test]
    fn local_loops_render_in_pitch_with_native_track_layout_after_reopen() {
        let (dir, mut s, sources) = fixture("render");
        s.project.get_mut().tempo = Some(120.0);
        assert_eq!(s.tempo(), 120.0);
        s.song_pos = 96;
        assert_eq!(position(&s), 0, "an empty arrangement starts at zero");
        let arr = pl::arr_mut(&mut s);
        arr.tracks[0].name = Some("Existing".into());
        arr.clips.push(os_model::Clip::new(0, 96, 0, ClipSource::Pattern(1)));
        assert_eq!(position(&s), 96);
        assert_eq!(default_quarters(&s), 4.0);
        assert_eq!([sources[0].quarters, sources[1].quarters], [Some(4), None]);
        let settings = Settings { fallback_quarters: 3.0, layout: Layout::Pattern, ..Default::default() };
        Plan::prepare(&s, &sources, settings).unwrap().apply(&mut s);
        let path = dir.join("Song.lemon");
        let before = s.project.clone();
        crate::project_io::write_in(&mut s, &path, before, Vec::new(), crate::project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, song, _) = crate::project_io::read(&path).unwrap();
        let arr = song.arrangement().unwrap();
        assert_eq!(arr.tracks[0].name.as_deref(), Some("Existing"));
        assert_eq!(arr.clips.iter().map(|clip| (clip.track, clip.position, clip.length)).collect::<Vec<_>>(),
            [(0, 0, 96), (1, 96, 384), (2, 96, 288), (3, 96, 384)]);
        assert!(!arr.tracks[1].grouped && arr.tracks[2].grouped && arr.tracks[3].grouped);
        assert_eq!(arr.tracks[3].name.as_deref(), Some("Loop Starter pattern"));
        for (n, wanted) in [(1, 440.0), (2, 660.0)] {
            let ClipSource::Channel(channel) = arr.clips[n].source else { panic!("expected audio clip") };
            let model = song.channel(channel).unwrap();
            assert_eq!(Some(model.mixer_track), arr.tracks[n].link.audio_mixer());
            assert_eq!(model.sound.stretch_mode(), os_model::stretch_mode::STRETCH);
            let mut solo = song.clone();
            for ch in &mut solo.channels {
                ch.enabled = ch.index == channel;
            }
            let audio = Engine::new(&solo, &mut SampleLibrary::default(), RATE, PlayMode::Song).render_all(1024);
            // 1.1–1.3 seconds after the clip begins, beyond the source's unstretched duration.
            let range = (RATE as usize * 16 / 10 * 2)..(RATE as usize * 18 / 10 * 2);
            let left: Vec<f32> = audio[range].iter().copied().step_by(2).collect();
            assert!(left.iter().any(|v| v.abs() > 0.05));
            let crossings = left.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
            assert!((crossings as f32 * 5.0 - wanted).abs() < 18.0, "loop {n}: estimated {:.0} Hz", crossings as f32 * 5.0);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_draft_file_keeps_project_untouched_and_odd_meter_sets_fallback() {
        let (dir, mut s, sources) = fixture("missing");
        s.project.get_mut().bar = Some((7, 2));
        assert_eq!(default_quarters(&s), 3.5);
        std::fs::remove_file(dir.join("Untagged.wav")).unwrap();
        let before = s.project.clone();
        let mut settings = Settings { fallback_quarters: 3.5, ..Default::default() };
        assert!(Plan::prepare(&s, &sources, settings).is_err());
        assert_eq!(s.project, before);
        assert!(s.history.steps.is_empty());
        settings.layout = Layout::Separate;
        Plan::prepare(&s, &sources[..1], settings).unwrap().apply(&mut s);
        assert_eq!(pl::clips(&s)[0].length, 384);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn embedded_loop_bounds_match_in_audition_and_saved_arrangement() {
        let (dir, mut s, _) = fixture("region");
        s.set_tempo(120.0);
        let path = dir.join("Region.wav");
        let pcm: Vec<f32> = (0..RATE).flat_map(|i| {
            let hz = if i < RATE / 4 { 220.0 } else if i < RATE * 3 / 4 { 440.0 } else { 880.0 };
            let sample = (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin() * 0.4;
            [sample; 2]
        }).collect();
        let mut wav = Vec::new();
        os_engine::wav::write_f32_stereo(&mut wav, RATE, &pcm).unwrap();
        let mut smpl = [0u8; 60];
        smpl[28..32].copy_from_slice(&1u32.to_le_bytes());
        smpl[44..48].copy_from_slice(&(RATE / 4).to_le_bytes());
        smpl[48..52].copy_from_slice(&(RATE * 3 / 4 - 1).to_le_bytes());
        wav.extend_from_slice(b"smpl");
        wav.extend_from_slice(&(smpl.len() as u32).to_le_bytes());
        wav.extend(smpl);
        let riff_len = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&riff_len.to_le_bytes());
        std::fs::write(&path, wav).unwrap();

        let source = Source::open(&s, path.to_str().unwrap()).unwrap();
        let original = s.project.clone();
        let settings = Settings { layout: Layout::Separate, ..Default::default() };
        let preview = audition(&s, &source, settings).unwrap();
        assert_eq!(s.project, original);
        assert_eq!(preview.arrangement().unwrap().clips[0].window, Some((250.0, 750.0)));
        assert_eq!(preview.arrangement().unwrap().clips[0].length, 384);

        Plan::prepare(&s, &[source], settings).unwrap().apply(&mut s);
        assert!(!pl::fit_audio(&mut s), "native clip fitting agrees with the loop span");
        let saved = dir.join("Trimmed.lemon");
        let before = s.project.clone();
        crate::project_io::write_in(&mut s, &saved, before, Vec::new(), crate::project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, song, _) = crate::project_io::read(&saved).unwrap();
        let clip = &song.arrangement().unwrap().clips[0];
        assert_eq!((clip.length, clip.window), (384, Some((250.0, 750.0))));
        for p in [&preview, &song] {
            let audio = Engine::new(p, &mut SampleLibrary::default(), RATE, PlayMode::Song).render_all(1024);
            for start in [RATE / 6, RATE * 7 / 5] {
                let interval = (start as usize * 2)..((start + RATE / 5) as usize * 2);
                let left: Vec<f32> = audio[interval].iter().copied().step_by(2).collect();
                let crossings = left.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as u32;
                assert!(left.iter().any(|v| v.abs() > 0.04));
                assert!((crossings * 5).abs_diff(440) < 18, "heard {} Hz from the middle of the sample", crossings * 5);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn explicit_source_tempo_and_tagged_root_match_preview_and_saved_audio() {
        let (dir, mut s, mut sources) = fixture("root");
        let path = dir.join("Tagged.wav");
        let mut wav = std::fs::read(&path).unwrap();
        let mut smpl = [0u8; 36];
        smpl[12..16].copy_from_slice(&69u32.to_le_bytes()); // A, the generated 440 Hz source
        wav.extend_from_slice(b"smpl");
        wav.extend_from_slice(&(smpl.len() as u32).to_le_bytes());
        wav.extend(smpl);
        let riff_len = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&riff_len.to_le_bytes());
        std::fs::write(&path, wav).unwrap();
        sources[0] = Source::open(&s, path.to_str().unwrap()).unwrap();
        assert_eq!(sources[0].root, Some(9));
        assert_eq!(sources[0].tempo(&s.project), Some(240.0));
        assert_eq!(sources[1].tempo(&s.project), None);

        // A project transposition should not conflict with the chosen absolute root.
        s.project.get_mut().main_pitch = Some(200);
        let settings = Settings { target_root: Some(11), tempo: sources[0].tempo(&s.project), ..Default::default() };
        let preview = audition(&s, &sources[0], settings).unwrap();
        assert_eq!(s.tempo(), 130.0);
        assert_eq!(preview.tempo, Some(240.0));
        assert_eq!(preview.channels[0].pitch_cents, 200);
        assert!(!preview.channels[0].misc.main_pitch);

        Plan::prepare(&s, &sources, settings).unwrap().apply(&mut s);
        let project = dir.join("Matched.lemon");
        let before = s.project.clone();
        crate::project_io::write_in(&mut s, &project, before, Vec::new(), crate::project_io::WriteKind::Project, &mut |_| {}).0.unwrap();
        let (_, mut song, _) = crate::project_io::read(&project).unwrap();
        assert_eq!(song.tempo, Some(240.0));
        let clips = &song.arrangement().unwrap().clips;
        assert!(clips.iter().all(|clip| clip.length == 384));
        let ClipSource::Channel(tagged) = clips[0].source else { panic!("expected audio clip") };
        let ClipSource::Channel(other) = clips[1].source else { panic!("expected audio clip") };
        assert_eq!(song.channel(tagged).unwrap().pitch_cents, 200);
        assert!(!song.channel(tagged).unwrap().misc.main_pitch);
        assert_eq!(song.channel(other).unwrap().pitch_cents, 0);
        for ch in &mut song.channels {
            ch.enabled = ch.index == tagged;
        }
        for p in [&preview, &song] {
            let audio = Engine::new(p, &mut SampleLibrary::default(), RATE, PlayMode::Song).render_all(1024);
            let left: Vec<f32> = audio[(RATE as usize / 2)..(RATE as usize * 3 / 2)].iter().copied().step_by(2).collect();
            let crossings = left.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as i32;
            assert!((crossings * 2 - 494).abs() < 12, "heard {} Hz after transposing to B", crossings * 2);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_shots_reopen_as_normal_step_notes_with_native_sampler_audio() {
        let (dir, mut s, mut sources) = fixture("steps");
        s.set_tempo(120.0);
        let path = dir.join("Hit.wav");
        let pcm: Vec<f32> = (0..RATE / 25).flat_map(|i| [(i as f32 * 0.08).sin() * 0.4; 2]).collect();
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), RATE, &pcm).unwrap();
        sources[1] = Source { one_shot: true, ..Source::open(&s, path.to_str().unwrap()).unwrap() };
        let settings = Settings::default();
        let preview = audition(&s, &sources[1], settings).unwrap();
        assert_eq!(preview.arrangement().unwrap().clips[0].length, 8, "audition uses its natural duration");
        assert_eq!(preview.channels[0].sound.stretch, [0; 4]);

        assert_eq!(Plan::prepare(&s, &sources, settings).unwrap().apply(&mut s), (1, 1));
        let mut file = os_flp::project::create(&s.project).unwrap();
        os_flp::lemon::to_lemon(&mut file, &[]).unwrap();
        let mut reopened = os_flp::project::load(&os_flp::FlpFile::parse(&file.to_bytes().unwrap()).unwrap()).unwrap();
        let arr = reopened.arrangement().unwrap();
        assert_eq!(arr.clips.len(), 2);
        assert!(arr.tracks[1].grouped);
        let ClipSource::Pattern(pattern) = arr.clips[1].source else { panic!("expected the one-shot pattern") };
        let notes = &reopened.pattern(pattern).unwrap().notes;
        assert_eq!(notes.iter().map(|n| (n.position, n.length)).collect::<Vec<_>>(), [(0, 0), (96, 0), (192, 0), (288, 0)]);
        let shot = notes[0].channel;
        assert_eq!(reopened.channel(shot).unwrap().kind, os_model::ChannelKind::Sampler);
        for channel in &mut reopened.channels {
            channel.enabled = channel.index == shot;
        }
        let audio = Engine::new(&reopened, &mut SampleLibrary::default(), RATE, PlayMode::Song).render_all(1024);
        let peak = |from: u32, to: u32| audio[(from * 2) as usize..(to * 2) as usize].iter().fold(0.0f32, |p, n| p.max(n.abs()));
        assert!(peak(0, RATE / 50) > 0.05);
        assert!(peak(RATE / 6, RATE / 3) < 0.005);
        assert!(peak(RATE / 2, RATE / 2 + RATE / 50) > 0.05);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
