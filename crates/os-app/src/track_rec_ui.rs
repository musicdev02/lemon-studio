// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::track_rec` (step 9: the session's side stays there).

#![allow(unused_imports)]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use crate::app::{App, State};
use crate::session::{Session, View};
use crate::capture::{Recorder, Ring};
use crate::record::Opt;
#[allow(unused_imports)]
use crate::track_rec::*;

/// The file an armed track would record into now (the disk-record button's hint).
pub fn armed_file(s: &State, track: u16) -> String {
    file_name(&crate::backup::project_name(s.session.path.as_deref()), chrono::Local::now().naive_local(), &crate::mixer::name(&s.session, track))
}

impl App {
    /// Every tick: the session's `tick_in` with the song position and the playlist's clip brush.
    pub fn track_rec_tick(&mut self) {
        let (pos, lock) = (self.state.session.song_pos, crate::playlist::brush(&self.state));
        self.host(|ses| tick_in(ses, pos, lock));
    }

    /// Arm selected track(s) / Disarm selected track(s) (the track menu), and the disk-record button: arming turns
    /// Audio on in Record's filter, so the armed tracks record (spec: audio/track-io.md §2.5).
    pub fn arm_tracks(&mut self, tracks: &[u16], on: bool) -> Option<String> {
        // Arming is no undo step (the track is the same armed or not, §1.5).
        crate::control_ui::settle_ids(&mut self.state);
        let ses = &self.state.session;
        let cmds: Vec<_> = tracks
            .iter()
            .filter_map(|&t| crate::mixer::track(ses, t).filter(|m| m.armed != on))
            .map(|m| {
                let mut c = crate::control::command::Command::set_track(m.id.0);
                if let crate::control::command::Command::SetTrack { armed, .. } = &mut c {
                    *armed = Some(on);
                }
                c
            })
            .collect();
        let n = cmds.len();
        if n > 0 {
            let _ = crate::control_ui::run(&mut self.state, cmds);
        }
        self.state.session.dirty = true;
        self.invalidate();
        (on && n > 0 && !Opt::Audio.on(&self.state.session.settings)).then(|| {
            Opt::Audio.toggle(&self.state.session.settings);
            "Recording filter: Audio on (armed tracks record while Record is armed)".to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use os_engine::RecordTap;

    /// Arming turns Audio on; a take of an armed track from Record and Play to Stop becomes a clip at its first tick,
    /// its channel on that track, as "Recorded items" (spec: audio/track-io.md §2.5).
    #[test]
    fn an_armed_track_records_into_the_playlist() {
        let mut app = App::new(None);
        let dir = std::env::temp_dir().join(format!("lemon-armed-track-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut project = crate::projects::test_project();
        project.data_folder = Some(os_model::DataFolder {
            choice: os_model::DataFolder::SPECIFIED,
            folder: dir.to_string_lossy().into_owned(),
        });
        app.state.session.project = crate::locked::Locked::new(project);
        app.state.set_song_mode(true);
        if Opt::Audio.on(&crate::settings_file::store()) {
            Opt::Audio.toggle(&crate::settings_file::store());
        }
        let msg = app.arm_tracks(&[1], true);
        assert!(msg.is_some_and(|m| m.contains("Audio on")) && Opt::Audio.on(&crate::settings_file::store()));
        assert!(app.arm_tracks(&[1], true).is_none(), "already armed: says nothing");
        app.state.session.transport.pretend_at(0.0, true);
        app.track_rec_tick();
        assert!(app.state.session.track_rec.is_none(), "Record is not armed");
        app.state.session.rec.armed = true;
        app.track_rec_tick();
        let takes = app.state.session.track_rec.as_ref().expect("a take").takes.clone();
        takes.push(2, 90, &[0.5; 96]);
        takes.push(1, 96, &vec![0.25; 9600]);
        takes.push(1, 97, &vec![0.25; 9600]);
        let channels = app.state.session.project.channels.len();
        app.state.session.transport.stop();
        for _ in 0..500 {
            app.track_rec_tick();
            if app.state.session.track_rec.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(app.state.session.track_rec.is_none(), "{:?}", app.state.message);
        assert_eq!(app.state.session.project.channels.len(), channels + 1, "{:?}", app.state.message);
        let ch = app.state.session.project.channels.last().unwrap();
        assert_eq!(ch.mixer_track, 1);
        let path = std::path::PathBuf::from(ch.sample_path.clone().unwrap());
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(path.parent(), Some(dir.join("Recorded").as_path()));
        assert!(name.ends_with("_Bus 1.wav"), "{name}");
        let clip = app.state.session.project.arrangement().unwrap().clips.last().unwrap().clone();
        assert_eq!(clip.position, 96);
        assert!(app.state.session.history.entries(&crate::settings_file::store()).iter().any(|e| e.1 == crate::one_click::RECORDED));
        assert_eq!(app.arm_tracks(&[1], false), None);
        assert!(!app.state.session.project.mixer.iter().any(|m| m.armed));
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn mixer_recording_stops_at_disarm_and_stop_before_the_next_ui_tick() {
        use crate::app::Action;
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!("lemon-immediate-mixer-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let project_path = dir.join("Record twice.lemon");
        let mut app = App::new(None);
        let mut project = crate::projects::test_project();
        project.ppq = 96;
        project.tempo = Some(120.0);
        project.data_folder = Some(os_model::DataFolder { choice: os_model::DataFolder::RELATIVE, folder: String::new() });
        app.state.session.project = crate::locked::Locked::new(project);
        app.state.session.path = Some(project_path.clone());
        app.state.set_song_mode(true);
        if Opt::Ask.on(&app.state.session.settings) {
            Opt::Ask.toggle(&app.state.session.settings);
        }
        app.arm_tracks(&[1], true);
        app.state.session.transport.pretend_at(0.0, true);
        app.toggle_record();
        app.track_rec_tick();

        let first = app.state.session.track_rec.as_ref().unwrap().takes.clone();
        first.push(1, 0, &[0.2; 500]);
        first.push(1, 1, &[0.2; 500]);
        app.toggle_record();
        first.push(1, 2, &[0.9; 500]);
        app.state.session.transport.pretend_at(96.0, true);
        app.toggle_record();
        app.track_rec_tick();

        let second = app.state.session.track_rec.as_ref().unwrap().takes.clone();
        second.push(1, 96, &[0.6; 500]);
        second.push(1, 97, &[0.6; 500]);
        app.act(Action::Stop);
        second.push(1, 98, &[0.8; 500]);

        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::track_rec::busy(&app.state.session) && Instant::now() < deadline {
            app.track_rec_tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!crate::track_rec::busy(&app.state.session));
        let snapshots = |ses: &Session| {
            crate::edit::playlist::clips(ses).iter().map(|clip| {
                let os_model::ClipSource::Channel(channel) = clip.source else { panic!("audio clip") };
                let file = ses.project.channel(channel).unwrap().sample_path.as_ref().unwrap();
                let wav = os_engine::sample::load(std::path::Path::new(file)).unwrap();
                (clip.position, clip.timeline_length, wav.left.clone())
            }).collect::<Vec<_>>()
        };
        let takes = snapshots(&app.state.session);
        assert_eq!(takes.iter().map(|(pos, span, audio)| (*pos, *span, audio.len())).collect::<Vec<_>>(),
            [(0, Some(2), 500), (96, Some(2), 500)], "no frames after disarm or Stop");
        assert!(takes[0].2.iter().all(|&sample| sample == 0.2));
        assert!(takes[1].2.iter().all(|&sample| sample == 0.6));
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some(crate::one_click::RECORDED));
        assert_eq!(snapshots(&app.state.session), takes[..1]);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some(crate::one_click::RECORDED));
        crate::project_io::save(&mut app.state.session, &project_path).0.unwrap();
        let mut reopened = App::new(None);
        crate::project_io::open_headless(&mut reopened.state.session, &project_path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while reopened.state.session.loading.is_some() && Instant::now() < deadline {
            crate::project_io::host_tick(&mut reopened.state.session);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(reopened.state.session.loading.is_none());
        assert_eq!(snapshots(&reopened.state.session), takes);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn closing_waits_for_both_canceled_mixer_recording_wavs() {
        use std::time::{Duration, Instant};

        for reopen in [false, true] {
            let dir = std::env::temp_dir().join(format!("lemon-cancel-mixer-{}-{reopen}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("Before recording.lemon");
            let mut app = App::new(None);
            let mut project = crate::projects::test_project();
            project.ppq = 96;
            project.tempo = Some(120.0);
            project.data_folder = Some(os_model::DataFolder { choice: os_model::DataFolder::RELATIVE, folder: String::new() });
            project.mixer[1].name = Some("Lead".into());
            project.mixer[2].name = Some("Room".into());
            app.state.session.project = crate::locked::Locked::new(project);
            app.state.set_song_mode(true);
            app.arm_tracks(&[1, 2], true);
            crate::project_io::save(&mut app.state.session, &path).0.unwrap();
            let channels = app.state.session.project.channels.len();
            let history = app.state.session.history.done();
            app.state.session.transport.pretend_at(0.0, true);
            app.state.session.rec.armed = true;
            app.track_rec_tick();
            let tap = app.state.session.track_rec.as_ref().unwrap().takes.clone();
            let lead = [0.2, -0.4].repeat(250);
            let room = [0.3, 0.1].repeat(250);
            for tick in 0..16 {
                tap.push(1, tick, &lead);
                tap.push(2, tick, &room);
            }
            assert!(app.cancel_recording().contains("Captured audio is kept"));
            // A logical take canceled while two writers were active cannot appear in a reopened project.
            if reopen {
                crate::project_io::open_headless(&mut app.state.session, &path).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while app.state.session.loading.is_some() && Instant::now() < deadline {
                    crate::project_io::host_tick(&mut app.state.session);
                    std::thread::sleep(Duration::from_millis(2));
                }
                assert!(app.state.session.loading.is_none());
            }
            app.ask_discard("closing", crate::dialog::Next::Close);
            assert!(!app.want_exit, "closing must wait for every canceled mixer writer");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !app.want_exit && Instant::now() < deadline {
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(app.want_exit);

            let session = &app.state.session;
            assert!(!crate::track_rec::busy(session));
            assert_eq!(session.project.channels.len(), channels);
            assert!(crate::playlist::clips(session).is_empty());
            assert_eq!(session.history.done(), history);
            let files: Vec<_> = std::fs::read_dir(dir.join("Recorded")).unwrap().map(|entry| entry.unwrap().path()).collect();
            assert_eq!(files.len(), 2, "both tracks finished and no part files remain");
            for (leaf, left, right) in [("_Lead.wav", 0.2, -0.4), ("_Room.wav", 0.3, 0.1)] {
                let source = files.iter().find(|path| path.file_name().unwrap().to_str().unwrap().ends_with(leaf)).unwrap();
                let pcm = os_engine::sample::load(source).unwrap();
                assert_eq!(pcm.frames(), 4000);
                assert!(pcm.left.iter().all(|&v| v == left));
                assert!(pcm.right.iter().all(|&v| v == right));
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_new_mixer_take_starts_before_the_previous_files_are_ready() {
        let mut app = App::new(None);
        app.state.set_song_mode(true);
        app.arm_tracks(&[1], true);
        app.state.session.rec.armed = true;
        app.state.session.transport.pretend_at(96.0, true);
        app.track_rec_tick();
        let channels = app.state.session.project.channels.len();
        let first = app.state.session.track_rec.as_ref().unwrap().takes.clone();
        first.push(1, 96, &[0.1; 2400]);

        let s = &mut app.state.session;
        s.transport.stop();
        crate::track_rec::prepare(s, 0);
        let second = s.track_rec.as_ref().unwrap().takes.clone();
        assert!(!Arc::ptr_eq(&first, &second));
        s.transport.pretend_at(0.0, true);
        first.push(1, 97, &[0.2; 2400]);
        second.push(1, 0, &[0.3; 2400]);
        app.track_rec_tick();
        assert_eq!(app.state.session.project.channels.len(), channels, "the earlier audio stays off the live mixer");

        app.state.session.transport.stop();
        for _ in 0..500 {
            app.track_rec_tick();
            if !crate::track_rec::busy(&app.state.session) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!crate::track_rec::busy(&app.state.session));
        let s = &app.state.session;
        let clips = crate::playlist::clips(s);
        assert_eq!(clips.iter().map(|clip| clip.position).collect::<Vec<_>>(), [96, 0]);
        assert_eq!(s.project.channels.len(), channels + 2);
        for (channel, expected) in s.project.channels[channels..].iter().zip([0.1_f32, 0.3]) {
            let path = channel.sample_path.as_ref().unwrap();
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(bytes.len(), 44 + 2400 * 4);
            assert_eq!(&bytes[44..48], &expected.to_le_bytes());
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn looping_audio_recording_places_alternate_takes_with_undo_and_redo() {
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        app.state.set_song_mode(true);
        app.arm_tracks(&[2], true);
        let settings = &app.state.session.settings;
        if !Opt::Loop.on(settings) {
            Opt::Loop.toggle(settings);
        }
        app.state.session.transport.pretend_at(96.0, true);
        app.state.session.rec.armed = true;
        app.track_rec_tick();
        let takes = app.state.session.track_rec.as_ref().unwrap().takes.clone();
        for (tick, value) in [(96, 0.1), (97, 0.1), (96, 0.2), (97, 0.2), (96, 0.3)] {
            takes.push(2, tick, &vec![value; 2400]);
        }
        let channels = app.state.session.project.channels.len();
        app.state.session.transport.stop();
        for _ in 0..500 {
            app.track_rec_tick();
            if app.state.session.track_rec.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let clips = crate::playlist::clips(&app.state.session);
        let clips = &clips[clips.len() - 3..];
        assert!(clips.iter().all(|clip| clip.position == 96));
        assert!(clips.windows(2).all(|c| c[0].track < c[1].track));
        assert_eq!(clips.iter().map(|clip| clip.muted).collect::<Vec<_>>(), [true, false, true]);
        let take = clips[0].recording.unwrap();
        let index = crate::playlist::clips(&app.state.session).len() - 3;
        let menu = crate::playlist::clip_menu(&app.state, index, 0.0, 0.0);
        let choose = menu.items.iter().find(|item| item.label == "Recording takes").unwrap();
        assert_eq!(choose.children[0].cmd, crate::playlist::Cmd::ClipRecordingTake(take));
        let paths: Vec<_> = app.state.session.project.channels[channels..].iter().filter_map(|c| c.sample_path.clone()).collect();
        assert_eq!(paths.len(), 3);
        for (path, value) in paths.iter().zip([0.1f32, 0.2, 0.3]) {
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(&bytes[44..48], &value.to_le_bytes());
        }
        crate::playlist::run(&mut app, choose.children[0].cmd.clone());
        assert!(crate::playlist::clips(&app.state.session).iter().any(|c| c.recording == Some(take) && !c.muted));
        assert!(crate::history_ui::undo(&mut app.state).is_some());
        assert!(crate::playlist::clips(&app.state.session).iter().any(|c| c.recording == Some(take) && c.muted));
        assert!(crate::history_ui::undo(&mut app.state).is_some());
        assert_eq!(app.state.session.project.channels.len(), channels);
        assert!(paths.iter().all(|p| !std::path::Path::new(p).exists()), "undo moves new unreferenced takes to the recording trash");
        assert!(crate::history_ui::redo(&mut app.state).is_some());
        assert_eq!(app.state.session.project.channels.len(), channels + 3);
        let project = std::env::temp_dir().join(format!("lemon_saved_takes_{}.lemon", std::process::id()));
        app.save_to(project.clone());
        assert!(project.is_file());
        assert!(crate::history_ui::undo(&mut app.state).is_some());
        assert!(paths.iter().all(|p| std::path::Path::new(p).is_file()), "saved projects still need these WAVs");
        std::fs::remove_file(project).unwrap();
        for path in paths {
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn recording_take_comp_reopens_with_the_captured_tempo_offsets() {
        use crate::playlist as pl;
        use os_model::{AutoMode, AutoPoint, Clip, ClipSource, DataFolder, target};
        const RATE: u32 = 48_000;
        let dir = std::env::temp_dir().join(format!("lemon-tempo-comp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Tempo comp.lemon");
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
        app.state.session.path = Some(path.clone());
        app.state.session.project.get_mut().data_folder = Some(DataFolder { choice: DataFolder::RELATIVE, folder: String::new() });
        app.state.set_song_mode(true);
        app.state.set_tempo(120.0);
        let tempo = pl::create_automation(&mut app.state, target::TEMPO, "Tempo", pl::tempo_value(120.0));
        let project = app.state.session.project.get_mut();
        let points = &mut project.automations.iter_mut().find(|a| a.channel == tempo).unwrap().points;
        *points = vec![
            AutoPoint::new(0.0, pl::tempo_value(120.0)),
            AutoPoint { mode: AutoMode::Hold, ..AutoPoint::new(1.0, pl::tempo_value(240.0)) },
            AutoPoint::new(2.0, pl::tempo_value(240.0)),
        ];
        project.arrangement_mut().unwrap().clips.iter_mut().find(|c| c.source == ClipSource::Channel(tempo)).unwrap().length = 192;
        app.arm_tracks(&[2], true);
        let settings = &app.state.session.settings;
        if !Opt::Loop.on(settings) {
            Opt::Loop.toggle(settings);
        }
        app.state.session.transport.pretend_at(0.0, true);
        app.state.session.rec.armed = true;
        app.track_rec_tick();
        let takes = app.state.session.track_rec.as_ref().unwrap().takes.clone();
        let mut record_project = crate::rack::play_project(&app.state);
        let source = record_project.channels.len() as u16;
        let mut source_channel = pl::audio_clip_channel();
        source_channel.index = source;
        source_channel.mixer_track = 2;
        record_project.channels.push(source_channel);
        record_project.arrangement_mut().unwrap().clips.push(Clip::new(0, 192, 8, ClipSource::Channel(source)));
        let mut split_frames = Vec::new();
        for (pass, base) in [0.1, 0.5].into_iter().enumerate() {
            let probe = dir.join(format!("Rehearsal {pass}.wav"));
            let waveform: Vec<_> = (0..RATE).flat_map(|i| [base + i as f32 / 120_000.0; 2]).collect();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&probe).unwrap(), RATE, &waveform).unwrap();
            record_project.channels[usize::from(source)].sample_path = Some(probe.to_string_lossy().into_owned());
            let mut engine = os_engine::Engine::new(&record_project, &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.set_span(0, 192);
            engine.set_record_tap(Some(takes.clone()));
            for i in 0..192 {
                let (_, tick, frame, _, _) = engine.next_tick().unwrap();
                assert_eq!(tick, f64::from(i));
                if pass == 0 {
                    split_frames.push(frame as usize);
                }
            }
        }
        drop(takes);
        app.state.session.transport.stop();
        for _ in 0..500 {
            app.track_rec_tick();
            if !crate::track_rec::busy(&app.state.session) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!crate::track_rec::busy(&app.state.session));
        let lane = |number| *pl::clips(&app.state.session).iter().find(|c| c.recording.is_some_and(|r| r.lane == number)).unwrap();
        let donor = lane(1);
        assert_eq!((donor.position, donor.length, donor.muted), (0, 192, true));
        let load = |clip: Clip| {
            let ClipSource::Channel(channel) = clip.source else { panic!("recorded audio channel") };
            let recorded = app.state.session.project.channel(channel).unwrap().sample_path.as_ref().unwrap();
            os_engine::sample::load(std::path::Path::new(recorded)).unwrap()
        };
        let captured = load(donor);
        let other = load(lane(2));
        let start = split_frames[96];
        let end = split_frames[144];
        assert!(start > captured.frames() / 2 + 3000, "true tempo boundary {start}, window would interpolate from {}", captured.frames() / 2);
        assert!((captured.left[start + 32] - 0.3).abs() < 0.01, "the captured source contains the ramp");
        crate::project_io::save(&mut app.state.session, &path).0.unwrap();

        let open = || {
            let mut reopened = App::new(None);
            crate::project_io::open_headless(&mut reopened.state.session, &path).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while reopened.state.session.loading.is_some() && std::time::Instant::now() < deadline {
                crate::project_io::host_tick(&mut reopened.state.session);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(reopened.state.session.loading.is_none());
            reopened
        };
        let mut reopened = open();
        let index = pl::clips(&reopened.state.session).iter().position(|c| c.id.0 == donor.id.0).unwrap();
        reopened.state.playlist.range = Some((96, 144));
        let menu = pl::clip_menu(&reopened.state, index, 0.0, 0.0);
        let choice = menu.items.into_iter().find(|item| item.enabled && item.label == "Use take in time selection").unwrap();
        assert!(pl::run(&mut reopened, choice.cmd).unwrap().contains("promoted"));
        let promoted = pl::clips(&reopened.state.session).iter().find(|c| c.recording == donor.recording && !c.muted).unwrap();
        assert_eq!(promoted.window, Some((start as f64 * 1000.0 / f64::from(RATE), end as f64 * 1000.0 / f64::from(RATE))));
        let render = |app: &App| {
            let mut engine = os_engine::Engine::new(&crate::rack::play_project(&app.state), &mut os_engine::SampleLibrary::default(), RATE, os_engine::PlayMode::Song);
            engine.render_all(256)
        };
        let rendered = render(&reopened);
        for at in [start + 32, start + 1500, end - 32] {
            assert!((rendered[at * 2] - captured.left[at]).abs() < 1e-4, "comp audio at frame {at}");
        }
        assert!((rendered[(end + 32) * 2] - other.left[end + 32]).abs() < 1e-4, "the next fragment also keeps the correct source offset");
        crate::project_io::save(&mut reopened.state.session, &path).0.unwrap();
        assert_eq!(render(&open()), rendered, "the saved comp keeps the same samples");
        std::fs::remove_dir_all(dir).unwrap();
    }

}
