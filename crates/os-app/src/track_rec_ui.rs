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
        app.state.session.project = crate::locked::Locked::new(crate::projects::test_project());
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
        assert!(path.parent().unwrap().ends_with("Recorded") && name.ends_with("_Bus 1.wav"), "{name}");
        let clip = app.state.session.project.arrangement().unwrap().clips.last().unwrap().clone();
        assert_eq!(clip.position, 96);
        assert!(app.state.session.history.entries(&crate::settings_file::store()).iter().any(|e| e.1 == crate::one_click::RECORDED));
        assert_eq!(app.arm_tracks(&[1], false), None);
        assert!(!app.state.session.project.mixer.iter().any(|m| m.armed));
        let _ = std::fs::remove_file(&path);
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
        let menu = crate::playlist::clip_menu(&app.state.session, index, 0.0, 0.0);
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

}
