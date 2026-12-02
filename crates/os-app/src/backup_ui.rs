// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::backup` (step 9: the session's side stays there).

#![allow(unused_imports)]
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use chrono::{Datelike, NaiveDateTime, Timelike};
use os_model::Project; // This code is a part of L e m o n S t u d i o.
use crate::app::App;
use crate::dialog::{Answer, Kind, Msg, Reply, Then, spans};
use crate::prefs;
#[allow(unused_imports)]
use crate::backup::*;

impl App {
    /// The Autosave timer (spec: ui/settings-choices.md "Backup files"): when it runs out, a project changed since it was
    /// saved and since its last backup is backed up (`write_backup`).
    pub fn backup_tick(&mut self, now: Instant) {
        if !due(&self.state.session.settings, &mut self.state.session.backup, now) {
            return;
        }
        if self.changed_since_backup() {
            match self.write_backup(chrono::Local::now().naive_local()) {
                // A project loading or an export rendering: at a later tick.
                None => return,
                Some(Err(e)) => {
                    self.state.message = Some(format!("Backup failed: {e}"));
                    self.invalidate();
                }
                Some(Ok(_)) => {}
            }
        }
        rearm(&mut self.state.session.backup, now);
    }

    /// Whether the project changed since it was last backed up, and since it was last saved (or opened, or created).
    pub fn changed_since_backup(&self) -> bool {
        let s = &self.state;
        let project = s.piano_dlg.committed_project(&s.session.project);
        changed_since_project(&s.session, self.unsaved_project(&project), &project)
    }

    /// Writes a backup of the project as it is now, named for local time `t`, then deletes its oldest autosaves beyond
    /// Maximum (`prefs::BACKUP_MAXIMUM`). Returns this session's file for the minute, or None while the project
    /// cannot be written now.
    pub fn write_backup(&mut self, t: NaiveDateTime) -> Option<Result<PathBuf, String>> {
        let (target, mut snap) = match place(&self.state.session, t) {
            Ok(Place::Write(target, snap)) => (target, snap),
            Ok(Place::Done(target)) => return Some(Ok(target)),
            Err(e) => return Some(Err(e)),
        };
        let done = target.publish(|path| self.write_copy(path, &mut |_| {}, crate::project_io::WriteKind::Backup))?;
        if let Ok(target) = &done {
            if let Some(mut pattern) = self.state.piano_dlg.committed_pattern(&snap.0) {
                pattern.swap(&mut snap.0);
            }
            if let Err(error) = wrote(&mut self.state.session, target, snap) {
                self.state.message = Some(recovery_error(&error));
            }
        }
        Some(done)
    }

    /// Offers a readable autosave from an interrupted run when no project was supplied at launch.
    pub fn offer_crash_recovery(&mut self) -> bool {
        let Some(snapshot) = recovery::pending().into_iter().find_map(recovery::Snapshot::readable) else {
            return false;
        };
        let name = snapshot.project().and_then(Path::file_name)
            .map_or_else(|| "an untitled project".into(), |n| n.to_string_lossy());
        let filename = snapshot.backup().file_name().unwrap_or(snapshot.backup().as_os_str()).to_string_lossy();
        let warning = if snapshot.is_fallback() { "The latest autosave could not be opened.\n\n" } else { "" };
        let text = spans(&[warning, "Recover the autosave of ", &name, " from the interrupted session?\n\n", &filename]);
        self.show_msg(Msg::new(Kind::Question, "Recover autosave", text, &[Answer::Yes, Answer::No], Then::CrashRecovery(snapshot))
            .labelled(&["Recover autosave", "Dismiss"]));
        true
    }

