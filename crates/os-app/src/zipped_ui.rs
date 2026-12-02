// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::zipped` (step 9: the session's side stays there).

#![allow(unused_imports)]
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use crate::app::App;
use crate::dialog::{spans, Kind, Then};
#[allow(unused_imports)]
use crate::zipped::*;

/// Starts `job` on a thread of its own, behind the panel.
fn run(app: &mut App, kind: Job, file: &Path, job: impl FnOnce(&AtomicU64, &AtomicU64) -> Result<Done, String> + Send + 'static) {
    let (tx, rx) = channel();
    let (done, total) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let (d, t) = (done.clone(), total.clone());
    let spawned = std::thread::Builder::new().name("zipped-project".into()).spawn(move || {
        let _ = tx.send(job(&d, &t));
    });
    if let Err(e) = spawned {
        app.state.message = Some(format!("{} failed: {e}", kind.title()));
        return;
    }
    let name = file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    app.state.session.zipping = Some(Zipping { rx, job: kind, name, done, total });
    app.invalidate();
}

/// Opens a zipped project: unzips it (`unzip`), then opens the project file in it.
pub fn import(app: &mut App, zip: PathBuf) {
    if app.state.session.zipping.is_some() {
        return;
    }
    let fallback = crate::user_dir::theme_dir().map(|d| d.join(UNZIP_DIR));
    let z = zip.clone();
    run(app, Job::Import, &zip, move |done, total| unzip(&z, fallback.as_deref(), done, total).map(Done::Unzipped));
}

/// FILE > Export zipped project...: a Save dialog for the .zip, in the project's folder, named after it.
pub fn export_dialog(app: &mut App) {
    use crate::filedlg::{FileDlg, Mode};
    let path = app.state.session.path.clone();
    let stem = path.as_deref().and_then(Path::file_stem).map_or_else(|| "Untitled".to_string(), |s| s.to_string_lossy().into_owned());
    let dlg = FileDlg::new(Mode::Save, "Export zipped project", "zipped project", Then::ExportZip)
        .filter("Zip file", &["zip"])
        .start(path.as_deref().and_then(Path::parent))
        .name(&format!("{stem}.zip"));
    app.file_dialog(dlg);
}

/// The project file's bytes as Save writes them (with the samples' names in the zip) and the samples to put beside it.
/// The project itself, its file and its unsaved changes stay as they are.
fn prepare(app: &mut App, zip: &Path) -> Result<(Vec<u8>, Pack), String> {
    // The project goes in as Save writes it: a .lemon file (an FLP's name with .lemon).
    let ext = crate::project_files::EXT;
    let project = app.state.session.path.as_deref().and_then(Path::file_stem).map_or_else(
        || format!("{}.{ext}", zip.file_stem().map_or_else(|| "Untitled".into(), |s| s.to_string_lossy())),
        |n| format!("{}.{ext}", n.to_string_lossy()),
    );
    let mut pack = Pack { project, ..Default::default() };
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let temp = std::env::temp_dir().join(format!("lemon-zip-{}-{nanos}.{ext}", std::process::id()));
    let settings = app.state.session.settings.clone();
    let mut gathered = Ok(());
    let saved = app.save_archive_copy(temp.clone(), &mut |p| gathered = pack.gather(&settings, p));
    let bytes = std::fs::read(&temp);
    let _ = std::fs::remove_file(&temp);
    gathered.map_err(str::to_owned)?;
    match saved {
        None => Err("wait until the project has loaded".into()),
        Some(Err(e)) => Err(e),
        Some(Ok(())) => Ok((bytes.map_err(|e| e.to_string())?, pack)),
    }
}

/// Export zipped project... chose `zip`: writes it on a thread of its own.
pub fn export(app: &mut App, zip: PathBuf) {
    if app.state.session.zipping.is_some() {
        return;
    }
    let zip = if zip.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
        zip
    } else {
        let mut z = zip.into_os_string();
        z.push(".zip");
        PathBuf::from(z)
    };
    let (flp, pack) = match prepare(app, &zip) {
        Ok(p) => p,
        Err(e) => {
            app.state.message = Some(format!("Export zipped project failed: {e}"));
            return app.invalidate();
        }
    };
    let z = zip.clone();
    run(app, Job::Export, &zip, move |done, total| {
        write_zip(&z, &flp, &pack, done, total)?;
        Ok(Done::Zipped { zip: z, samples: pack.files.len(), missing: pack.missing })
    });
}

