// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::project_files` (step 9: the session's side stays there).

#![allow(unused_imports)]
use std::path::{Path, PathBuf};
use os_model::DataFolder;
use crate::app::{App, State};
use crate::dialog::{spans, Answer, Kind, Msg, Next, Reply, Then};
use crate::playlist::{Cmd, PItem};
#[allow(unused_imports)]
use crate::project_files::*;

/// Save as template writes `<root>/<category>/<name>/<name>.lemon`. A name picked outside a template category goes to
/// `User`.
pub fn template_target(root: &Path, chosen: &Path) -> PathBuf {
    let name = chosen.file_stem().map_or_else(|| "Template".to_string(), |n| n.to_string_lossy().into_owned());
    let parent = chosen.parent();
    let cat = match (parent, parent.and_then(Path::parent), parent.and_then(Path::parent).and_then(Path::parent)) {
        (Some(p), Some(pp), _) if pp == root => p.file_name(),
        (Some(p), Some(pp), Some(ppp)) if ppp == root && p.file_name().is_some_and(|n| n.to_string_lossy() == name) => pp.file_name(),
        _ => None,
    };
    let cat = cat.map_or_else(|| USER_CATEGORY.to_string(), |c| c.to_string_lossy().into_owned());
    crate::templates::native_file_in(root, &cat, &name)
}

/// FILE ▸ New from template ▸: a row per category of the Templates folder with its templates (each starts a new
/// project from that template), then Empty (the built-in project).
pub fn template_items(_: &State) -> Vec<PItem> {
    let mut items: Vec<PItem> = crate::templates::root()
        .map(|r| crate::templates::scan(&r))
        .unwrap_or_default()
        .into_iter()
        .map(|c| {
            let children = c.templates.iter().map(|t| PItem::new(t.clone(), Cmd::NewTemplate(format!("{}/{t}", c.name)))).collect();
            PItem { children, ..PItem::new(c.name, Cmd::Nothing) }
        })
        .collect();
    items.push(PItem::new(crate::templates::EMPTY, Cmd::NewTemplate(crate::templates::EMPTY.into())));
    items
}

impl App {
    /// FILE ▸ Restore backup. Validate the newest snapshot before replacing the open project.
    pub fn revert_to_backup(&mut self) {
        const TITLE: &str = "Restore backup...";
        let Some(path) = self.state.session.path.clone() else { return };
        let name = crate::backup::project_name(Some(&path));
        let mut dirs: Vec<PathBuf> = crate::data_folder::backup_folder(&self.state.session, Some(&path)).into_iter().collect();
        // The Location setting controls new writes. Older backups may be in either folder.
        let data_backup = crate::data_folder::resolve(&self.state.session.project, Some(&path))
            .map(|folder| folder.join(crate::data_folder::BACKUP_DIR));
        for folder in crate::backup::folder().into_iter().chain(data_backup) {
            if !dirs.contains(&folder) {
                dirs.push(folder);
            }
        }
        let scoped: Vec<_> = dirs.iter().map(|dir| crate::backup::project_folder(dir, &path)).collect();
        let candidates = backup_candidates(&scoped, &name).into_iter().map(|p| (p, false))
            .chain(backup_candidates(&dirs, &name).into_iter().map(|p| (p, true)));
        let mut unreadable = None;
        for (backup, legacy) in candidates {
            if let Err((e, _)) = crate::project_io::read(&backup) {
                unreadable.get_or_insert(e);
                continue;
            }
            if unreadable.is_none() && !legacy {
                return self.ask_discard("restoring a backup", Next::Revert(backup));
            }
            let problem = if unreadable.is_some() { "The newest backup could not be opened. " } else { "" };
            let identity = if legacy { "This older backup is associated with the project by its filename.\n\n" } else { "" };
            let name = backup.file_name().unwrap_or(backup.as_os_str()).to_string_lossy();
            let prompt = spans(&[problem, identity, "Restore ", &name, "?"]);
            let message = Msg::new(Kind::Question, TITLE, prompt, &[Answer::Yes, Answer::Cancel], Then::RestoreBackup(backup))
                .labelled(&["Restore backup", "Cancel"]);
            return self.show_msg(message);
        }
        let file = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        match unreadable {
            Some(error) => self.tell(Kind::Error, TITLE, spans(&["No readable backup of ", &file, " was found.\n\n", &error])),
            None => self.tell(Kind::Info, TITLE, spans(&["There is no backup of ", &file, "."])),
        }
    }

    /// The revert goes on: backup `b` is opened as the project, keeping the project's file and name (Save writes it
    /// over the project file); the project counts as changed. It is not a recent or last used project.
    pub fn revert_from(&mut self, b: PathBuf) {
        let Some(own) = self.state.session.path.clone() else { return };
        if !self.open_project_file(&b, crate::app::ProjectOrigin::Backup(Some(own))) {
            return;
        }
        // The project file still holds the last save: unsaved until saved again.
        self.state.session.saved.1 = f64::NAN;
        let n = b.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        self.state.message = Some(format!("Reverted to {n}"));
    }

    /// FILE ▸ Save as template...: the save dialog, in the Templates folder's User category, for the template's name.
    pub fn save_template_dialog(&mut self) {
        use crate::filedlg::{FileDlg, Mode};
        let Some(root) = crate::templates::root() else {
            self.state.message = Some("Save as template: no user folder".into());
            return;
        };
        let start = root.join(USER_CATEGORY);
        let _ = std::fs::create_dir_all(&start);
        let name = format!("{}.{EXT}", crate::backup::project_name(self.state.session.path.as_deref()));
        let dlg = FileDlg::new(Mode::Save, "Save as template", "template", Then::SaveTemplate).filter("Lemon Studio project", &[EXT]).start(Some(&start)).name(&name);
        self.file_dialog(dlg);
    }

    /// The template's name was given (`chosen`, from the save dialog): a copy of the project is written as that
    /// template (`template_target`); the project keeps its file and name.
    pub fn template_chosen(&mut self, chosen: PathBuf) {
        let Some(root) = crate::templates::root() else { return };
        let target = template_target(&root, &chosen);
        if let Some(Err(e)) = target.parent().map(std::fs::create_dir_all) {
            self.state.message = Some(format!("Save as template failed: {e}"));
            return;
        }
        let name = target.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        self.state.message = Some(match self.save_copy(target) {
            Some(Ok(())) => format!("Saved the template {name}"),
            Some(Err(e)) => format!("Save as template failed: {e}"),
            None => "Save as template: wait for the project to load or the export to end".into(),
        });
    }

    /// A row of New from template ▸ (`Cmd::NewTemplate`: "Empty" or "<category>/<template>"): after the unsaved changes
    /// question as New asks it, a new untitled project from it.
    pub fn pick_new_template(&mut self, pick: &str) {
        let file = pick.split_once('/').and_then(|(cat, name)| Some(crate::templates::file_in(&crate::templates::root()?, cat, name)));
        self.ask_discard("starting a new project", Next::Template(file));
    }

    /// The new project from template `file` (None: Empty, or a template that does not load: the built-in project); the
    /// New project form follows as after New.
    pub fn new_from_pick(&mut self, file: Option<PathBuf>) {
        let name = file.as_deref().and_then(Path::file_stem).map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        if !file.is_some_and(|f| self.new_from_file(&f, &name)) {
            self.empty_project();
        }
        self.offer_new_form();
    }