    pub(crate) fn finish_crash_recovery(&mut self, snapshot: recovery::Snapshot, reply: &Reply) {
        match reply {
            Reply::Button(Answer::Yes) => {
                let lock = match snapshot.claim() {
                    Ok(lock) => lock,
                    Err(error) => {
                        self.tell(Kind::Warning, "Recover autosave", spans(&[&format!("Could not claim the recovery record ({error})")]));
                        return;
                    }
                };
                let origin = crate::app::ProjectOrigin::Backup(snapshot.project().map(Path::to_path_buf));
                if self.open_project_file(snapshot.backup(), origin) {
                    self.state.session.saved.1 = f64::NAN;
                    recovery::adopt(&mut self.state.session, lock);
                    self.state.message = Some("Recovered the autosave".into());
                }
            }
            Reply::Button(Answer::No) => {
                if let Err(error) = recovery::dismiss(&snapshot) {
                    self.tell(Kind::Warning, "Recover autosave", spans(&[&format!("Could not dismiss the recovery record ({error})")]));
                } else {
                    self.startup_form();
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Action;
    use crate::views::settings::{self, SAct};

    fn at(m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, m, d).unwrap().and_hms_opt(h, min, 30).unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).map(|r| r.flatten().filter_map(|e| e.file_name().into_string().ok()).collect()).unwrap_or_default();
        v.sort();
        v
    }

    /// A fresh folder for this test's backups (this thread's `folder`).
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("os_backup_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        TEST_DIR.with(|d| *d.borrow_mut() = Some(dir.clone()));
        dir
    }

    /// After the interval, a changed project is backed up once; unchanged or just saved, it is not. A backup is not a
    /// save: the project keeps its name, its unsaved changes and the message.
    #[test]
    fn autosave_writes_changed_projects() {
        let root = scratch("timer");
        let mut app = App::new(None);
        let dir = snapshot_folder(&app.state.session).unwrap();
        prefs::set_choice(&prefs::AUTOSAVE, 5);
        let t0 = Instant::now();
        let minute = Duration::from_secs(61);
        app.backup_tick(t0);
        app.backup_tick(t0 + minute);
        assert!(names(&dir).is_empty(), "nothing changed");
        app.state.set_tempo(app.state.tempo() + 7.0);
        app.state.message = Some("hello".into());
        app.backup_tick(t0 + minute + Duration::from_secs(30));
        assert!(names(&dir).is_empty(), "the interval runs on");
        app.backup_tick(t0 + 2 * minute);
        let files = names(&dir);
        assert_eq!(files.len(), 1, "{files:?}");
        assert!(autosaved_at(&files[0], "untitled").is_some(), "{files:?}");
        assert!(app.unsaved() && app.state.session.path.is_none() && app.state.message.as_deref() == Some("hello"), "a copy, not a save");
        let opened = App::new(Some(dir.join(&files[0])));
        assert_eq!(opened.state.tempo(), app.state.tempo(), "the backup holds the change");
        // Backed up already: the next interval writes nothing.
        assert!(!app.changed_since_backup());
        app.backup_tick(t0 + 3 * minute);
        assert_eq!(names(&dir).len(), 1);
        // Never: no timer.
        prefs::set_choice(&prefs::AUTOSAVE, 0);
        app.state.set_tempo(app.state.tempo() + 1.0);
        app.backup_tick(t0 + 4 * minute);
        app.backup_tick(t0 + 9 * minute);
        assert_eq!(names(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn another_hosted_edit_with_undo_disabled_updates_the_recovery_snapshot() {
        let root = scratch("hosted-edits");
        std::fs::create_dir_all(&root).unwrap();
        let project = root.join("Song.lemon");
        let mut app = App::new(None);
        assert!(app.save_to_result(project.clone()));
        let original = std::fs::read(&project).unwrap();
        let undo = prefs::check(&prefs::UNDO_KNOB_TWEAKS);
        let interval = app.state.session.settings.index(&prefs::AUTOSAVE);
        prefs::set_check(&prefs::UNDO_KNOB_TWEAKS, false);
        prefs::set_choice(&prefs::AUTOSAVE, 5);
        let steps = app.state.session.history.changes();

        crate::control::param_edit(&mut app.state.session, 1, &[(1, 0.65)], false);
        let previous = (chrono::Local::now() - chrono::Duration::minutes(2)).naive_local();
        let first = app.write_backup(previous).unwrap().unwrap();
        let first_bytes = std::fs::read(&first).unwrap();
        assert!(!app.changed_since_backup());
        let now = Instant::now();
        app.backup_tick(now);
        crate::control::param_edit(&mut app.state.session, 1, &[(1, 0.70)], false);
        assert!(app.changed_since_backup());
        app.backup_tick(now + Duration::from_secs(61));
        assert!(!app.changed_since_backup());
        assert_eq!(app.state.session.history.changes(), steps);
        assert_eq!(std::fs::read(&first).unwrap(), first_bytes);
        assert_eq!(std::fs::read(&project).unwrap(), original);
        prefs::set_choice(&prefs::AUTOSAVE, interval);
        prefs::set_check(&prefs::UNDO_KNOB_TWEAKS, undo);
        recovery::simulate_interruption(&mut app.state.session);
        drop(app);

        let pending = recovery::pending();
        assert_eq!(pending.len(), 1);
        assert_ne!(pending[0].backup(), first);
        assert_eq!(pending[0].project(), Some(project.as_path()));
        assert!(pending[0].clone().readable().is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_interrupted_named_autosave_can_be_recovered_without_overwriting_the_project() {
        let root = scratch("startup-recovery");
        std::fs::create_dir_all(&root).unwrap();
        let project = root.join("Song.lemon");
        let mut running = App::new(None);
        running.save_to(project.clone());
        let saved = std::fs::read(&project).unwrap();
        running.state.set_tempo(151.0);
        let backup = running.write_backup(at(11, 5, 11, 0)).unwrap().unwrap();
        let mut restarted = App::new(None);
        assert!(!restarted.offer_crash_recovery(), "a live copy is not recoverable");
        recovery::simulate_interruption(&mut running.state.session);
        drop(running);

        assert!(restarted.offer_crash_recovery());
        assert!(restarted.modal_open());
        restarted.dialog_click(crate::dialog::DHit::Button(0));
        assert!(!restarted.modal_open());
        assert_eq!(restarted.state.session.path.as_deref(), Some(project.as_path()));
        assert_eq!(restarted.state.tempo(), 151.0);
        assert!(restarted.unsaved());
        assert_eq!(std::fs::read(&project).unwrap(), saved);
        assert!(backup.is_file());
        assert!(recovery::pending().is_empty(), "the restored copy is claimed");
        restarted.save_to(project.clone());
        assert!(!restarted.unsaved());
        assert!(recovery::pending().is_empty(), "saving completes recovery");
        assert!(backup.is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn startup_recovers_previous_autosave_audio_when_its_latest_snapshot_is_corrupt() {
        let root = scratch("startup-fallback");
        let media = root.join("Audio");
        std::fs::create_dir_all(&media).unwrap();
        let original = root.join("Song.lemon");
        let mut running = App::new(None);
        assert!(running.save_to_result(original.clone()));
        let original_bytes = std::fs::read(&original).unwrap();
        let first_row = running.state.session.project.channels.len();
        let add_take = |app: &mut App, name: &str, audio: f32| {
            let path = media.join(name);
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), 44100, &[audio; 512]).unwrap();
            crate::control::command::Command::AddAudioClip {
                path: path.to_str().unwrap().into(), track: 1, position: 0, mixer: None,
            }.apply(&mut app.state.session).unwrap();
        };
        add_take(&mut running, "Older.wav", 0.25);
        let first = running.write_backup(at(11, 5, 11, 0)).unwrap().unwrap();
        let first_bytes = std::fs::read(&first).unwrap();
        let data = root.join("New data folder");
        std::fs::create_dir(&data).unwrap();
        running.set_data_folder(&data);
        add_take(&mut running, "Newer.wav", -0.25);
        let latest = running.write_backup(at(11, 5, 11, 1)).unwrap().unwrap();
        assert_ne!(first.parent(), latest.parent());
        std::fs::write(&latest, b"broken autosave").unwrap();
        recovery::simulate_interruption(&mut running.state.session);
        drop(running);

        let mut restarted = App::new(None);
        assert!(restarted.offer_crash_recovery(), "the readable older snapshot is still available");
        assert!(restarted.state.dialogs.last().is_some_and(|d| matches!(&d.body, crate::dialog::Body::Msg(m)
            if m.plain().contains("The latest autosave could not be opened"))));
        restarted.dialog_click(crate::dialog::DHit::Button(0));
        assert_eq!(restarted.state.session.path.as_deref(), Some(original.as_path()));
        assert_eq!(restarted.state.session.project.channels.len(), first_row + 1);
        let stored = restarted.state.session.project.channels[first_row].sample_path.as_deref().unwrap();
        let resolved = crate::plugins::resolve_sample(&restarted.state.session.settings, stored);
        assert_eq!(os_engine::sample::load_shared(Path::new(&resolved)).unwrap().left[0], 0.25);
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
        assert_eq!(std::fs::read(&first).unwrap(), first_bytes);
        assert!(restarted.unsaved());
        assert!(recovery::pending().is_empty(), "startup claimed the original journal");
        let mut other = App::new(None);
        other.state.set_tempo(125.0);
        let unrelated = other.write_backup(at(11, 5, 11, 2)).unwrap().unwrap();
        recovery::simulate_interruption(&mut other.state.session);
        drop(other);
        let pending = recovery::pending();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].backup(), unrelated);
        assert!(restarted.save_to_result(original));
        assert_eq!(recovery::pending(), pending, "Save dismissed only the claimed journal");
        assert_eq!(std::fs::read(&latest).unwrap(), b"broken autosave");
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn untitled_sessions_have_distinct_snapshots_and_clean_shutdown_dismisses_its_offer() {
        let root = scratch("startup-untitled");
        let mut left = App::new(None);
        let mut right = App::new(None);
        left.state.set_tempo(103.0);
        right.state.set_tempo(186.0);
        let minute = at(11, 5, 11, 0);
        let first = left.write_backup(minute).unwrap().unwrap();
        let second = right.write_backup(minute).unwrap().unwrap();
        assert_ne!(first, second);
        drop(right);
        assert!(recovery::pending().is_empty());
        recovery::simulate_interruption(&mut left.state.session);
        drop(left);

        let mut app = App::new(None);
        assert!(app.offer_crash_recovery());
        app.dialog_click(crate::dialog::DHit::Button(0));
        assert_eq!(app.state.tempo(), 103.0);
        assert!(app.state.session.path.is_none() && app.unsaved());
        drop(app);
        assert!(recovery::pending().is_empty());
        assert!(first.is_file() && second.is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Backups are named for their time; past Maximum the oldest go. Saving over a file keeps the old one.
    #[test]
    fn backups_and_overwritten_copies() {
        let root = scratch("files");
        let mut app = App::new(None);
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let song = work.join("song.flp");
        app.save_to(song.clone());
        assert!(song.is_file());
        assert_eq!(names(&root), ["work"], "a new file: nothing saved over");
        let dir = project_folder(&root, &song);
        app.state.set_tempo(99.0);
        app.save_to(song.clone());
        let over: Vec<String> = names(&dir).into_iter().filter(|n| n.starts_with("song (overwritten on ")).collect();
        assert_eq!(over.len(), 1, "{:?}", names(&dir));
        assert_ne!(std::fs::read(dir.join(&over[0])).unwrap(), std::fs::read(&song).unwrap(), "the file as it was");
        // Autosaves of "song", newest kept: 100 by default, here 5.
        assert_eq!(prefs::number(&prefs::BACKUP_MAXIMUM), 100);
        prefs::set_number(&prefs::BACKUP_MAXIMUM, 5);
        for i in 0..7 {
            app.state.set_tempo(100.0 + f64::from(i));
            let t = at(10, 1 + i / 60, 12, i % 60);
            assert_eq!(app.write_backup(t), Some(Ok(dir.join(file_name("song", "autosaved", t)))));
        }
        let auto: Vec<String> = names(&dir).into_iter().filter(|n| autosaved_at(n, "song").is_some()).collect();
        assert_eq!(auto.len(), 5);
        assert!(!auto.contains(&file_name("song", "autosaved", at(10, 1, 12, 0))) && !auto.contains(&file_name("song", "autosaved", at(10, 1, 12, 1))));
        assert!(auto.contains(&file_name("song", "autosaved", at(10, 1, 12, 6))), "the newest");
        // Lowered, nothing goes until the next backup.
        prefs::set_number(&prefs::BACKUP_MAXIMUM, 2);
        assert_eq!(names(&dir).into_iter().filter(|n| autosaved_at(n, "song").is_some()).count(), 5);
        app.state.set_tempo(1.0);
        app.write_backup(at(10, 1, 13, 0)).unwrap().unwrap();
        let auto: Vec<String> = names(&dir).into_iter().filter(|n| autosaved_at(n, "song").is_some()).collect();
        assert_eq!(auto, [file_name("song", "autosaved", at(10, 1, 12, 6)), file_name("song", "autosaved", at(10, 1, 13, 0))]);
        prefs::set_number(&prefs::BACKUP_MAXIMUM, prefs::BACKUP_MAXIMUM.default);
        assert_eq!(app.state.session.path.as_deref(), Some(song.as_path()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn same_named_projects_keep_distinct_backups_and_retention() {
        let dir = scratch("collision");
        let left_path = dir.join("one/Song.lemon");
        let right_path = dir.join("two/Song.lemon");
        for path in [&left_path, &right_path] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        let mut left = App::new(None);
        let mut right = App::new(None);
        left.state.set_tempo(101.0);
        right.state.set_tempo(202.0);
        left.save_to(left_path.clone());
        right.save_to(right_path.clone());
        left.state.set_tempo(111.0);
        right.state.set_tempo(212.0);
        let same_minute = at(8, 15, 20, 1);
        let first = left.write_backup(same_minute).unwrap().unwrap();
        let second = right.write_backup(same_minute).unwrap().unwrap();
        let tempo = |path: &Path| crate::project_io::read(path).unwrap().1.tempo;
        assert_ne!(first, second);
        assert_eq!((tempo(&first), tempo(&second)), (Some(111.0), Some(212.0)));

        left.save_to(left_path.clone());
        right.save_to(right_path.clone());
        let overwritten = |dir: &Path| {
            let file = names(dir).into_iter().find(|n| n.starts_with("Song (overwritten on ")).unwrap();
            tempo(&dir.join(file))
        };
        assert_eq!((overwritten(first.parent().unwrap()), overwritten(second.parent().unwrap())), (Some(101.0), Some(202.0)));
        prefs::set_number(&prefs::BACKUP_MAXIMUM, 1);
        right.state.set_tempo(222.0);
        let followup = right.write_backup(at(12, 31, 23, 59)).unwrap().unwrap();
        assert!(!second.exists());
        assert!(first.is_file());
        assert_eq!(tempo(&followup), Some(222.0));
        right.revert_to_backup();
        assert_eq!(right.state.tempo(), 222.0);
        assert_eq!(right.state.session.path.as_deref(), Some(right_path.as_path()));
        prefs::set_number(&prefs::BACKUP_MAXIMUM, prefs::BACKUP_MAXIMUM.default);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_windows_autosaving_one_project_keep_independent_recovery_audio() {
        let root = scratch("two-copies");
        std::fs::create_dir_all(&root).unwrap();
        let project = root.join("Song.lemon");
        let mut first = App::new(None);
        assert!(first.save_to_result(project.clone()));
        let original = std::fs::read(&project).unwrap();
        let open = || {
            let mut app = App::new(Some(project.clone()));
            let limit = Instant::now() + Duration::from_secs(5);
            while app.state.session.loading.is_some() {
                assert!(Instant::now() < limit, "the project should finish opening");
                app.tick();
                std::thread::sleep(Duration::from_millis(1));
            }
            app
        };
        let mut second = open();
        let row = first.state.session.project.channels.len();
        let t = at(11, 5, 11, 0);
        let add = |app: &mut App, name: &str, level: f32| {
            let path = root.join(name);
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), 44100, &[level; 512]).unwrap();
            crate::control::command::Command::AddAudioClip {
                path: path.to_str().unwrap().into(), track: 1, position: 0, mixer: None,
            }.apply(&mut app.state.session).unwrap();
            app.write_backup(t).unwrap().unwrap()
        };
        let left = add(&mut first, "Left.wav", 0.25);
        let left_bytes = std::fs::read(&left).unwrap();
        let right = add(&mut second, "Right.wav", -0.25);
        assert_ne!(right, left);
        assert_eq!(second.write_backup(t), Some(Ok(right.clone())), "the same window reuses its own backup for this minute");
        assert_eq!(crate::project_files::backup_candidates(&[right.parent().unwrap().to_path_buf()], "Song"), [right.clone(), left.clone()]);
        assert_eq!(std::fs::read(&left).unwrap(), left_bytes);
        let right_bytes = std::fs::read(&right).unwrap();
        recovery::simulate_interruption(&mut second.state.session);
        drop(second);

        let mut restarted = App::new(None);
        assert!(restarted.offer_crash_recovery(), "only the interrupted window's snapshot is offered");
        restarted.dialog_click(crate::dialog::DHit::Button(0));
        assert_eq!(restarted.state.session.path.as_deref(), Some(project.as_path()));
        assert!(restarted.unsaved());
        let stored = restarted.state.session.project.channels[row].sample_path.as_deref().unwrap();
        let resolved = crate::plugins::resolve_sample(&restarted.state.session.settings, stored);
        assert_eq!(os_engine::sample::load_shared(Path::new(&resolved)).unwrap().left[0], -0.25);
        assert_eq!(std::fs::read(&project).unwrap(), original);
        assert_eq!(std::fs::read(&left).unwrap(), left_bytes);
        assert_eq!(std::fs::read(&right).unwrap(), right_bytes);
        drop((first, restarted));

        // Once retention or the user removes the unnumbered path, a new save still sorts after the numbered copy.
        std::fs::remove_file(&left).unwrap();
        let mut next = open();
        next.state.set_tempo(142.0);
        prefs::set_number(&prefs::BACKUP_MAXIMUM, 1);
        let latest = next.write_backup(t).unwrap().unwrap();
        prefs::set_number(&prefs::BACKUP_MAXIMUM, prefs::BACKUP_MAXIMUM.default);
        assert!(latest.is_file() && latest != left && !right.exists());
        assert_eq!(crate::project_io::read(&latest).unwrap().1.tempo, Some(142.0));
        drop(next);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saving_reports_when_the_previous_version_could_not_be_backed_up() {
        let dir = scratch("blocked-backup");
        std::fs::create_dir_all(&dir).unwrap();
        let blocked = dir.join("Backup");
        std::fs::write(&blocked, b"another file").unwrap();
        TEST_DIR.with(|d| *d.borrow_mut() = Some(blocked.clone()));
        let song = dir.join("Song.lemon");
        let mut app = App::new(None);
        app.save_to(song.clone());
        app.state.set_tempo(149.0);
        app.save_to(song.clone());

        assert_eq!(crate::project_io::read(&song).unwrap().1.tempo, Some(149.0));
        assert!(!app.unsaved());
        assert_eq!(std::fs::read(blocked).unwrap(), b"another file");
        let message = app.state.message.as_deref().unwrap();
        assert!(message.starts_with("Saved") && message.contains("Could not keep the previous version"), "{message}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// File ▸ Backup: Autosave and Location are live combos, Maximum a live value box the wheel moves within 1 to 999.
    #[test]
    fn the_file_page() {
        let Ok(mut c) = os_ui::Canvas::new(1920, 1080, 1.0) else { return };
        let mut app = App::new(None);
        app.open_settings(settings::FILE);
        app.paint(&mut c, None);
        for c in [&prefs::AUTOSAVE, &prefs::BACKUP_LOCATION] {
            assert!(app.hits.iter().any(|h| matches!(&h.action, Action::Settings(SAct::Combo(l, ..)) if *l == c.label)), "{}", c.label);
        }
        assert!(!app.hits.iter().any(|h| h.action == Action::Placeholder("Maximum")));
        let r = app.hits.iter().find(|h| h.action == Action::Settings(SAct::Number(prefs::BACKUP_MAXIMUM.label))).expect("the Maximum box").rect;
        app.mouse_move(r.cx(), r.cy());
        app.wheel(0.0, -1.0, false, false);
        assert_eq!(prefs::number(&prefs::BACKUP_MAXIMUM), 99);
        assert_eq!(app.state.message.as_deref(), Some("Maximum: 99"));
        prefs::set_number(&prefs::BACKUP_MAXIMUM, 1);
        app.wheel(0.0, -1.0, false, false);
        assert_eq!(prefs::number(&prefs::BACKUP_MAXIMUM), 1, "at least one");
        prefs::set_number(&prefs::BACKUP_MAXIMUM, 999);
        app.wheel(0.0, 1.0, false, false);
        assert_eq!(prefs::number(&prefs::BACKUP_MAXIMUM), 999, "at most 999");
        prefs::set_number(&prefs::BACKUP_MAXIMUM, prefs::BACKUP_MAXIMUM.default);
        prefs::set_number(&prefs::BACKUP_MAXIMUM, 42);
        let shown = settings::page(settings::FILE, &app.state).into_iter().flat_map(|g| g.rows).any(|r| match r {
            settings::Row::Pair(_, b) => matches!(*b, settings::Row::ValueR("Maximum", ref v) if v == "42"),
            _ => false,
        });
        assert!(shown, "the page shows the value");
        prefs::set_number(&prefs::BACKUP_MAXIMUM, prefs::BACKUP_MAXIMUM.default);
    }
}