/// Follows the running job: when it is over, an unzipped project opens, a written zip is reported.
pub fn tick(app: &mut App) {
    let Some(z) = &app.state.session.zipping else { return };
    let result = match z.rx.try_recv() {
        Ok(r) => r,
        Err(TryRecvError::Empty) => {
            app.damage_rect(crate::loading_ui::panel_rect(app.state.screen).outset(4.0));
            return;
        }
        Err(TryRecvError::Disconnected) => Err("stopped".into()),
    };
    let z = app.state.session.zipping.take().expect("checked");
    match result {
        Ok(Done::Unzipped(project)) => app.open(project),
        Ok(Done::Zipped { zip, samples, missing }) => {
            app.state.message = Some(format!("Exported {} with {samples} samples", zip.display()));
            if !missing.is_empty() {
                let mut names = missing;
                names.sort_by_key(|n| n.to_lowercase());
                names.dedup();
                let text = format!(" was written without these samples, which were not found: {}.", names.join(", "));
                app.tell(Kind::Warning, "Samples not zipped", spans(&[&z.name, &text]));
            }
        }
        Err(e) => {
            let what = if z.job == Job::Import { "Could not open " } else { "Could not write " };
            app.tell(Kind::Warning, z.job.title(), spans(&[what, &z.name, &format!(": {e}")]));
        }
    }
    app.invalidate();
}