    /// FILE ▸ Save to new project folder...: a folder picker, starting in the project's folder, for where the new
    /// folder goes.
    pub fn new_folder_dialog(&mut self) {
        use crate::filedlg::{FileDlg, Mode};
        let Some(path) = self.state.session.path.clone() else { return };
        let dlg = FileDlg::new(Mode::Folder, "Save to new project folder", "project folder", Then::NewProjectFolder).start(path.parent());
        self.file_dialog(dlg);
    }

    /// The place was picked (`root`): the project is saved as `<root>/<name>/<name>.lemon`, named after the project, that
    /// new folder its data folder (the used samples copied there while Copy used samples to the project folder is on). A
    /// project file already there is refused.
    pub fn new_folder_chosen(&mut self, root: PathBuf) {
        use crate::data_folder_ui::{self, SampleCopies};

        const TITLE: &str = "Save to new project folder";
        let name = crate::backup::project_name(self.state.session.path.as_deref());
        let dir = root.join(&name);
        let file = dir.join(format!("{name}.{EXT}"));
        if file.exists() {
            return self.tell(Kind::Warning, TITLE, spans(&["", &file.display().to_string(), " already exists. Nothing was saved."]));
        }
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return self.tell(Kind::Error, TITLE, spans(&["", &dir.display().to_string(), &format!(" could not be made: {e}")]));
        }
        let copies = if crate::prefs::check(&crate::prefs::COPY_USED_SAMPLES) {
            SampleCopies::prepare(&mut self.state, &dir)
        } else {
            SampleCopies::default()
        };
        let relative = (crate::data_folder::choice(&self.state.session.project) == DataFolder::NONE).then_some(DataFolder::RELATIVE);
        let folder = crate::data_folder::folder_text(&dir);
        let mut apply = |project: &mut os_model::Project| {
            let data = project.data_folder.get_or_insert_with(DataFolder::default);
            if let Some(choice) = relative {
                data.choice = choice;
            }
            data.folder.clone_from(&folder);
            copies.write_paths(project);
        };
        if !self.save_to_with(file, &mut apply) {
            return;
        }
        copies.adopt(&mut self.state);
        data_folder_ui::put(&mut self.state, relative, Some(folder.clone()));
        apply(&mut self.state.session.saved.0);
        crate::missing_ui::apply(self);
        data_folder_ui::reread(&self.state);
    }

    /// FILE / TOOLS ▸ Clean up and save. An imported FLP first needs a native save.
    pub fn delete_unused_ask(&mut self) {
        self.delete_unused_confirm(false);
    }

    /// Asks about the unused files in the data folder, or saves directly if none were found.
    pub(crate) fn delete_unused_confirm(&mut self, already_saved: bool) {
        const TITLE: &str = "Clean up";
        let Some(path) = self.state.session.path.clone() else { return };
        if is_flp(&path) {
            return self.save_file_dialog(Some(Next::CleanUp));
        }
        let dir = crate::data_folder_ui::folder(&self.state).filter(|d| d.is_dir());
        if let Some(d) = dir.as_ref().filter(|d| shared_folder(d, &path)) {
            let text = spans(&["The data folder ", &d.display().to_string(), " holds other projects too: no files were deleted."]);
            return self.tell(Kind::Warning, TITLE, text);
        }
        let files = dir.as_deref().map(|d| unused_files(d, &media_files(&self.state.session))).unwrap_or_default();
        if files.is_empty() {
            if already_saved || self.save_to_result(path) {
                self.prefix_message("No unused files");
            }
            return;
        }
        let d = dir.expect("files were found in it");
        let mut text = vec![(format!("Save the project, then delete these {} unused files from its data folder?\n", files.len()), false)];
        for f in files.iter().take(LISTED) {
            text.push(("\n".into(), false));
            text.push((f.strip_prefix(&d).unwrap_or(f).display().to_string(), true));
        }
        if files.len() > LISTED {
            text.push((format!("\nand {} more", files.len() - LISTED), false));
        }
        self.show_msg(Msg::new(Kind::Question, TITLE, text, &[Answer::Yes, Answer::No], Then::DeleteUnused(files)));
    }

    /// Yes saves the project before removing any confirmed files that are still unused.
    pub fn delete_unused_done(&mut self, files: Vec<PathBuf>, reply: &Reply) {
        if *reply != Reply::Button(Answer::Yes) {
            return;
        }
        let Some(path) = self.state.session.path.clone() else { return };
        let Some(dir) = crate::data_folder_ui::folder(&self.state) else { return };
        if is_flp(&path) || shared_folder(&dir, &path) || !self.save_to_result(path) {
            return;
        }
        let current = unused_files(&dir, &media_files(&self.state.session));
        let files: Vec<_> = files.into_iter().filter(|f| current.binary_search(f).is_ok()).collect();
        if files.is_empty() {
            self.prefix_message("No confirmed unused files");
            return;
        }
        let failed = files.iter().filter(|f| std::fs::remove_file(f).is_err()).count();
        let done = files.len() - failed;
        match failed {
            0 => self.prefix_message(&format!("Deleted {done} unused files")),
            n => self.prefix_message(&format!("Deleted {done} unused files ({n} could not be deleted)")),
        }
    }

    /// `what` goes before the message the save left: "<what>. Saved ...".
    fn prefix_message(&mut self, what: &str) {
        let m = self.state.message.take().unwrap_or_default();
        self.state.message = Some(if m.is_empty() { what.to_string() } else { format!("{what}. {m}") });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(m: u32, d: u32, h: u32, min: u32) -> chrono::NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, m, d).unwrap().and_hms_opt(h, min, 0).unwrap()
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("os_projfiles_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn importing_an_older_layout_reports_conversion_and_native_reopen_does_not() {
        use os_flp::{Chunk, ChunkBody, Event, FlpFile, Header, Tag, Value};

        let dir = scratch("import-layout-message");
        let source = dir.join("Older.flp");
        let saved = dir.join("Converted.lemon");
        let opaque = Chunk { tag: Tag(*b"Xtra"), body: ChunkBody::Raw(vec![0x5a, 0xa5]) };
        let input = FlpFile {
            chunks: vec![
                Chunk { tag: Tag::HEADER, body: ChunkBody::Header(Header { raw: vec![0, 0, 1, 0, 96, 0] }) },
                Chunk { tag: Tag::DATA, body: ChunkBody::Events(vec![
                    Event::new(199, Value::var(b"20.8.4.2576\0")),
                    Event::new(64, Value::U16(0)),
                    Event::new(21, Value::U8(0)),
                ]) },
                opaque.clone(),
            ],
            trailing: Vec::new(),
        }.to_bytes().unwrap();
        std::fs::write(&source, &input).unwrap();

        let mut app = App::new(None);
        app.open(source.clone());
        let message = app.state.message.as_deref().unwrap();
        assert!(message.contains("converted the older FLP layout"), "{message}");
        assert_eq!(app.state.session.path.as_deref(), Some(source.as_path()));
        assert!(!app.unsaved());
        assert!(app.save_to_result(saved.clone()));
        let mut reopened = App::new(None);
        reopened.open(saved.clone());
        assert!(!reopened.state.message.as_deref().unwrap().contains("converted the older FLP layout"));
        assert_eq!(reopened.state.session.path.as_deref(), Some(saved.as_path()));
        assert!(reopened.state.session.file.as_ref().unwrap().chunks.contains(&opaque));
        assert_eq!(std::fs::read(source).unwrap(), input);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_as_cannot_retarget_a_missing_package_sample_to_another_file() {
        use crate::app::Action;
        use crate::dialog::{Body, DHit};
        use crate::views::menus::{FILE_OPEN, FILE_SAVE_AS};

        let dir = scratch("missing-copy-media");
        let source_dir = dir.join("Original");
        let output = dir.join("New location");
        let library = dir.join("Recovered library");
        for folder in [&source_dir, &output, &library] { std::fs::create_dir(folder).unwrap(); }
        let source = source_dir.join("Song.lemon");
        let copy = output.join("Copy.lemon");
        let decoy = output.join("Take.wav");
        let correct = library.join("Take.wav");
        for (path, level) in [(&decoy, -0.25), (&correct, 0.25)] {
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), 44_100, &[level; 512]).unwrap();
        }
        let decoy_bytes = std::fs::read(&decoy).unwrap();
        let correct_bytes = std::fs::read(&correct).unwrap();
        let mut seed = App::new(None);
        crate::rack::set_step(&mut seed.state, 0, 0, true);
        seed.state.session.project.get_mut().channels[0].sample_path = Some("./Take.wav".into());
        assert!(seed.save_to_result(source.clone()));
        let source_bytes = std::fs::read(&source).unwrap();

        let choose = |app: &mut App, path: &Path| {
            let Body::File(file) = &mut app.state.dialogs.last_mut().unwrap().body else { panic!("file picker") };
            file.name.set(path.to_str().unwrap());
            app.dialog_click(DHit::Accept);
        };
        let resolved = |app: &App| {
            let stored = app.state.session.project.channels[0].sample_path.as_deref().unwrap();
            PathBuf::from(crate::plugins::resolve_sample(&app.state.session.settings, stored))
        };
        crate::dialog::fake::live(true);
        let mut app = App::new(None);
        app.act(Action::MenuItem(0, FILE_OPEN));
        choose(&mut app, &source);
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.loading() {
            assert!(std::time::Instant::now() < limit, "the original should finish opening");
            app.tick();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(crate::missing_ui::missing_samples(&app.state).len(), 1);
        app.dialog_click(DHit::Button(1));
        assert!(!app.modal_open());
        app.state.set_tempo(151.0);
        let model = app.state.session.project.clone();
        let history = app.state.session.history.changes();
        app.act(Action::MenuItem(0, FILE_SAVE_AS));
        choose(&mut app, &copy);
        if copy.is_file() {
            let reopened = App::new(Some(copy.clone()));
            let wave = os_engine::sample::load_shared(&resolved(&reopened)).unwrap();
            panic!("Save As published a project that substituted PCM {} for its missing sample", wave.left[0]);
        }
        assert!(app.state.message.as_deref().is_some_and(|m| m.contains("Take.wav") && m.starts_with("Save failed")));
        assert_eq!(app.state.session.path.as_deref(), Some(source.as_path()));
        assert_eq!(app.state.session.project, model);
        assert_eq!(app.state.session.history.changes(), history);
        assert!(app.unsaved());
        assert!(std::fs::read(&source).unwrap() == source_bytes);
        assert_eq!(std::fs::read(&decoy).unwrap(), decoy_bytes);

        crate::rack::run(&mut app, crate::rack::RCmd::LoadSample(0));
        choose(&mut app, &correct);
        assert_eq!(app.state.session.history.changes(), history + 1);
        app.act(Action::MenuItem(0, FILE_SAVE_AS));
        choose(&mut app, &copy);
        assert_eq!(app.state.session.path.as_deref(), Some(copy.as_path()));
        assert!(!app.unsaved());
        let reopened = App::new(Some(copy));
        assert_eq!(reopened.state.tempo(), 151.0);
        assert_eq!(resolved(&reopened), correct);
        assert_eq!(os_engine::sample::load_shared(&resolved(&reopened)).unwrap().left[0], 0.25);
        let project = &reopened.state.session.project;
        let mut library = os_engine::sample::SampleLibrary::default();
        let mut engine = os_engine::Engine::new(project, &mut library, 44_100, os_engine::PlayMode::Pattern(project.patterns[0].number));
        let audio = engine.render_all(256);
        let peak = audio.iter().copied().fold(0.0_f32, f32::max);
        assert!(peak > 0.01, "the reopened pattern should play the relinked positive PCM, got peak {peak}");
        assert!(std::fs::read(source).unwrap() == source_bytes);
        assert_eq!(std::fs::read(decoy).unwrap(), decoy_bytes);
        assert_eq!(std::fs::read(correct).unwrap(), correct_bytes);
        crate::dialog::fake::live(false);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_project_file_link_uses_the_targets_media_on_open_and_save_as() {
        let dir = scratch("linked-project-media");
        let package = dir.join("Package");
        let links = dir.join("Shortcuts");
        std::fs::create_dir(&package).unwrap();
        std::fs::create_dir(&links).unwrap();
        let wave = package.join("Take.wav");
        let decoy = links.join("Take.wav");
        for (path, level) in [(&wave, 0.25), (&decoy, -0.25)] {
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(path).unwrap(), 44_100, &[level; 512]).unwrap();
        }
        let wave_bytes = std::fs::read(&wave).unwrap();
        let decoy_bytes = std::fs::read(&decoy).unwrap();
        let original = package.join("Song.lemon");
        let alias = links.join("Linked.lemon");
        let mut seed = App::new(None);
        seed.state.session.project.get_mut().channels[0].sample_path = Some("./Take.wav".into());
        seed.set_data_folder_choice(DataFolder::RELATIVE);
        assert!(seed.save_to_result(original.clone()));
        let bytes = std::fs::read(&original).unwrap();
        std::os::unix::fs::symlink(&original, &alias).unwrap();

        let choose = |app: &mut App, path: &Path| {
            let crate::dialog::Body::File(file) = &mut app.state.dialogs.last_mut().unwrap().body else { panic!("file picker") };
            file.name.set(path.to_str().unwrap());
            app.dialog_click(crate::dialog::DHit::Accept);
        };
        crate::dialog::fake::live(true);
        let mut app = App::new(None);
        app.act(crate::app::Action::MenuItem(0, crate::views::menus::FILE_OPEN));
        choose(&mut app, &alias);
        assert_eq!(app.state.session.path.as_deref(), Some(alias.as_path()));
        let audio = |session: &crate::session::Session| {
            let stored = session.project.channels[0].sample_path.as_deref().unwrap();
            let path = crate::plugins::resolve_sample(&session.settings, stored);
            os_engine::sample::load_shared(Path::new(&path)).unwrap().left[0]
        };
        assert_eq!(audio(&app.state.session), 0.25);
        assert_eq!(crate::missing_ui::search_folders(&app.state), [package.clone(), package.join(crate::data_folder::SAMPLES_DIR)]);
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.loading() {
            assert!(std::time::Instant::now() < limit, "the linked project should finish loading");
            app.tick();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        app.state.set_tempo(148.0);
        let saved_as = links.join("Copy.lemon");
        app.act(crate::app::Action::MenuItem(0, crate::views::menus::FILE_SAVE_AS));
        choose(&mut app, &saved_as);
        let reopened = App::new(Some(saved_as));
        assert_eq!(reopened.state.tempo(), 148.0);
        assert_eq!(audio(&reopened.state.session), 0.25);

        let settings = reopened.state.session.settings.clone();
        let mut headless = crate::session::Session::new(crate::projects::empty_project(&settings),
            crate::transport::Transport::new(None), settings);
        crate::project_io::open_headless(&mut headless, &alias).unwrap();
        assert_eq!(headless.path.as_deref(), Some(alias.as_path()));
        assert_eq!(audio(&headless), 0.25);
        assert_eq!(std::fs::read_link(&alias).unwrap(), original);
        assert!(std::fs::read(&original).unwrap() == bytes);
        assert_eq!(std::fs::read(&wave).unwrap(), wave_bytes);
        assert_eq!(std::fs::read(&decoy).unwrap(), decoy_bytes);
        crate::dialog::fake::live(false);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn saving_an_flp_opened_through_a_native_named_link_keeps_its_source() {
        use crate::app::Action;
        use crate::dialog::{Body, DHit};
        use crate::views::menus::{FILE_OPEN, FILE_SAVE};

        let dir = scratch("linked-flp-save");
        let package = dir.join("Original");
        let chooser = dir.join("Shortcuts");
        std::fs::create_dir(&package).unwrap();
        std::fs::create_dir(&chooser).unwrap();
        let source = package.join("Song.flp");
        let wave = package.join("Take.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wave).unwrap(), 44_100, &[0.25; 512]).unwrap();
        let wave_bytes = std::fs::read(&wave).unwrap();
        let alias = chooser.join("Linked.lemon");
        let other_alias = chooser.join("Original.lemon");
        let mut seed = App::new(None);
        seed.state.session.project.get_mut().channels[0].sample_path = Some("./Take.wav".into());
        assert!(seed.save_to_result(source.clone()));
        let bytes = std::fs::read(&source).unwrap();
        assert!(!os_flp::lemon::is_lemon(&crate::project_io::read(&source).unwrap().0));
        std::os::unix::fs::symlink(&source, &alias).unwrap();
        std::os::unix::fs::symlink(&source, &other_alias).unwrap();

        let choose = |app: &mut App, path: &Path| {
            let Body::File(file) = &mut app.state.dialogs.last_mut().unwrap().body else { panic!("file picker") };
            file.name.set(path.to_str().unwrap());
            app.dialog_click(DHit::Accept);
        };
        crate::dialog::fake::live(true);
        let mut app = App::new(None);
        app.act(Action::MenuItem(0, FILE_OPEN));
        choose(&mut app, &alias);
        assert_eq!(app.state.session.path.as_deref(), Some(alias.as_path()));
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.loading() {
            assert!(std::time::Instant::now() < limit, "the linked FLP should finish opening");
            app.tick();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        app.state.set_tempo(155.0);
        app.act(Action::MenuItem(0, FILE_SAVE));
        assert!(std::fs::read(&source).unwrap() == bytes, "Save rewrote the original FLP through its link");
        assert!(app.modal_open() && app.unsaved());
        choose(&mut app, &other_alias);
        app.dialog_click(DHit::Button(0));
        assert!(app.state.message.as_deref().is_some_and(|m| m.starts_with("Save failed")));
        assert_eq!(app.state.session.path.as_deref(), Some(alias.as_path()));
        assert!(app.unsaved() && app.state.tempo() == 155.0);
        assert!(std::fs::read(&source).unwrap() == bytes);

        app.act(Action::MenuItem(0, FILE_SAVE));
        app.dialog_click(DHit::Accept);
        let native = chooser.join("Linked (converted).lemon");
        assert_eq!(app.state.session.path.as_deref(), Some(native.as_path()));
        let reopened = App::new(Some(native));
        assert_eq!(reopened.state.tempo(), 155.0);
        assert!(os_flp::lemon::is_lemon(reopened.state.session.file.as_ref().unwrap()));
        let stored = reopened.state.session.project.channels[0].sample_path.as_deref().unwrap();
        let resolved = crate::plugins::resolve_sample(&reopened.state.session.settings, stored);
        assert_eq!(Path::new(&resolved), wave);
        assert_eq!(os_engine::sample::load_shared(Path::new(&resolved)).unwrap().left[0], 0.25);
        assert!(std::fs::read(&source).unwrap() == bytes);
        assert_eq!(std::fs::read(&wave).unwrap(), wave_bytes);
        assert_eq!(std::fs::read_link(&alias).unwrap(), source);
        assert_eq!(std::fs::read_link(&other_alias).unwrap(), source);
        crate::dialog::fake::live(false);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Revert opens the newest backup under the project's own path, as a change; with no backup, a box and nothing else.
    #[test]
    fn revert_opens_the_newest_backup() {
        let dir = scratch("revert");
        let bk = dir.join("bk");
        std::fs::create_dir_all(&bk).unwrap();
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = Some(bk.clone()));
        let song = dir.join("song.flp");
        let mut app = App::new(None);
        app.state.set_tempo(111.0);
        app.save_to(song.clone());
        app.revert_to_backup();
        assert!(app.modal_open(), "no backup: a box says so");
        app.state.dialogs.clear();
        assert_eq!(app.state.tempo(), 111.0);
        app.state.set_tempo(123.0);
        // Later than the "overwritten on" copy the next save makes now.
        assert_eq!(app.write_backup(at(12, 31, 23, 59)).map(|r| r.is_ok()), Some(true));
        app.state.set_tempo(150.0);
        app.save_to(song.clone());
        app.revert_to_backup();
        assert_eq!(app.state.tempo(), 123.0, "the backup is open");
        assert_eq!(app.state.session.path.as_deref(), Some(song.as_path()), "under the project's own name");
        assert!(app.unsaved(), "the project file still holds the last save");
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_offers_an_older_readable_backup_and_uses_the_original_media_folder() {
        let dir = scratch("revert-corrupt");
        let base = dir.join("backups");
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = Some(base.clone()));
        let source = dir.join("Song.lemon");
        let sample = dir.join("Tone.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&sample).unwrap(), 44_100, &[0.4; 882]).unwrap();
        let mut app = App::new(None);
        app.state.session.project.get_mut().channels[0].sample_path = Some("./Tone.wav".into());
        app.state.set_tempo(117.0);
        app.save_to(source.clone());
        let source_bytes = std::fs::read(&source).unwrap();
        let scoped = crate::backup::project_folder(&base, &source);
        std::fs::create_dir_all(&scoped).unwrap();
        let earlier = scoped.join(crate::backup::file_name("Song", "overwritten", at(11, 5, 10, 0)));
        let newest = scoped.join(crate::backup::file_name("Song", "autosaved", at(11, 5, 11, 0)));
        std::fs::write(&earlier, &source_bytes).unwrap();
        std::fs::write(&newest, b"truncated backup").unwrap();
        app.state.set_tempo(159.0);

        let check_question = |app: &App| {
            let crate::dialog::Body::Msg(message) = &app.state.dialogs.last().expect("an explicit fallback").body
                else { panic!("expected a recovery question") };
            assert!(message.plain().contains(earlier.file_name().unwrap().to_str().unwrap()));
            assert_eq!(app.state.tempo(), 159.0);
        };
        app.revert_to_backup();
        check_question(&app);
        app.dialog_click(crate::dialog::DHit::Button(1));
        assert_eq!(app.state.tempo(), 159.0);
        assert!(!app.modal_open());
        app.revert_to_backup();
        check_question(&app);
        app.dialog_click(crate::dialog::DHit::Button(0));
        assert_eq!(app.state.tempo(), 117.0);
        assert_eq!(app.state.session.path.as_deref(), Some(source.as_path()));
        assert!(app.unsaved());
        assert_eq!(std::fs::read(&source).unwrap(), source_bytes);
        let recorded = app.state.session.project.channels[0].sample_path.as_deref().unwrap();
        let path = crate::plugins::resolve_sample(&app.state.session.settings, recorded);
        assert_eq!(Path::new(&path), sample);
        assert_eq!(std::fs::read(&newest).unwrap(), b"truncated backup");
        os_engine::sample::set_thread_search_folders(Vec::new());
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restore_uses_the_latest_version_overwritten_in_the_same_minute() {
        let dir = scratch("revert-save-sequence");
        let backups = dir.join("backups");
        crate::backup::TEST_DIR.with(|value| *value.borrow_mut() = Some(backups.clone()));
        crate::backup::TEST_OVERWRITE_TIME.set(Some(at(12, 3, 10, 55)));
        let source = dir.join("Song.lemon");
        let mut app = App::new(None);
        crate::rack::set_step(&mut app.state, 0, 0, true);
        let mut versions = Vec::new();
        for (name, level, tempo) in [("First", -0.25, 120.0), ("Second", 0.25, 130.0), ("Third", -0.5, 140.0)] {
            let path = dir.join(format!("{name}.wav"));
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), 44_100, &[level; 512]).unwrap();
            crate::data_folder_ui::put_sample_path(&mut app.state, 0, &format!("./{name}.wav"));
            app.state.set_tempo(tempo);
            if versions.is_empty() {
                assert!(app.save_to_result(source.clone()));
            } else {
                app.act(crate::app::Action::MenuItem(0, crate::views::menus::FILE_SAVE));
                assert!(!app.unsaved());
            }
            versions.push(std::fs::read(&source).unwrap());
        }
        app.revert_to_backup();
        let project = &app.state.session.project;
        let mut library = os_engine::sample::SampleLibrary::default();
        let mut engine = os_engine::Engine::new(project, &mut library, 44_100, os_engine::PlayMode::Pattern(project.patterns[0].number));
        let audio = engine.render_all(256);
        let peak = audio.iter().copied().fold(0.0_f32, f32::max);
        assert!(peak > 0.01, "Restore should play the immediately previous +0.25 PCM at 130 BPM, got peak {peak} at {} BPM", app.state.tempo());
        assert_eq!(app.state.tempo(), 130.0);
        assert_eq!(app.state.session.path.as_deref(), Some(source.as_path()));
        assert!(app.unsaved());
        assert!(std::fs::read(&source).unwrap() == versions[2]);
        let paths = backup_candidates(&[crate::backup::project_folder(&backups, &source)], "Song");
        assert_eq!(paths.len(), 2);
        assert!(std::fs::read(&paths[0]).unwrap() == versions[1]);
        assert!(std::fs::read(&paths[1]).unwrap() == versions[0]);
        crate::backup::TEST_OVERWRITE_TIME.set(None);
        crate::backup::TEST_DIR.with(|value| *value.borrow_mut() = None);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restore_finds_project_data_backups_after_switching_to_the_global_folder() {
        use crate::app::Action;
        use crate::data_folder_ui;
        use crate::prefs::{self, BACKUP_LOCATION};
        use crate::views::settings::{self, SAct};

        let dir = scratch("revert-backup-location");
        let global = dir.join("Global backups");
        let data = dir.join("Data");
        std::fs::create_dir(&data).unwrap();
        crate::backup::TEST_DIR.with(|value| *value.borrow_mut() = Some(global.clone()));
        prefs::set_choice(&BACKUP_LOCATION, 1);
        let source = dir.join("Song.lemon");
        let mut app = App::new(None);
        crate::rack::set_step(&mut app.state, 0, 0, true);
        for (name, level) in [("Saved.wav", -0.25), ("Autosave.wav", 0.25)] {
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(dir.join(name)).unwrap(), 44_100, &[level; 512]).unwrap();
        }
        data_folder_ui::put(&mut app.state, Some(DataFolder::SPECIFIED), Some(data.to_str().unwrap().to_owned()));
        data_folder_ui::put_sample_path(&mut app.state, 0, "./Saved.wav");
        app.state.set_tempo(120.0);
        assert!(app.save_to_result(source.clone()));
        let saved_bytes = std::fs::read(&source).unwrap();
        data_folder_ui::put_sample_path(&mut app.state, 0, "./Autosave.wav");
        app.state.set_tempo(130.0);
        let backup = app.write_backup(at(12, 3, 11, 0)).unwrap().unwrap();
        assert!(backup.starts_with(data.join(crate::data_folder::BACKUP_DIR)));
        let backup_bytes = std::fs::read(&backup).unwrap();

        app.open_settings(settings::FILE);
        app.act(Action::Settings(SAct::Combo(BACKUP_LOCATION.label, 100.0, 100.0)));
        let choices = &app.state.playlist.popup.as_ref().unwrap().items;
        let global_choice = choices.iter().position(|row| row.label == BACKUP_LOCATION.choices[0]).unwrap();
        app.act(Action::PlPopup(global_choice));
        drop(app);

        let mut reopened = App::new(Some(source.clone()));
        assert_eq!(reopened.state.session.settings.index(&BACKUP_LOCATION), 0);
        reopened.revert_to_backup();
        assert_eq!(reopened.state.tempo(), 130.0, "Restore should find the original data-folder backup after changing where new backups go");
        let project = &reopened.state.session.project;
        let mut library = os_engine::sample::SampleLibrary::default();
        let mut engine = os_engine::Engine::new(project, &mut library, 44_100, os_engine::PlayMode::Pattern(project.patterns[0].number));
        let audio = engine.render_all(256);
        let peak = audio.iter().copied().fold(0.0_f32, f32::max);
        assert!(peak > 0.01, "the restored pattern should play the autosaved positive sample");
        assert!(std::fs::read(&source).unwrap() == saved_bytes);
        assert!(std::fs::read(&backup).unwrap() == backup_bytes);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.loading() {
            assert!(std::time::Instant::now() < deadline, "the restored project should finish opening");
            reopened.tick();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(reopened.write_backup(at(12, 3, 11, 1)).unwrap().unwrap().starts_with(&global));
        prefs::set_choice(&BACKUP_LOCATION, BACKUP_LOCATION.default);
        crate::backup::TEST_DIR.with(|value| *value.borrow_mut() = None);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn older_flat_flp_backups_can_be_restored_explicitly() {
        let dir = scratch("revert-legacy");
        let base = dir.join("backups");
        std::fs::create_dir_all(&base).unwrap();
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = Some(base.clone()));
        let source = dir.join("Song.lemon");
        let legacy = base.join(crate::backup::file_name("Song", "autosaved", at(10, 3, 0, 0))).with_extension("flp");
        let mut fixture = App::new(None);
        fixture.state.set_tempo(105.0);
        fixture.save_to(legacy.clone());
        let mut app = App::new(None);
        app.state.set_tempo(137.0);
        app.save_to(source.clone());

        app.revert_to_backup();
        assert!(app.modal_open());
        assert_eq!(app.state.tempo(), 137.0);
        app.dialog_click(crate::dialog::DHit::Button(0));
        assert_eq!(app.state.tempo(), 105.0);
        assert_eq!(app.state.session.path.as_deref(), Some(source.as_path()));
        assert_eq!(crate::project_io::read(&source).unwrap().1.tempo, Some(137.0));
        assert!(legacy.is_file());
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Templates go to User, or to the category folder picked; New from template ▸ lists them by category, then Empty;
    /// a pick starts an untitled project from it.
    #[test]
    fn template_listing() {
        let root = scratch("tpl");
        assert_eq!(template_target(&root, &root.join("User").join("Mine.lemon")), root.join("User").join("Mine").join("Mine.lemon"));
        assert_eq!(template_target(&root, &root.join("Beats").join("Trap.lemon")), root.join("Beats").join("Trap").join("Trap.lemon"));
        assert_eq!(template_target(&root, &root.join("Beats").join("Trap").join("Trap.lemon")), root.join("Beats").join("Trap").join("Trap.lemon"));
        assert_eq!(template_target(&root, &std::env::temp_dir().join("Elsewhere.lemon")), root.join("User").join("Elsewhere").join("Elsewhere.lemon"));
        crate::templates::TEST_DIR.with(|d| *d.borrow_mut() = Some(root.clone()));
        let rows = template_items(&App::new(None).state);
        assert_eq!(rows.iter().map(|r| r.label.to_string()).collect::<Vec<_>>(), ["Empty"], "no templates: Empty alone");
        let mut app = App::new(None);
        app.state.set_tempo(97.0);
        let work = scratch("tpl_work");
        let song = work.join("song.lemon");
        app.save_to(song.clone());
        app.template_chosen(root.join("User").join("Slow.lemon"));
        assert_eq!(app.state.session.path.as_deref(), Some(song.as_path()), "the project keeps its file");
        assert!(root.join("User").join("Slow").join("Slow.lemon").is_file(), "{:?}", app.state.message);
        let rows = template_items(&app.state);
        assert_eq!(rows.iter().map(|r| r.label.to_string()).collect::<Vec<_>>(), ["User", "Empty"]);
        assert_eq!(rows[0].children.len(), 1);
        assert_eq!((rows[0].children[0].label.as_ref(), &rows[0].children[0].cmd), ("Slow", &Cmd::NewTemplate("User/Slow".into())));
        app.state.set_tempo(140.0);
        app.save_to(song.clone());
        app.pick_new_template("User/Slow");
        assert_eq!((app.state.tempo(), app.state.session.path.clone()), (97.0, None), "an untitled project from the template");
        assert!(!app.unsaved());
        // A template saved by the original (an FLP) is listed and opens too.
        let fl = root.join("User").join("Old");
        std::fs::create_dir_all(&fl).unwrap();
        app.state.set_tempo(88.0);
        app.save_to(fl.join("Old.flp"));
        assert!(template_items(&app.state)[0].children.iter().any(|r| r.label.as_ref() == "Old"));
        app.pick_new_template("User/Old");
        assert_eq!((app.state.tempo(), app.state.session.path.clone()), (88.0, None), "an untitled project from the FLP template");
        app.pick_new_template("Empty");
        assert_eq!((app.state.tempo(), app.state.session.path.clone()), (130.0, None), "the built-in project");
        crate::templates::TEST_DIR.with(|d| *d.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn saving_a_native_template_preserves_a_legacy_template_of_the_same_name() {
        let dir = scratch("legacy-template-save");
        let root = dir.join("Templates");
        let template = root.join("User/Old");
        let legacy = template.join("Old.flp");
        std::fs::create_dir_all(&template).unwrap();
        crate::templates::TEST_DIR.with(|d| *d.borrow_mut() = Some(root));
        let mut old = App::new(None);
        old.state.set_tempo(95.0);
        assert!(old.save_to_result(legacy.clone()));
        let legacy_bytes = std::fs::read(&legacy).unwrap();

        let work = dir.join("Work");
        std::fs::create_dir(&work).unwrap();
        let wave = work.join("Take.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&wave).unwrap(), 44_100, &[-0.25; 512]).unwrap();
        let mut app = App::new(None);
        app.state.session.project.get_mut().channels[0].sample_path = Some("./Take.wav".into());
        let project = work.join("Old.lemon");
        assert!(app.save_to_result(project.clone()));
        let project_bytes = std::fs::read(&project).unwrap();
        app.state.set_tempo(144.0);

        crate::dialog::fake::live(true);
        app.save_template_dialog();
        app.dialog_click(crate::dialog::DHit::Accept);
        assert!(std::fs::read(&legacy).unwrap() == legacy_bytes, "the old FLP is still the original template");
        assert_eq!(std::fs::read(&project).unwrap(), project_bytes);
        assert_eq!(app.state.session.path.as_deref(), Some(project.as_path()));
        assert!(app.unsaved());
        let native = template.join("Old.lemon");
        let (file, _, _) = crate::project_io::read(&native).unwrap();
        assert!(os_flp::lemon::is_lemon(&file));

        app.pick_new_template("User/Old");
        app.dialog_click(crate::dialog::DHit::Button(1));
        assert_eq!(app.state.tempo(), 144.0);
        assert!(app.state.session.path.is_none());
        let stored = app.state.session.project.channels[0].sample_path.as_deref().unwrap();
        let resolved = crate::plugins::resolve_sample(&app.state.session.settings, stored);
        assert_eq!(Path::new(&resolved), wave);
        assert_eq!(os_engine::sample::load_shared(Path::new(&resolved)).unwrap().left[0], -0.25);
        crate::templates::TEST_DIR.with(|d| *d.borrow_mut() = None);
        crate::dialog::fake::live(false);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_a_template_confirms_replacement_at_its_actual_destination() {
        let dir = scratch("template-replace");
        let root = dir.join("Templates");
        let folder = root.join("User/Old");
        std::fs::create_dir_all(&folder).unwrap();
        crate::templates::TEST_DIR.with(|d| *d.borrow_mut() = Some(root));
        let mut app = App::new(None);
        let saved = folder.join("Old.lemon");
        assert!(app.save_to_result(saved.clone()));
        let original = std::fs::read(&saved).unwrap();
        app.state.set_tempo(155.0);

        crate::dialog::fake::live(true);
        app.save_template_dialog();
        app.dialog_click(crate::dialog::DHit::Accept);
        assert!(app.state.dialogs.last().is_some_and(|d| matches!(&d.body, crate::dialog::Body::Msg(m)
            if m.then == Then::Replace(saved.clone()))));
        app.dialog_click(crate::dialog::DHit::Button(1));
        assert!(std::fs::read(&saved).unwrap() == original);
        app.dialog_click(crate::dialog::DHit::Accept);
        app.dialog_click(crate::dialog::DHit::Button(0));
        assert_eq!(crate::project_io::read(&saved).unwrap().1.tempo, Some(155.0));
        assert!(app.unsaved());
        crate::dialog::fake::live(false);
        crate::templates::TEST_DIR.with(|d| *d.borrow_mut() = None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Save to new project folder: `<name>/<name>.lemon` in the folder picked, the data folder there; one already there
    /// is refused.
    #[test]
    fn new_project_folder() {
        let dir = scratch("newdir");
        let mut app = App::new(None);
        app.save_to(dir.join("Tune.flp"));
        app.new_folder_chosen(dir.clone());
        let file = dir.join("Tune").join("Tune.lemon");
        assert_eq!(app.state.session.path.as_deref(), Some(file.as_path()), "{:?}", app.state.message);
        assert!(file.is_file());
        assert_eq!(crate::data_folder_ui::folder(&app.state), Some(dir.join("Tune")));
        app.new_folder_chosen(dir.clone());
        assert!(app.modal_open(), "already there: refused");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_save_to_new_project_folder_keeps_live_paths_and_can_retry() {
        use crate::views::menus::{item_at, MenuCmd};
        use crate::views::settings::InfoField;

        let dir = scratch("new-folder-save-failure");
        let data = dir.join("Old data");
        let root = dir.join("New projects");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&root).unwrap();
        let source_wave = data.join("Take.wav");
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&source_wave).unwrap(), 44100, &[0.25; 8192]).unwrap();
        let wave_bytes = std::fs::read(&source_wave).unwrap();
        let source = dir.join("Song.lemon");
        let mut app = App::new(None);
        let project = crate::projects::empty_project(&app.state.session.settings);
        app.state.session.project = crate::locked::Locked::new(project);
        crate::control::command::Command::AddAudioClip {
            path: source_wave.to_str().unwrap().into(), track: 1, position: 0, mixer: None,
        }.apply(&mut app.state.session).unwrap();
        app.set_data_folder(&data);
        assert!(app.save_to_result(source.clone()));
        let source_bytes = std::fs::read(&source).unwrap();
        crate::project_info_ui::set_info(&mut app.state, &[(InfoField::Title, "Edited title")]);
        let before = app.state.session.project.clone();
        let history = app.state.session.history.done;
        let saved = app.state.session.saved.clone();
        let file = app.state.session.file.clone().unwrap();
        let mut damaged = file.clone();
        let header = damaged.chunks.iter().find(|chunk| chunk.tag == os_flp::Tag(*b"FLhd")).unwrap().clone();
        damaged.chunks.push(header);
        app.state.session.file = Some(damaged);
        crate::prefs::set_check(&crate::prefs::COPY_USED_SAMPLES, true);
        let item = (0..).map_while(|i| item_at(0, i).map(|entry| (i, entry)))
            .find(|(_, entry)| entry.cmd == MenuCmd::SaveToNewFolder).unwrap().0;
        let choose = |app: &mut App| {
            crate::dialog::fake::answer(Some(root.clone()));
            app.menu_item(0, item);
        };
        let target_data = root.join("Song");
        let target = target_data.join("Song.lemon");
        let copy = target_data.join("Samples/Take.wav");
        choose(&mut app);
        assert!(app.state.message.as_deref().is_some_and(|m| m.starts_with("Save failed")));
        assert!(!target.exists());
        assert_eq!(std::fs::read(&copy).unwrap(), wave_bytes);
        assert_eq!(app.state.session.path.as_deref(), Some(source.as_path()));
        assert_eq!(app.state.session.project, before);
        assert_eq!(app.state.session.saved, saved);
        assert_eq!(app.state.session.history.done, history);
        assert!(app.unsaved());

        app.state.session.file = Some(file);
        choose(&mut app);
        assert_eq!(app.state.session.path.as_deref(), Some(target.as_path()));
        assert!(!app.unsaved());
        assert_eq!(app.state.session.history.done, history);
        assert_eq!(std::fs::read(source).unwrap(), source_bytes);
        assert_eq!(std::fs::read(source_wave).unwrap(), wave_bytes);
        let opened = App::new(Some(target));
        assert_eq!(crate::data_folder_ui::folder(&opened.state), Some(target_data));
        assert_eq!(opened.state.session.project.info.title.as_deref(), Some("Edited title"));
        assert_eq!(opened.state.session.project.channels.last().unwrap().sample_path.as_deref(), copy.to_str());
        assert_eq!(os_engine::sample::load_shared(&copy).unwrap().left[0], 0.25);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Unused files: only the data folder's Samples, Recorded and Rendered, never what the project uses or project files;
    /// a folder with other projects is left alone. Yes deletes and saves.
    #[test]
    fn unused_file_finding() {
        let dir = scratch("unused");
        for f in ["Samples/kick.wav", "Samples/old.wav", "Samples/sub/deep.wav", "Recorded/take 1.wav", "Rendered/x.flp", "Backup/song (autosaved on 1-1-2026 at 0h00).flp", "loose.wav"] {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let used = [dir.join("samples").join("KICK.wav"), dir.join("Recorded").join("other.wav")];
        let used = if cfg!(windows) { used.to_vec() } else { vec![dir.join("Samples").join("kick.wav")] };
        let found = unused_files(&dir, &used);
        assert_eq!(found, [dir.join("Recorded").join("take 1.wav"), dir.join("Samples").join("old.wav"), dir.join("Samples").join("sub").join("deep.wav")]);
        // The project in the folder, with a channel on old.wav.
        let mut app = App::new(None);
        let song = dir.join("song.lemon");
        app.state.session.project.get_mut().data_folder = Some(DataFolder { choice: DataFolder::RELATIVE, folder: String::new() });
        app.save_to(song.clone());
        if let Some(ch) = app.state.session.project.get_mut().channels.first_mut() {
            ch.sample_path = Some(dir.join("Samples").join("old.wav").to_string_lossy().into_owned());
        }
        let left = unused_files(&dir, &media_files(&app.state.session));
        assert!(!left.contains(&dir.join("Samples").join("old.wav")) && left.contains(&dir.join("Samples").join("kick.wav")), "{left:?}");
        app.delete_unused_ask();
        assert!(app.modal_open(), "asked first");
        assert!(dir.join("Samples").join("kick.wav").is_file(), "nothing deleted before the answer");
        app.state.dialogs.clear();
        app.delete_unused_done(left.clone(), &Reply::Button(Answer::No));
        assert!(left.iter().all(|f| f.is_file()), "No: nothing deleted");
        app.delete_unused_done(left.clone(), &Reply::Button(Answer::Yes));
        assert!(left.iter().all(|f| !f.exists()));
        assert!(dir.join("Samples").join("old.wav").is_file() && dir.join("loose.wav").is_file() && song.is_file() && dir.join("Rendered").join("x.flp").is_file());
        assert!(!app.unsaved() && app.state.message.as_deref().is_some_and(|m| m.starts_with("Deleted")), "{:?}", app.state.message);
        // Another project in the folder: refused, nothing deleted.
        std::fs::write(dir.join("Samples").join("again.wav"), b"x").unwrap();
        std::fs::write(dir.join("other.flp"), b"x").unwrap();
        assert!(shared_folder(&dir, &song) && !shared_folder(&dir.join("Samples"), &song));
        app.delete_unused_ask();
        assert!(app.modal_open() && dir.join("Samples").join("again.wav").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_of_an_import_saves_a_native_copy() {
        let dir = scratch("cleanup_import");
        let original = dir.join("Original.flp");
        let converted = dir.join("Converted.lemon");
        App::new(None).save_to(original.clone());
        let bytes = std::fs::read(&original).unwrap();
        let mut app = App::new(Some(original.clone()));
        assert_eq!(app.state.session.path.as_ref(), Some(&original));
        app.state.set_tempo(149.0);

        let (_, count) = crate::dialog::fake::shown();
        crate::dialog::fake::answer(None);
        app.delete_unused_ask();
        assert_eq!(crate::dialog::fake::shown().1, count + 1);
        assert_eq!(std::fs::read(&original).unwrap(), bytes);
        assert!(app.unsaved());

        crate::dialog::fake::answer(Some(converted.clone()));
        app.delete_unused_ask();
        assert_eq!(app.state.session.path.as_ref(), Some(&converted));
        assert_eq!(crate::project_io::read(&converted).unwrap().1.tempo, Some(149.0));
        assert_eq!(std::fs::read(&original).unwrap(), bytes);
        assert!(!app.unsaved());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cleanup_leaves_media_when_the_project_cannot_be_saved() {
        let dir = scratch("cleanup_save_failure");
        let song = dir.join("song.lemon");
        let mut app = App::new(None);
        app.state.session.project.get_mut().data_folder = Some(DataFolder { choice: DataFolder::RELATIVE, folder: String::new() });
        app.save_to(song.clone());
        let original = std::fs::read(&song).unwrap();
        let backup = dir.join("previous");
        std::fs::rename(&song, &backup).unwrap();
        std::fs::create_dir(&song).unwrap();
        let samples = dir.join("Samples");
        std::fs::create_dir(&samples).unwrap();
        let unused = samples.join("unused.wav");
        std::fs::write(&unused, b"unique recording").unwrap();
        app.state.set_tempo(143.0);

        app.delete_unused_ask();
        assert!(app.modal_open());
        app.state.dialogs.clear();
        app.delete_unused_done(vec![unused.clone()], &Reply::Button(Answer::Yes));
        assert_eq!(std::fs::read(&unused).unwrap(), b"unique recording");
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        assert!(app.unsaved());
        assert_eq!(app.state.tempo(), 143.0);
        assert!(app.state.message.as_deref().is_some_and(|m| m.starts_with("Save failed")), "{:?}", app.state.message);

        std::fs::remove_dir(&song).unwrap();
        std::fs::rename(backup, &song).unwrap();
        app.delete_unused_done(vec![unused.clone()], &Reply::Button(Answer::Yes));
        assert!(!unused.exists());
        assert!(!app.unsaved());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_does_not_follow_a_linked_media_folder() {
        let dir = scratch("cleanup_symlink");
        let outside = scratch("cleanup_external");
        let external_sample = outside.join("external.wav");
        std::fs::write(&external_sample, b"other project").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("Samples")).unwrap();
        let recorded = dir.join("Recorded");
        std::fs::create_dir(&recorded).unwrap();
        let local = recorded.join("unused.wav");
        std::fs::write(&local, b"local").unwrap();

        assert_eq!(unused_files(&dir, &[]), vec![local]);
        assert_eq!(std::fs::read(external_sample).unwrap(), b"other project");
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_protects_a_sample_used_through_a_file_alias() {
        let dir = scratch("cleanup_alias");
        let samples = dir.join("Samples");
        std::fs::create_dir(&samples).unwrap();
        let actual = samples.join("Original.wav");
        let alias = dir.join("Alias.wav");
        std::fs::write(&actual, b"referenced sound").unwrap();
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        assert!(unused_files(&dir, &[alias]).is_empty());
        assert_eq!(std::fs::read(actual).unwrap(), b"referenced sound");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(all(feature = "stock-drum-sampler", feature = "stock-slicer", feature = "stock-soundfont", feature = "stock-trio"))]
    #[test]
    fn cleanup_protects_known_plugin_media() {
        let dir = scratch("cleanup_drum_pad");
        let samples = dir.join("Samples");
        std::fs::create_dir(&samples).unwrap();
        let pad = samples.join("Drums/Hit.wav");
        let loop_path = samples.join("Loops/Hit.wav");
        let shape = samples.join("Shapes/Hit.wav");
        let font = samples.join("Piano.sf2");
        let live_pad = samples.join("Live.wav");
        let unused = samples.join("Other/Hit.wav");
        let used = [&pad, &loop_path, &shape, &font];
        for file in used.into_iter().chain([&unused]) {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, file.to_str().unwrap().as_bytes()).unwrap();
        }
        os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&live_pad).unwrap(), 44_100, &[0.5; 882]).unwrap();
        let live_bytes = std::fs::read(&live_pad).unwrap();
        let mut app = App::new(None);
        app.state.session.settings.write(os_session::factory_folder::KEY, dir.to_str().unwrap());
        os_engine::sample::set_thread_search_folders(vec![dir.clone(), samples]);
        let project = app.state.session.project.get_mut();
        project.data_folder = Some(DataFolder { choice: DataFolder::RELATIVE, folder: String::new() });
        let mut drum = lemon_drum_sampler::state::State::default();
        drum.set_sample(0, "%FLStudioFactoryData%/Samples/Drums/Hit.wav");
        let drum_row = crate::projects::add_plugin_channel(project, os_session::drums::FILE_NAME);
        project.channels[drum_row].plugin_state = Some(drum.to_bytes());
        let mut slicer = lemon_slicer::state::State::default();
        slicer.set_path(loop_path.to_str().unwrap());
        let row = crate::projects::add_plugin_channel(project, os_session::slicer::FILE_NAME);
        project.channels[row].plugin_state = Some(slicer.to_bytes());
        let mut soundfont = lemon_soundfont::state::State::default();
        soundfont.set_path("./Piano.sf2");
        let row = crate::projects::add_plugin_channel(project, os_session::soundfont::FILE_NAME);
        project.channels[row].plugin_state = Some(soundfont.to_bytes());
        let row = crate::projects::add_plugin_channel(project, os_session::osc3::FILE_NAME);
        project.channels[row].sample_path = Some(shape.to_str().unwrap().into());
        app.save_to(dir.join("Song.lemon"));
        app.state.session.plugins.available = crate::plugins::builtin();
        app.sync_drums();
        assert!(app.state.session.hosted_rows.contains(&drum_row));
        drum.set_sample(1, live_pad.to_str().unwrap());
        let live_state = os_session::drums::plugin_state(&app.state.session.settings, &drum.to_bytes());
        assert!(app.state.session.plugins.set_state(drum_row, &live_state));

        assert_eq!(unused_files(&dir, &media_files(&app.state.session)), vec![unused.clone()]);
        let stale_confirmation = used.into_iter().chain([&live_pad, &unused]).cloned().collect();
        app.delete_unused_done(stale_confirmation, &Reply::Button(Answer::Yes));
        for file in used {
            assert_eq!(std::fs::read(file).unwrap(), file.to_str().unwrap().as_bytes());
        }
        assert_eq!(std::fs::read(live_pad).unwrap(), live_bytes);
        assert!(!unused.exists());
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The rows that need a saved project are greyed out until it is saved; Save as template... and New from
    /// template ▸ are not.
    #[test]
    fn rows_need_a_saved_project() {
        use crate::views::menus::{active, item_at, DELETE_UNUSED_LABEL, TOOLS_MENU};
        let mut app = App::new(None);
        let row = |menu: usize, label: &str| (0..200).find_map(|i| item_at(menu, i).filter(|it| it.label == label)).unwrap();
        let rows = [(0, "Restore backup..."), (0, "Save to new project folder..."), (0, DELETE_UNUSED_LABEL), (TOOLS_MENU, DELETE_UNUSED_LABEL)];
        for (m, l) in rows {
            assert!(!active(&app.state, m, row(m, l)), "{l}: never saved");
        }
        assert!(active(&app.state, 0, row(0, "Save as template...")) && active(&app.state, 0, row(0, "New from template")));
        app.state.session.path = Some(std::env::temp_dir().join("song.flp"));
        for (m, l) in rows {
            assert!(active(&app.state, m, row(m, l)), "{l}: saved");
        }
    }

    /// The newest backup of the name wins, across folders and both kinds; other names never count.
    #[test]
    fn backup_picking() {
        use crate::backup::file_name;
        let (a, b) = (scratch("bk_a"), scratch("bk_b"));
        assert_eq!(newest_backup(&[a.clone(), b.clone()], "song"), None, "no backup");
        for (dir, f) in [
            (&a, file_name("song", "autosaved", at(10, 1, 9, 5))),
            (&a, file_name("song", "autosaved", at(9, 30, 23, 59))),
            (&b, file_name("song", "overwritten", at(10, 1, 10, 0))),
            (&b, file_name("song2", "autosaved", at(12, 1, 0, 0))),
            (&a, file_name("son", "autosaved", at(12, 1, 0, 0))),
        ] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        assert_eq!(newest_backup(&[a.clone(), b.clone()], "song"), Some(b.join(file_name("song", "overwritten", at(10, 1, 10, 0)))));
        assert_eq!(newest_backup(std::slice::from_ref(&a), "song"), Some(a.join(file_name("song", "autosaved", at(10, 1, 9, 5)))));
        // A tie: the autosave.
        std::fs::write(a.join(file_name("song", "autosaved", at(10, 1, 10, 0))), b"x").unwrap();
        assert_eq!(newest_backup(&[b.clone(), a.clone()], "song"), Some(a.join(file_name("song", "autosaved", at(10, 1, 10, 0)))));
        for d in [a, b] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
