// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::missing` (step 9: the session's side stays there).

#![allow(unused_imports)]
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, TryRecvError};
use std::time::{Duration, Instant};
use crate::app::{App, State};
use crate::dialog::{spans, Answer, Kind, Msg, Then};
#[allow(unused_imports)]
use crate::missing::*;

/// The folders a missing sample of the open project is looked for in by its name, in order: the project file's folder,
/// its data folder and that folder's Samples folder.
pub fn search_folders(s: &State) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let source = s.session.path.as_deref().or(s.session.template_source.as_deref());
    let origin = source.map(crate::project_files::physical_project_path);
    let project = origin.as_deref().and_then(Path::parent)
        .map(|d| if d.as_os_str().is_empty() { PathBuf::from(".") } else { d.to_path_buf() });
    let data = crate::data_folder::resolve(&s.session.project, s.session.path.as_ref().and(origin.as_deref()));
    let samples = data.as_ref().map(|d| d.join(crate::data_folder::SAMPLES_DIR));
    for d in project.into_iter().chain(data).chain(samples) {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs
}

/// A project was opened: its samples are looked for in its own folders, and what the last project picked or missed is
/// forgotten.
pub fn opened(app: &mut App) {
    app.state.session.plugins.not_found.clear();
    app.state.session.missing.search = None;
    app.state.session.missing.pending = true;
    apply(app);
}

/// The automatic name fallback is restricted to the open project's folders.
pub fn apply(app: &App) {
    os_engine::sample::set_search_folders(search_folders(&app.state));
}

/// The channels whose sample is not found (sampler and audio clip channels, and a 3x Osc's custom shape): row and the
/// path the project stores.
pub fn missing_samples(s: &State) -> Vec<(usize, String)> {
    s.session.project
        .channels
        .iter()
        .enumerate()
        .filter_map(|(row, ch)| Some((row, ch.sample_path.clone().filter(|p| !p.trim().is_empty())?)))
        .filter(|(_, p)| !Path::new(&crate::plugins::resolve_sample(&s.session.settings, p)).is_file())
        .collect()
}

/// The project has loaded: the box lists its missing samples and plugins, once per opened project (none: no box).
pub fn loaded(app: &mut App) {
    if !std::mem::take(&mut app.state.session.missing.pending) {
        return;
    }
    let samples: Vec<String> = missing_samples(&app.state).iter().map(|(_, p)| file_name(p).to_string()).collect();
    let plugins = app.state.session.plugins.not_found.clone();
    let unreadable = std::mem::take(&mut app.state.session.missing.unreadable_samples);
    if samples.is_empty() && plugins.is_empty() && unreadable.is_empty() {
        return;
    }
    let slicex = crate::slicer::recoverable_slicex(&app.state.session).next().is_some();
    app.show_msg(missing_box(&samples, &plugins, &unreadable, slicex));
}

pub fn pick_slicex(app: &mut App) {
    use crate::playlist::{Cmd, PItem, Popup};
    crate::control_ui::settle_ids(&mut app.state);
    let choices: Vec<_> = crate::slicer::recoverable_slicex(&app.state.session)
        .map(|(row, ch)| (ch.id.0, crate::edit::rack::channel_name(&app.state.session, row))).collect();
    if let [(owner, _)] = choices.as_slice() {
        return pick_slicex_loop(app, *owner);
    }
    if !choices.is_empty() {
        let (x, y) = app.mouse;
        let items = choices.into_iter().map(|(id, name)| PItem::new(name, Cmd::RecoverSlicex(id))).collect();
        app.state.playlist.popup = Some(Popup { x, y, items, sub: None, scroll: [0; 2] });
        app.invalidate();
    }
}

pub fn pick_slicex_loop(app: &mut App, owner: u32) {
    use crate::filedlg::{FileDlg, Mode};
    let Some((row, _)) = crate::slicer::recoverable_slicex(&app.state.session).find(|(_, ch)| ch.id.0 == owner) else { return };
    let name = crate::edit::rack::channel_name(&app.state.session, row);
    let start = app.state.session.path.as_deref().and_then(Path::parent);
    let dlg = FileDlg::new(Mode::Open, &format!("Choose marked WAV for {name}"), "marked loop", Then::RecoverSlicex(owner))
        .filter("WAV audio", &["wav"]).start(start);
    app.file_dialog(dlg);
}