/// The progress panel: the zip and how much of it is done.
pub fn paint(c: &mut os_ui::Canvas, t: &os_theme::Palette, z: &Zipping) {
    let total = z.total.load(Ordering::Relaxed);
    let p = if total == 0 { 0.0 } else { (z.done.load(Ordering::Relaxed) as f64 / total as f64).min(1.0) as f32 };
    crate::loading_ui::panel(c, t, z.job.title(), &format!("{}   {:.0} %", z.name, p * 100.0), p);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(zip: &Path) -> Vec<String> {
        let mut a = zip::ZipArchive::new(File::open(zip).unwrap()).unwrap();
        (0..a.len()).map(|i| a.by_index(i).unwrap().name().unwrap().to_string()).collect()
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("os_zipped_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn wait_for_worker(app: &mut App) {
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.state.session.zipping.is_some() {
            assert!(std::time::Instant::now() < limit, "the ZIP worker should finish");
            tick(app);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Two equal-length samples of the same name keep their identities through native save and archive reopen,
    /// including when a missing source shares that name and the original folders are still reachable.
    #[test]
    fn export_then_open() {
        let d = temp("roundtrip");
        let sources = ["one/Kick.wav", "two/Kick.wav", "missing/Kick.wav"].map(|p| d.join(p));
        for (i, file) in sources.iter().enumerate() {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let wave = vec![0.2 * (i + 1) as f32; 882];
            os_engine::wav::write_f32_stereo(&mut File::create(file).unwrap(), 44_100, &wave).unwrap();
        }
        let [first, second, _] = sources.each_ref().map(|p| std::fs::read(p).unwrap());
        assert_eq!(first.len(), second.len());
        assert_ne!(first, second);
        std::fs::write(d.join("one/Kick_2.wav"), &second).unwrap();
        std::fs::write(d.join("two/Kick_3.wav"), &first).unwrap();
        let mut app = App::new(None);
        let settings = app.state.session.settings.clone();
        app.state.session.project = crate::locked::Locked::new(crate::projects::empty_project(&settings));
        app.state.session.file = None;
        let mut rows = Vec::new();
        for (i, p) in sources.iter().enumerate() {
            rows.push(app.state.session.project.channels.len());
            crate::control::command::Command::AddAudioClip {
                path: p.to_string_lossy().into_owned(), track: 1, position: i as u32 * 96, mixer: None,
            }.apply(&mut app.state.session).unwrap();
        }
        std::fs::remove_file(&sources[2]).unwrap();
        let native = d.join("Song.lemon");
        app.save_to(native.clone());
        let unknown = os_flp::Chunk { tag: os_flp::Tag(*b"Xtra"), body: os_flp::ChunkBody::Raw(vec![11, 22, 33]) };
        app.state.session.file.as_mut().unwrap().chunks.push(unknown.clone());
        app.save_to(native.clone());
        let native_bytes = std::fs::read(&native).unwrap();
        let original = os_flp::FlpFile::parse(&native_bytes).unwrap();
        assert!(original.chunks.contains(&unknown));
        let saved = os_flp::project::load(&original).unwrap();
        assert_eq!(saved.arrangements[0].clips.len(), 3);
        for (&row, source) in rows.iter().zip(&sources) {
            assert_eq!(saved.channels[row].sample_path.as_deref(), source.to_str());
        }
        let before = app.state.session.project.clone();
        let zip = d.join("out").join("Song.zip");
        std::fs::create_dir_all(d.join("out")).unwrap();
        let (flp, pack) = prepare(&mut app, &zip).unwrap();
        assert_eq!(app.state.session.project, before, "the project is not changed");
        assert_eq!(app.state.session.path.as_deref(), Some(native.as_path()));
        assert_eq!(std::fs::read(&native).unwrap(), native_bytes);
        assert_eq!(pack.missing, vec!["Kick.wav".to_string()]);
        let archived = os_flp::FlpFile::parse(&flp).unwrap();
        assert!(archived.chunks.contains(&unknown));
        let archived = os_flp::project::load(&archived).unwrap();
        assert_eq!(archived.channels[rows[0]].sample_path.as_deref(), Some("./Kick_2.wav"));
        assert_eq!(archived.channels[rows[1]].sample_path.as_deref(), Some("./Kick_3.wav"));
        assert_eq!(archived.channels[rows[2]].sample_path.as_deref(), sources[2].to_str());
        export(&mut app, zip.clone());
        wait_for_worker(&mut app);
        assert!(app.state.message.as_deref().is_some_and(|message| message.starts_with("Exported ")));
        app.dialog_click(crate::dialog::DHit::Button(0));
        assert_eq!(names(&zip), vec!["Song.lemon", "Kick_2.wav", "Kick_3.wav"]);
        assert!(!d.join("out").join("Song.zip.part").exists());
        app.open(zip);
        wait_for_worker(&mut app);
        let resolved = |row: usize| PathBuf::from(crate::plugins::resolve_sample(&settings, app.state.session.project.channels[row].sample_path.as_deref().unwrap()));
        let unzipped = d.join("out").join("Song");
        assert_eq!(resolved(rows[0]), unzipped.join("Kick_2.wav"));
        assert_eq!(resolved(rows[1]), unzipped.join("Kick_3.wav"));
        assert_eq!(std::fs::read(resolved(rows[0])).unwrap(), first);
        assert_eq!(std::fs::read(resolved(rows[1])).unwrap(), second);
        assert_eq!(crate::missing_ui::missing_samples(&app.state), [(rows[2], sources[2].to_string_lossy().into_owned())]);
        os_engine::sample::set_search_folders(Vec::new());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_pending_zip_import_cannot_replace_a_project_opened_after_it() {
        let d = temp("open-handoff");
        let seed = |base: &str, level: f32, tempo: f64| {
            let wave = d.join(format!("{base}.wav"));
            os_engine::wav::write_f32_stereo(&mut File::create(&wave).unwrap(), 44_100, &[level; 512]).unwrap();
            let mut app = App::new(None);
            let settings = app.state.session.settings.clone();
            app.state.session.project = crate::locked::Locked::new(crate::projects::empty_project(&settings));
            app.state.session.file = None;
            crate::control::command::Command::AddAudioClip {
                path: wave.to_str().unwrap().into(), track: 1, position: 0, mixer: None,
            }.apply(&mut app.state.session).unwrap();
            app.state.set_tempo(tempo);
            let project = d.join(format!("{base}.lemon"));
            assert!(app.save_to_result(project.clone()));
            (app, project)
        };
        let (_, later) = seed("Later", -0.25, 142.0);
        let later_bytes = std::fs::read(&later).unwrap();
        let (mut app, _) = seed("Archived", 0.25, 111.0);
        let zip = d.join("Package.zip");
        export(&mut app, zip.clone());
        app.drop_file(later.clone());
        assert!(app.state.session.zipping.is_some(), "the previous project's export can finish");
        wait_for_worker(&mut app);
        assert!(zip.is_file());

        app.drop_file(zip);
        let extracted = d.join("Package/Archived.lemon");
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !extracted.is_file() {
            assert!(std::time::Instant::now() < limit, "the first project's extraction should finish");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(app.state.session.zipping.is_some(), "the extracted project's result has not been handled");
        let broken = d.join("Broken.lemon");
        std::fs::write(&broken, b"incomplete project").unwrap();
        app.drop_file(broken);
        assert!(app.state.session.zipping.is_some(), "an unsuccessful native open leaves the import pending");
        app.drop_file(later.clone());
        assert_eq!(app.state.tempo(), 142.0);
        app.state.set_tempo(153.0);
        wait_for_worker(&mut app);

        assert_eq!(app.state.session.path.as_deref(), Some(later.as_path()));
        assert_eq!(app.state.tempo(), 153.0);
        assert!(app.unsaved());
        assert_eq!(std::fs::read(&later).unwrap(), later_bytes);
        let stored = app.state.session.project.channels[0].sample_path.as_deref().unwrap();
        let path = crate::plugins::resolve_sample(&app.state.session.settings, stored);
        assert_eq!(os_engine::sample::load_shared(Path::new(&path)).unwrap().left[0], -0.25);
        assert_eq!(os_engine::sample::load_shared(&extracted.with_extension("wav")).unwrap().left[0], 0.25);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(d).unwrap();
    }
}
