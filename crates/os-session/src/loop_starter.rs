// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Prepare a set of local loops and send it to the arrangement in one edit.

#![allow(deprecated)] // model changes are the app's single project history edit

use std::path::Path;

use os_model::{ClipSource, PlaylistTrack, TrackLink};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    path: String,
    pub name: String,
    pub quarters: Option<u32>,
}

impl Source {
    pub fn open(s: &Session, path: &str) -> Result<Self, String> {
        let path = crate::plugins::resolve_sample(&s.settings, path);
        let disk = Path::new(&path);
        let name = disk.file_stem().map_or_else(|| "Audio loop".into(), |n| n.to_string_lossy().into_owned());
        if !disk.is_file() || !s.samples.wave(&s.settings, &path).is_some_and(|wave| wave.frames > 0) {
            return Err(format!("Could not read {name} as audio"));
        }
        let quarters = os_engine::sample::wav_tags(disk).beats;
        Ok(Self { path, name, quarters })
    }

    pub fn same_file(&self, other: &Self) -> bool {
        self.path == other.path
    }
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
    length: u32,
}

pub struct Plan {
    position: u32,
    layout: Layout,
    sources: Vec<Place>,
    companion: Option<(u16, u16, u32)>,
}

impl Plan {
    /// Check the audio and choose unused tracks before editing any project data.
    pub fn prepare(s: &Session, sources: &[Source], fallback_quarters: f64, layout: Layout) -> Result<Self, String> {
        if sources.is_empty() || sources.len() > MAX_LOOPS {
            return Err(format!("Choose 1–{MAX_LOOPS} local loops"));
        }
        let empty_tracks: Vec<_> = crate::track_links::new_tracks(s).filter(|&track| {
            !pl::is_group_track(s, track) && pl::track_info(s, track)
                .is_none_or(|info| *info == PlaylistTrack::new(u32::from(track) + 1))
        }).collect();
        let needed = sources.len() + usize::from(layout == Layout::Pattern);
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
        let ppq = f64::from(pl::ppq(s));
        let mut places = Vec::with_capacity(sources.len());
        for (source, &track) in sources.iter().zip(tracks) {
            // Check again in case the selected file disappeared while the dialog was open.
            let source = Source::open(s, &source.path)?;
            let quarters = source.quarters.map_or(fallback_quarters, f64::from);
            if !(0.25..=128.0).contains(&quarters) {
                return Err(format!("Use a loop length of 0.25–128 quarter notes for {}", source.name));
            }
            let length = (quarters * ppq).round() as u32;
            if position.saturating_add(length) > 1 << 30 {
                return Err("Move the playhead earlier to make room for these loops".into());
            }
            places.push(Place { source, track, length });
        }
        let companion = if layout == Layout::Pattern {
            let pattern = (1..=patterns::MAX).find(|&n| s.project.pattern(n).is_none()
                && !s.project.arrangements.iter().flat_map(|arr| &arr.clips).any(|clip| clip.source == ClipSource::Pattern(n)))
                .ok_or("There is no free pattern number for the companion clip")?;
            let length = places.iter().map(|p| p.length).max().unwrap_or(1);
            Some((pattern, tracks[needed - 1], length))
        } else {
            None
        };
        Ok(Self { position, layout, sources: places, companion })
    }

    /// Commit immediately after `prepare`. Every path is cached and every destination is free.
    pub fn apply(self, s: &mut Session) -> usize {
        let count = self.sources.len();
        let ppq = f64::from(pl::ppq(s));
        for (n, Place { source, track, length }) in self.sources.into_iter().enumerate() {
            let clip = pl::add_audio_clip_on(s, &source.path, track, self.position, None, None).expect("prepared loop");
            let channel = s.project.get_mut().channels.last_mut().expect("new audio channel");
            channel.sound.stretch[3] = os_model::stretch_mode::STRETCH as u32;
            channel.sound.set_stretch_time(f64::from(length) / ppq);
            let mixer = channel.mixer_track;

            let arr = pl::arr_mut(s);
            arr.clips[clip].length = length;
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
            pl::place_in(s, ClipSource::Pattern(pattern), track, self.position, None);
            let lane = &mut pl::arr_mut(s).tracks[usize::from(track)];
            lane.name = Some("Loop Starter pattern".into());
            lane.grouped = true;
        }
        s.touched.clips = true;
        count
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
        Plan::prepare(&s, &sources, 3.0, Layout::Pattern).unwrap().apply(&mut s);
        let path = dir.join("Song.lemon");
        let before = s.project.clone();
        crate::project_io::write_in(&mut s, &path, before, Vec::new(), &mut |_| {}).0.unwrap();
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
        assert!(Plan::prepare(&s, &sources, 3.5, Layout::Group).is_err());
        assert_eq!(s.project, before);
        assert!(s.history.steps.is_empty());
        Plan::prepare(&s, &sources[..1], 3.5, Layout::Separate).unwrap().apply(&mut s);
        assert_eq!(pl::clips(&s)[0].length, 384);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