pub fn recover_slicex(app: &mut App, owner: u32, path: &Path) {
    #[cfg(feature = "stock-slicer")]
    {
        match crate::follow::around(&mut app.state, |s| crate::slicer::recover_slicex(&mut s.session, owner, path)) {
            Ok(row) => {
                app.state.selected_channel = row;
                app.state.rack.select_only(row);
                app.state.message = Some("Copied notes to Lemon Slicer. The original Slicex is muted and kept.".into());
            }
            Err(e) => {
                let message = spans(&[&e]);
                app.show_msg(Msg::new(Kind::Warning, "Could not recover Slicex", message,
                    &[Answer::Yes, Answer::Cancel], Then::RecoverSlicex(owner)).labelled(&["Choose another WAV...", "Cancel"]));
            }
        }
        app.invalidate();
    }
    #[cfg(not(feature = "stock-slicer"))]
    let _ = (app, owner, path);
}

/// Find samples...: a folder picker, starting in the project's folder.
pub fn pick_folder(app: &mut App) {
    use crate::filedlg::{FileDlg, Mode};
    let start = app.state.session.path.as_deref().and_then(Path::parent).filter(|d| d.is_dir()).map(PathBuf::from);
    let dlg = FileDlg::new(Mode::Folder, "Find missing samples", "missing samples", Then::SampleFolder).start(start.as_deref());
    app.file_dialog(dlg);
}

/// Looks for the missing sample paths in `folder` and its subfolders, on a thread of its own (`tick` takes the
/// result).
pub fn search(app: &mut App, folder: PathBuf) {
    crate::control_ui::settle_ids(&mut app.state);
    let requested: HashMap<u32, String> = missing_samples(&app.state).into_iter()
        .map(|(row, path)| (app.state.session.project.channels[row].id.0, path)).collect();
    if requested.is_empty() {
        return;
    }
    let wanted = requested.values().cloned().collect();
    let (tx, rx) = channel();
    let root = folder.clone();
    std::thread::spawn(move || {
        let _ = tx.send(find_in(&root, wanted, Instant::now() + SEARCH_TIME));
    });
    app.state.session.missing.search = Some(Search { rx, requested, folder, started: Instant::now() });
    app.invalidate();
}

const RELINK: &str = "Relink missing samples";

/// Follow a search and apply its still-current paths as one undoable edit.
pub fn tick(app: &mut App) {
    let Some(s) = &app.state.session.missing.search else { return };
    let found_files = match s.rx.try_recv() {
        Ok(files) => files,
        Err(TryRecvError::Empty) => {
            app.damage_rect(crate::loading_ui::panel_rect(app.state.screen).outset(4.0));
            return;
        }
        Err(TryRecvError::Disconnected) => SearchResults::default(),
    };
    let Search { folder, requested, .. } = app.state.session.missing.search.take().unwrap();
    if found_files.limited {
        app.state.message = Some(format!("The search limit was reached in {}. Choose a smaller folder to verify matches.", folder.display()));
        return app.invalidate();
    }
    let before = missing_samples(&app.state);
    let mut ambiguous = 0;
    let commands: Vec<_> = before.iter().filter_map(|(row, old)| {
        let channel = app.state.session.project.channels[*row].id.0;
        if requested.get(&channel) != Some(old) {
            return None;
        }
        if found_files.ambiguous.contains(old) {
            ambiguous += 1;
            return None;
        }
        let path = found_files.paths.get(old)?.to_str()?.to_owned();
        Some(crate::control::command::Command::RelinkSample { channel, path })
    }).collect();
    let found = commands.len();
    let left = before.len() - found;
    if found > 0 {
        if let Err(e) = crate::control_ui::command(&mut app.state, RELINK, None, commands) {
            app.state.message = Some(format!("Could not relink samples: {e}"));
            return app.invalidate();
        }
        app.host(crate::control::host::sample_loads);
    }
    let mut message = match (found, left) {
        (0, _) if ambiguous > 0 => format!("No unique sample matches in {}", folder.display()),
        (0, _) => format!("No missing samples found in {}", folder.display()),
        (n, 0) => format!("Found all {n} missing samples in {}", folder.display()),
        (n, l) => format!("Found {n} missing samples in {} ({l} still missing)", folder.display()),
    };
    if ambiguous > 0 {
        let name = if ambiguous == 1 { "sample" } else { "samples" };
        message.push_str(&format!(". Choose files for {ambiguous} ambiguous {name} individually."));
    }
    app.state.message = Some(message);
    app.invalidate();
}

/// The search's progress panel: the folder searched and the time so far.
pub fn paint(c: &mut os_ui::Canvas, t: &os_theme::Palette, s: &Search) {
    let secs = s.started.elapsed().as_secs();
    crate::loading_ui::panel(c, t, "Looking for missing samples", &format!("{}   {secs} s", s.folder.display()), (secs as f32 / SEARCH_TIME.as_secs_f32()).min(1.0));
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A 16-bit mono 44.1 kHz WAV file of `frames` silent frames.
    pub fn wav(frames: u32) -> Vec<u8> {
        let data = frames * 2;
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((36 + data).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(44100u32.to_le_bytes());
        b.extend((44100u32 * 2).to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend(data.to_le_bytes());
        b.resize(b.len() + data as usize, 0);
        b
    }

    /// A search resolves actual paths at any depth. Case does not count and unreadable files are skipped.
    #[test]
    fn search_finds_readable_samples_by_name() {
        let root = std::env::temp_dir().join(format!("os_missing_search_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b/c")).unwrap();
        std::fs::create_dir_all(root.join("d")).unwrap();
        std::fs::write(root.join("a/b/c/Kick.WAV"), wav(64)).unwrap();
        std::fs::write(root.join("d/snare.wav"), wav(64)).unwrap();
        std::fs::write(root.join("gone.wav"), b"unreadable").unwrap();
        std::fs::write(root.join("d/other.wav"), b"").unwrap();
        let wanted: HashSet<String> = ["kick.wav", "snare.wav", "gone.wav"].iter().map(|s| s.to_string()).collect();
        let found = find_in(&root, wanted, Instant::now() + Duration::from_secs(10));
        assert_eq!(found.paths, HashMap::from([
            ("kick.wav".into(), root.join("a/b/c/Kick.WAV")),
            ("snare.wav".into(), root.join("d/snare.wav")),
        ]));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The box lists each missing name once, sorted, and offers Find samples... only when samples are missing.
    #[test]
    fn the_box_lists_what_is_missing() {
        let s = vec!["b.wav".to_string(), "a.wav".into(), "b.wav".into()];
        let p = vec!["Serum".to_string()];
        let m = missing_box(&s, &p, &[], false);
        assert!(m.plain().contains("Samples (2): a.wav, b.wav"), "{}", m.plain());
        assert!(m.plain().contains("Plugins (1): Serum"));
        assert_eq!(m.label(0), "Find samples...");
        let m = missing_box(&[], &p, &[], false);
        assert_eq!(m.buttons, vec![Answer::Ok]);
        let many: Vec<String> = (0..12).map(|i| format!("s{i:02}.wav")).collect();
        assert!(missing_box(&many, &[], &[], false).plain().contains("s07.wav and 4 more"));
        let recovery = missing_box(&s, &["Slicex".into()], &[], true);
        assert_eq!(recovery.label(1), "Recover Slicex...");
        assert!(recovery.plain().contains("WAV cue markers"));
        assert_eq!(recovery.escape(), Answer::Cancel);
    }

    #[cfg(feature = "stock-slicer")]
    #[test]
    fn missing_dialog_recovers_slicex_through_its_file_picker() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = crate::projects::test_project();
        p.channels.truncate(1);
        p.channels[0].kind = os_model::ChannelKind::Plugin;
        p.channels[0].plugin = Some("Slicex".into());
        p.channels[0].plugin_state = Some(vec![0xDE, 0xAD]);
        p.patterns[0].notes = vec![os_model::Note::step(0, 0)];
        let mut wave = wav(4096);
        let unmarked = dir.path().join("Unmarked.wav");
        std::fs::write(&unmarked, &wave).unwrap();
        let marked = dir.path().join("Marked.wav");
        wave.extend(b"cue ");
        wave.extend(28u32.to_le_bytes());
        wave.extend(1u32.to_le_bytes());
        wave.extend(1u32.to_le_bytes());
        wave.extend(0u32.to_le_bytes());
        wave.extend(b"data");
        wave.extend([0; 12]);
        let size = (wave.len() - 8) as u32;
        wave[4..8].copy_from_slice(&size.to_le_bytes());
        std::fs::write(&marked, &wave).unwrap();
        let path = dir.path().join("Opaque.flp");
        std::fs::write(&path, os_flp::project::create(&p).unwrap().to_bytes().unwrap()).unwrap();

        let mut app = App::new(None);
        app.state.session.plugins = crate::plugins::Plugins::builtins();
        app.open(path);
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.loading() {
            assert!(Instant::now() < deadline);
            app.plugin_tick();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(app.top_message().unwrap().1.contains("Recover Slicex..."));
        crate::dialog::fake::live(true);
        let pick = |app: &mut App, name: &str| {
            use crate::dialog::{Body, DHit};
            app.dialog_click(DHit::Button(0));
            let Body::File(dialog) = &app.state.dialogs.last().unwrap().body else { panic!("expected WAV picker") };
            assert_eq!(dialog.dir, dir.path());
            let row = dialog.entries.iter().position(|entry| entry.name == name).unwrap();
            app.dialog_click(DHit::Row(row));
            app.dialog_click(DHit::Accept);
        };
        pick(&mut app, "Unmarked.wav");
        assert!(app.top_message().unwrap().1.contains("cue markers"));
        assert_eq!(app.state.session.history.done(), 0);
        pick(&mut app, "Marked.wav");
        crate::dialog::fake::live(false);
        assert!(!app.modal_open());
        assert_eq!(app.state.selected_channel, 1);
        assert_eq!(app.state.session.history.done(), 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Recover Slicex notes"));
        assert!(app.state.session.project.channels[0].enabled);
        assert_eq!(app.state.session.project.channels[0].plugin_state.as_deref(), Some(&[0xDE, 0xAD][..]));
    }

    #[test]
    fn an_existing_unreadable_clip_is_reported_and_native_reopen_plays_it_after_repair() {
        let dir = std::env::temp_dir().join(format!("lemon-import-unreadable-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let good = dir.join("Working.wav");
        let bad = dir.join("Unreadable.wav");
        let source = dir.join("Song.flp");
        let native = dir.join("Song.lemon");
        let write = |path: &Path, frame: [f32; 2]| {
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), 48_000, &frame.repeat(4000)).unwrap();
        };
        write(&good, [0.25, 0.0]);
        write(&bad, [0.0, -0.125]);
        let repaired = std::fs::read(&bad).unwrap();
        let mut seed = App::new(None);
        for channel in &mut seed.state.session.project.get_mut().channels {
            channel.sample_path = None;
        }
        crate::playlist::add_audio_clip(&mut seed.state, good.to_str().unwrap(), 0, 0).unwrap();
        crate::playlist::add_audio_clip(&mut seed.state, bad.to_str().unwrap(), 1, 0).unwrap();
        assert!(seed.save_to_result(source.clone()));
        let original = std::fs::read(&source).unwrap();
        drop(seed);
        std::fs::write(&bad, b"not an audio file").unwrap();
        let check_render = |app: &App, right: f32| {
            let mut library = os_engine::sample::SampleLibrary::default();
            let mut engine = os_engine::Engine::new(&app.state.session.project, &mut library, 48_000, os_engine::PlayMode::Song);
            let frames = engine.render_all(256);
            assert!((frames[2000] - 0.25).abs() < 1e-6 && (frames[2001] - right).abs() < 1e-6);
        };
        let wait = |app: &mut App| {
            let limit = Instant::now() + Duration::from_secs(5);
            while app.loading() {
                assert!(Instant::now() < limit, "project load should finish");
                app.plugin_tick();
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let mut app = App::new(None);
        app.open(source.clone());
        wait(&mut app);
        assert!(missing_samples(&app.state).is_empty(), "both paths are present");
        check_render(&app, 0.0);
        let (title, message) = app.top_message().expect("the load report should identify an existing unreadable sample");
        assert_eq!(title, "Unreadable project samples");
        assert!(message.contains("Unreadable.wav") && !message.contains("Working.wav"), "{message}");
        app.dialog_click(crate::dialog::DHit::Button(0));
        assert!(app.save_to_result(native.clone()));
        assert_eq!(std::fs::read(&bad).unwrap(), b"not an audio file");
        assert_eq!(std::fs::read(&source).unwrap(), original);

        std::fs::write(&bad, &repaired).unwrap();
        app.open(native);
        wait(&mut app);
        assert!(!app.modal_open());
        check_render(&app, -0.125);
        assert_eq!(std::fs::read(&bad).unwrap(), repaired);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn moved_windows_paths_keep_distinct_clips_when_their_basenames_match() {
        let dir = std::env::temp_dir().join(format!("lemon-import-windows-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let drums = dir.join("dRuMs/KICK.WAV");
        let bass = dir.join("MiX/Bass/kick.wav");
        let shorter = dir.join("Bass/kick.wav");
        let decoy = dir.join("Kick.wav");
        for (path, frame) in [(&drums, [0.25, 0.0]), (&bass, [0.0, -0.125]), (&shorter, [0.75, 0.75]), (&decoy, [-0.5, -0.5])] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), 48_000, &frame.repeat(4000)).unwrap();
        }
        let audio_before = [&drums, &bass, &shorter, &decoy].map(|path| std::fs::read(path).unwrap());
        let stored = [r"Q:\Original Studio/Mix/DRUMS\kick.wav", r"\\otherserver\share\Original Studio\Mix\bass\KICK.WAV"];
        let source = dir.join("Moved.flp");
        let native = dir.join("Moved.lemon");
        let mut seed = App::new(None);
        for channel in &mut seed.state.session.project.get_mut().channels {
            channel.sample_path = None;
        }
        for (track, (path, stored)) in [&drums, &bass].into_iter().zip(stored).enumerate() {
            let placement = crate::playlist::add_audio_clip(&mut seed.state, path.to_str().unwrap(), track as u16, 0).unwrap();
            let project = seed.state.session.project.get_mut();
            let os_model::ClipSource::Channel(channel) = project.arrangement().unwrap().clips[placement].source else { panic!("audio clip") };
            project.channels.iter_mut().find(|c| c.index == channel).unwrap().sample_path = Some(stored.into());
        }
        assert!(seed.save_to_result(source.clone()));
        let original = std::fs::read(&source).unwrap();
        drop(seed);

        let check = |app: &App| {
            let project = &app.state.session.project;
            let paths = project.channels.iter().filter_map(|channel| channel.sample_path.as_deref()).collect::<Vec<_>>();
            assert_eq!(paths, stored);
            let mut library = os_engine::sample::SampleLibrary::default();
            let mut engine = os_engine::Engine::new(project, &mut library, 48_000, os_engine::PlayMode::Song);
            let frames = engine.render_all(256);
            let actual = (frames[2000], frames[2001]);
            assert!((actual.0 - 0.25).abs() < 1e-6 && (actual.1 + 0.125).abs() < 1e-6, "moved clips rendered {actual:?}");
            let resolved = paths.iter().map(|path| crate::plugins::resolve_sample(&app.state.session.settings, path)).collect::<Vec<_>>();
            assert_eq!(resolved, [&drums, &bass].map(|path| path.to_str().unwrap()));
            assert!(missing_samples(&app.state).is_empty());
        };
        let mut app = App::new(None);
        app.open(source.clone());
        check(&app);
        assert!(app.save_to_result(native.clone()));
        let mut reopened = App::new(None);
        reopened.open(native);
        check(&reopened);
        assert_eq!(std::fs::read(source).unwrap(), original);
        assert_eq!([&drums, &bass, &shorter, &decoy].map(|path| std::fs::read(path).unwrap()), audio_before);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn find_samples_relinks_distinct_paths_and_leaves_equal_namesakes_ambiguous() {
        let dir = std::env::temp_dir().join(format!("lemon-find-sample-context-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let project_dir = dir.join("Project");
        let library = dir.join("Recovery");
        std::fs::create_dir_all(&project_dir).unwrap();
        let drums = library.join("dRuMs/HIT.WAV");
        let bass = library.join("Collection/bAss/Hit.wav");
        let lost_a = library.join("First/Lost.wav");
        let lost_b = library.join("Second/lost.WAV");
        let relative_decoy = library.join("Other/Drums/HIT.WAV");
        let assets = [&drums, &bass, &lost_a, &lost_b, &relative_decoy];
        for (path, frame) in assets.into_iter().zip([[0.25, 0.0], [0.0, -0.125], [0.5, 0.0], [-0.5, 0.0], [-0.25, 0.0]]) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), 48_000, &frame.repeat(4000)).unwrap();
        }
        let audio_before = assets.map(|path| std::fs::read(path).unwrap());
        let stored = [r".\DRUMS\hit.wav", r"D:\Studio\Bass\hit.wav", r"D:\Lost studio\Lost.wav"];
        let source = project_dir.join("Moved.flp");
        let native = project_dir.join("Moved.lemon");
        let mut seed = App::new(None);
        for channel in &mut seed.state.session.project.get_mut().channels {
            channel.sample_path = None;
        }
        for (track, (path, stored)) in [&drums, &bass, &lost_a].into_iter().zip(stored).enumerate() {
            let start = if track == 2 { 192 } else { 0 };
            let index = crate::playlist::add_audio_clip(&mut seed.state, path.to_str().unwrap(), track as u16, start).unwrap();
            let p = seed.state.session.project.get_mut();
            let os_model::ClipSource::Channel(channel) = p.arrangement().unwrap().clips[index].source else { panic!("audio clip") };
            p.channels.iter_mut().find(|c| c.index == channel).unwrap().sample_path = Some(stored.into());
        }
        assert!(seed.save_to_result(source.clone()));
        let source_bytes = std::fs::read(&source).unwrap();
        drop(seed);

        let wait = |app: &mut App| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while app.loading() {
                assert!(Instant::now() < deadline, "project loading or sample search should finish");
                app.plugin_tick();
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let paths = |app: &App| app.state.session.project.channels.iter().filter_map(|ch| ch.sample_path.clone()).collect::<Vec<_>>();
        let check_signals = |app: &App| {
            let mut samples = os_engine::sample::SampleLibrary::default();
            let mut engine = os_engine::Engine::new(&app.state.session.project, &mut samples, 48_000, os_engine::PlayMode::Song);
            let pcm = engine.render_all(256);
            let actual = (pcm[2000], pcm[2001]);
            assert!((actual.0 - 0.25).abs() < 1e-6 && (actual.1 + 0.125).abs() < 1e-6, "Find samples made the imported clips render {actual:?}");
            assert!(pcm[24_000..].iter().all(|sample| sample.abs() < 1e-6), "the unresolved alternate should remain silent");
        };
        let mut app = App::new(None);
        app.open(source.clone());
        wait(&mut app);
        assert_eq!(missing_samples(&app.state).len(), 3);
        crate::dialog::fake::answer(Some(library));
        app.dialog_click(crate::dialog::DHit::Button(0));
        wait(&mut app);
        check_signals(&app);
        let linked = [drums.to_str().unwrap(), bass.to_str().unwrap(), stored[2]];
        assert_eq!(paths(&app), linked);
        assert!(app.state.message.as_deref().is_some_and(|m| m.contains("1 ambiguous sample")));
        assert_eq!(app.state.session.history.done(), 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Relink missing samples"));
        assert_eq!(paths(&app), stored);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Relink missing samples"));
        assert_eq!(paths(&app), linked);
        assert!(app.save_to_result(native.clone()));
        let mut reopened = App::new(None);
        reopened.open(native);
        wait(&mut reopened);
        assert_eq!(paths(&reopened), linked);
        check_signals(&reopened);
        assert_eq!(std::fs::read(source).unwrap(), source_bytes);
        assert_eq!(assets.map(|path| std::fs::read(path).unwrap()), audio_before);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Opening a project from another computer whose samples lie beside it: the samples are found by name in the
    /// project's folder, nothing is changed in the project, and only what is truly missing is listed.
    #[test]
    fn samples_beside_the_project_are_found() {
        let dir = std::env::temp_dir().join(format!("os_missing_beside_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wav = wav(4410);
        std::fs::write(dir.join("Here.wav"), &wav).unwrap();
        let mut app = App::new(None);
        app.state.session.project = crate::locked::Locked::new(crate::projects::default_project(&crate::settings_file::store()));
        let a = crate::projects::add_channel(app.state.session.project.get_mut());
        let b = crate::projects::add_channel(app.state.session.project.get_mut());
        app.state.session.project.get_mut().channels[a].sample_path = Some(r"C:\Users\someone\AppData\Local\Temp\Image-Line\x\Here.wav".into());
        app.state.session.project.get_mut().channels[b].sample_path = Some(r"C:\Users\someone\Downloads\Gone.wav".into());
        app.state.session.file = None;
        app.save_to(dir.join("Song.flp"));
        app.state.session.plugins = crate::plugins::Plugins::default();
        app.state.session.plugins.available = crate::plugins::builtin();
        app.open(dir.join("Song.flp"));
        let missing = missing_samples(&app.state);
        assert_eq!(missing.iter().map(|(r, _)| *r).collect::<Vec<_>>(), vec![b], "only the sample that is nowhere");
        assert_eq!(crate::plugins::resolve_sample(&crate::settings_file::store(), app.state.session.project.channels[a].sample_path.as_deref().unwrap()), dir.join("Here.wav").to_string_lossy());
        let t0 = Instant::now();
        while app.loading() && t0.elapsed() < Duration::from_secs(20) {
            app.plugin_tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.unsaved(), "finding a sample by name changes nothing");
        // The box lists Gone.wav; Find samples... in a folder that has it relinks the channel.
        assert!(app.state.dialogs.last().is_some_and(|d| matches!(&d.body, crate::dialog::Body::Msg(m) if m.plain().contains("Gone.wav"))));
        app.state.dialogs.clear();
        std::fs::create_dir_all(dir.join("elsewhere/deep")).unwrap();
        std::fs::write(dir.join("elsewhere/deep/Gone.wav"), &wav).unwrap();
        search(&mut app, dir.join("elsewhere"));
        let t0 = Instant::now();
        while app.state.session.missing.search.is_some() && t0.elapsed() < Duration::from_secs(20) {
            tick(&mut app);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(missing_samples(&app.state).is_empty(), "{:?}", app.state.message);
        assert_eq!(app.state.session.project.channels[b].sample_path.as_deref(), Some(dir.join("elsewhere").join("deep").join("Gone.wav").to_string_lossy().as_ref()));
        assert!(app.unsaved(), "a relinked sample is a change to save");
        os_engine::sample::set_search_folders(Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(feature = "stock-trio")]
    fn find_samples_relinks_sampler_and_trio_in_one_undoable_step() {
        let root = std::env::temp_dir().join(format!("lemon-relink-samples-{}", std::process::id()));
        let source = root.join("Recovered/Nested");
        std::fs::create_dir_all(&source).unwrap();
        let sample = source.join("SAMPLE.wav");
        let shape = source.join("Shape.wav");
        let unchanged = root.join("Still playing.wav");
        for (i, path) in [&sample, &shape, &unchanged].into_iter().enumerate() {
            let wave = vec![0.15 * (i + 1) as f32; 512 + 128 * i];
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), 44_100, &wave).unwrap();
        }
        let saved = root.join("Song.lemon");
        let mut app = App::new(None);
        let project = app.state.session.project.get_mut();
        let sampler = crate::projects::add_channel(project);
        let live = crate::projects::add_channel(project);
        let trio = crate::projects::add_plugin_channel(project, crate::osc3::FILE_NAME);
        let old_sample = root.join("Lost/Sample.wav").to_str().unwrap().to_owned();
        let old_shape = root.join("Lost/Shape.wav").to_str().unwrap().to_owned();
        project.channels[sampler].sample_path = Some(old_sample.clone());
        project.channels[sampler].name = Some("Keep my sampler name".into());
        project.channels[trio].sample_path = Some(old_shape.clone());
        project.channels[live].sample_path = Some(unchanged.to_str().unwrap().into());
        app.save_to(saved.clone());

        let mut app = App::new(Some(saved.clone()));
        app.state.session.plugins.available = crate::plugins::builtin();
        let wait = |app: &mut App| {
            let start = Instant::now();
            while app.loading() {
                assert!(start.elapsed().as_secs() < 10, "project or sample search did not finish");
                app.plugin_tick();
                std::thread::sleep(Duration::from_millis(5));
            }
            app.plugin_tick();
        };
        wait(&mut app);
        assert_eq!(missing_samples(&app.state).len(), 2);
        assert!(app.state.session.hosted_rows.contains(&sampler));
        assert!(app.state.session.hosted_rows.contains(&trio));
        let rows = [sampler, trio, live];
        let stored = |app: &App, row: usize| app.state.session.project.channels[row].sample_path.clone().unwrap();
        let paths = |app: &App| rows.map(|row| stored(app, row));
        let original = paths(&app);
        let originally_hosted = app.state.session.plugins.sampler_path(sampler);
        let recovered = root.join("Recovered");
        let requested = [sampler, trio].map(|row| (app.state.session.project.channels[row].id.0, stored(&app, row))).into_iter().collect();
        let wanted = HashSet::from([old_sample.clone(), old_shape.clone()]);
        let found = find_in(&recovered, wanted, Instant::now() + Duration::from_secs(2));
        assert_eq!(found.paths.len(), 2);
        let held_shape = root.join("Moved during search.wav");
        std::fs::rename(&shape, &held_shape).unwrap();
        let (tx, rx) = channel();
        tx.send(found).unwrap();
        app.state.session.missing.search = Some(Search { rx, requested, folder: recovered.clone(), started: Instant::now() });
        tick(&mut app);
        assert!(app.state.message.as_deref().unwrap().contains("Could not relink samples"));
        assert_eq!(paths(&app), original);
        assert_eq!(app.state.session.history.done, 0);
        assert_eq!(app.state.session.plugins.sampler_path(sampler), originally_hosted);
        std::fs::rename(held_shape, &shape).unwrap();

        crate::dialog::fake::answer(Some(recovered));
        app.dialog_click(crate::dialog::DHit::Button(0));
        wait(&mut app);
        let expected = [&sample, &shape, &unchanged].map(|p| p.to_str().unwrap().to_owned());
        assert_eq!(paths(&app), expected);
        assert_eq!(app.state.session.plugins.sampler_path(sampler).as_deref(), sample.to_str());
        assert_eq!(app.state.session.plugins.osc3_sample(trio, true).as_deref(), shape.to_str());
        assert_eq!(app.state.session.plugins.sampler_path(live).as_deref(), unchanged.to_str());
        assert_eq!(app.state.session.project.channels[sampler].name.as_deref(), Some("Keep my sampler name"));
        assert_eq!(app.state.session.history.done, 1);
        assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Relink missing samples"));
        assert_eq!(paths(&app), original);
        assert_eq!(missing_samples(&app.state).len(), 2);

        let undone = root.join("Undone.lemon");
        app.save_to(undone.clone());
        let mut earlier = App::new(Some(undone));
        earlier.state.session.plugins.available = crate::plugins::builtin();
        wait(&mut earlier);
        assert_eq!(paths(&earlier), original);
        assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Relink missing samples"));
        app.save_to(saved.clone());
        let mut reopened = App::new(Some(saved));
        reopened.state.session.plugins.available = crate::plugins::builtin();
        wait(&mut reopened);
        assert_eq!(paths(&reopened), expected);
        assert!(missing_samples(&reopened.state).is_empty());
        for (row, path) in rows.into_iter().zip([sample, shape, unchanged]) {
            let reopened_media = os_engine::sample::load(Path::new(&stored(&reopened, row))).unwrap();
            assert_eq!(reopened_media, os_engine::sample::load(&path).unwrap());
        }
        os_engine::sample::set_search_folders(Vec::new());
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// The box: what is missing, that the project keeps it, and Find samples... when samples are missing.
pub fn missing_box(samples: &[String], plugins: &[String], unreadable: &[String], slicex: bool) -> Msg {
    let count = |v: &[String]| v.iter().collect::<HashSet<_>>().len();
    let mut parts: Vec<String> = vec![if unreadable.is_empty() {
        "Some files this project uses were not found. The project keeps them: saving it does not remove them.\n".into()
    } else {
        "Some project files could not be loaded. Saving keeps their references.\n".into()
    }];
    if !samples.is_empty() {
        parts.push(format!("\nSamples ({}): ", count(samples)));
        parts.push(listed(samples.to_vec()));
    }
    if !plugins.is_empty() {
        parts.push(format!("\nPlugins ({}): ", count(plugins)));
        parts.push(listed(plugins.to_vec()));
    }
    if !unreadable.is_empty() {
        parts.push(format!("\nSamples that could not be read ({})\n", count(unreadable)));
        parts.push(listed(unreadable.to_vec()));
    }
    if !samples.is_empty() {
        parts.push("\n\nFind samples... searches a folder you choose and its subfolders for matching sample paths.".into());
    }
    if slicex {
        parts.push("\n\nRecover Slicex... copies notes and mixer routing to a Lemon Slicer using the WAV cue markers in a loop you choose. The original channel is muted with its Slicex edits kept there.".into());
    }
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    let text = spans(&parts);
    let mut buttons = Vec::new();
    let mut labels = Vec::new();
    if !samples.is_empty() {
        buttons.push(Answer::Yes);
        labels.push("Find samples...");
    }
    if slicex {
        buttons.push(Answer::No);
        labels.push("Recover Slicex...");
    }
    // Esc must dismiss the warning rather than invoke the action on its No button.
    buttons.push(if slicex { Answer::Cancel } else { Answer::Ok });
    labels.push("OK");
    let title = if plugins.is_empty() && samples.is_empty() && !unreadable.is_empty() { "Unreadable project samples" } else { "Missing project files" };
    Msg::new(Kind::Warning, title, text, &buttons, Then::MissingFiles).labelled(&labels)
}
