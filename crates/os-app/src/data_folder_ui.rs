// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! The interface's side of `crate::data_folder` (step 9: the session's side stays there).

#![allow(unused_imports)]
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use os_model::{DataFolder, Project};
use crate::app::{App, State};
use crate::dialog::{spans, Answer, Kind, Msg, Reply, Then};
#[allow(unused_imports)]
use crate::data_folder::*;

/// The data folder's choice (a `DataFolder` constant) and the folder as the file holds it, set as a change of the
/// project with no undo step of its own.
pub fn put(s: &mut State, choice: Option<u32>, folder: Option<String>) {
    let mut c = crate::control::command::Command::set_project();
    if let crate::control::command::Command::SetProject { data_folder_use, data_folder, .. } = &mut c {
        *data_folder_use = choice.map(|c| ["none", "relative", "specified"][c.min(2) as usize].to_string());
        *data_folder = folder;
    }
    if let Err(e) = crate::control_ui::run(s, vec![c]) {
        s.message = Some(e);
    }
}

/// Channel `row`'s sample file becomes `path`, the path alone (the file moved or was found), with no undo step.
pub fn put_sample_path(s: &mut State, row: usize, path: &str) {
    crate::control::settle_in(&mut s.session);
    let Some(id) = s.session.project.channels.get(row).map(|c| c.id.0) else { return };
    let mut c = crate::control::command::Command::set_channel(id);
    if let crate::control::command::Command::SetChannel { sample_path, .. } = &mut c {
        *sample_path = Some(path.to_string());
    }
    if let Err(e) = crate::control_ui::run(s, vec![c]) {
        s.message = Some(e);
    }
}

/// The open project's data folder (`resolve`).
pub fn folder(s: &State) -> Option<PathBuf> {
    resolve(&s.session.project, s.session.path.as_deref())
}

/// The path the Project page shows beside the folder button: the data folder with a trailing separator, or `(none)`.
pub fn path_text(s: &State) -> String {
    folder(s).map_or_else(|| NONE_TEXT.to_string(), |d| format!("{}{}", d.display(), std::path::MAIN_SEPARATOR))
}

/// Whether the native project has a saved data folder to rename (spec: ui/data-folder.md §1).
pub fn can_rename(s: &State) -> bool {
    s.session.path.as_deref().is_some_and(|p| !crate::project_files::is_flp(p))
        && choice(&s.session.project) != DataFolder::NONE && folder(s).is_some()
}

pub(crate) const RENAME_IMPORT_HINT: &str = "Save a Lemon Studio project before renaming it";

/// What a save writes into event 202 (`App::write_project`): the data folder in use, which for "relative" is the
/// project file's folder, whatever 202 said (spec: ui/data-folder.md §2: "the next save wrote that folder into 202").
/// The folder is the one of the file the project was opened from or last saved as, so Save as writes the folder it
/// leaves (flp/events/project-info.md, event 202). Other choices keep 202 as it is (`None`).
pub fn saved_folder(s: &State) -> Option<String> {
    if choice(&s.session.project) != DataFolder::RELATIVE {
        return None;
    }
    folder(s).map(|dir| folder_text(&dir))
}

/// A sample about to be loaded into a channel: while Copy used samples to the project folder is ticked and the project
/// has a data folder, its copy in `<data folder>/Samples`, made now (spec: ui/data-folder.md §4); else `path` itself
/// (also when the copy fails).
pub fn adopt(s: &State, path: &str) -> String {
    if !crate::prefs::check(&crate::prefs::COPY_USED_SAMPLES) {
        return path.to_string();
    }
    let Some(dir) = folder(s) else { return path.to_string() };
    reread(s);
    copy_sample(Path::new(&crate::plugins::resolve_sample(&s.session.settings, path)), &dir).map_or_else(|_| path.to_string(), |p| p.to_string_lossy().into_owned())
}

/// Files were made or renamed in the data folder: the browser reads its folders again (`views::browser::list_dir`).
pub fn reread(s: &State) {
    s.browser_dirs.borrow_mut().clear();
}

/// Copies prepared on disk, before choosing whether to adopt their paths in the live project.
#[derive(Default)]
pub(crate) struct SampleCopies {
    entries: Vec<(usize, String, bool)>,
    failed: usize,
}

impl SampleCopies {
    pub(crate) fn prepare(s: &mut State, dir: &Path) -> Self {
        // Copying can start before the host tick that would apply a relink, Undo, or Redo.
        crate::control::host::sample_loads(&mut s.session);
        let identity = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let sources: Vec<_> = s.session.project.channels.iter().enumerate().filter_map(|(row, channel)| {
            let hosted = s.session.plugins.sampler_path(row);
            let listed = channel.sample_path.as_deref().filter(|p| !p.is_empty())
                .map(|p| crate::plugins::resolve_sample(&s.session.settings, p));
            let src = PathBuf::from(hosted.as_ref().filter(|p| !p.is_empty()).or(listed.as_ref())?);
            Some((row, identity(&src), src, hosted))
        }).collect();
        let in_use: HashSet<_> = sources.iter().map(|(_, key, _, _)| key).collect();
        let mut reserved = HashSet::new();
        let mut by_source = HashMap::<&PathBuf, PathBuf>::new();
        let mut copies = Self::default();
        for (row, key, src, hosted) in &sources {
            let target = if let Some(path) = by_source.get(key) {
                Ok(path.clone())
            } else {
                copy_sample_reusing(src, dir, |candidate| {
                    let candidate = identity(candidate);
                    candidate == *key || !(in_use.contains(&candidate) || reserved.contains(&candidate))
                })
            };
            match target {
                Ok(path) => {
                    reserved.insert(identity(&path));
                    by_source.insert(key, path.clone());
                    let path = path.to_string_lossy().into_owned();
                    let reload = hosted.as_deref().is_some_and(|p| p != path);
                    copies.entries.push((*row, path, reload));
                }
                Err(_) => copies.failed += 1,
            }
        }
        copies
    }

    fn retarget_folder(s: &State, old: &Path, new: &Path) -> Self {
        let mut moved = Self::default();
        for (row, channel) in s.session.project.channels.iter().enumerate() {
            if crate::osc3::is_osc3(channel) {
                continue; // FolderMedia also reads custom shapes from live Trio instances.
            }
            let hosted = s.session.plugins.sampler_path(row);
            let listed = channel.sample_path.as_deref().filter(|p| !p.is_empty())
                .map(|p| crate::plugins::resolve_sample(&s.session.settings, p));
            let Some(path) = hosted.as_ref().filter(|p| !p.is_empty()).or(listed.as_ref()) else { continue };
            if let Ok(rel) = Path::new(path).strip_prefix(old) {
                moved.entries.push((row, new.join(rel).to_string_lossy().into_owned(), hosted.is_some()));
            }
        }
        moved
    }

    pub(crate) fn write_paths(&self, project: &mut os_model::Project) {
        for &(row, ref path, _) in &self.entries {
            project.channels[row].sample_path = Some(path.clone());
        }
    }

    pub(crate) fn adopt(&self, s: &mut State) {
        for &(row, ref path, reload) in &self.entries {
            if reload {
                s.session.plugins.load_sample(row, path);
            }
            put_sample_path(s, row, path);
        }
    }
}

/// Moves an original name back without replacing an entry that arrived during the rename.
fn restore_name(current: &Path, original: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(original) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::rename(current, original),
        Err(e) => Err(e),
        Ok(_) => Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", original.display()))),
    }
}

/// On a rollback failure `current` identifies the last known location of the original project.
fn rollback_rename(current: &mut PathBuf, file_after: &Path, folder_move: Option<&(PathBuf, PathBuf)>) -> std::io::Result<()> {
    if current.as_path() != file_after {
        restore_name(current, file_after)?;
        *current = file_after.to_path_buf();
    }
    if let Some((old, new)) = folder_move {
        restore_name(new, old)?;
        if let Ok(relative) = current.strip_prefix(new) {
            *current = old.join(relative);
        }
    }
    Ok(())
}

impl App {
    /// The Data folder combo was clicked: its three choices under its box (`x`, `y`), the project's marked.
    pub fn data_folder_menu(&mut self, x: f32, y: f32) {
        use crate::playlist::{Cmd, Mark, PItem, Popup};
        let now = choice(&self.state.session.project);
        let items = (0..CHOICES.len() as u32).map(|i| PItem::new(CHOICES[i as usize], Cmd::DataFolder(DCmd::Choice(i))).mark(Mark::Radio(i == now))).collect();
        self.state.playlist.popup = Some(Popup { x, y: y + 1.0, items, sub: None, scroll: [0; 2] });
        self.invalidate();
    }

    /// The program setting Copy used samples to the project folder was clicked: ticking it, with a data folder, asks
    /// what to do with the samples the project uses (spec: ui/data-folder.md §4).
    pub fn toggle_copy_samples(&mut self) {
        self.pref_toggle(crate::prefs::COPY_USED_SAMPLES.label);
        if crate::prefs::check(&crate::prefs::COPY_USED_SAMPLES) && folder(&self.state).is_some() {
            let m = Msg::new(Kind::Question, ATTENTION, spans(&[COPY_QUESTION]), &[Answer::Yes, Answer::No], Then::DataFolder(DThen::CopySamples));
            self.show_msg(m.labelled(&COPY_LABELS));
        }
    }

    /// Copies every sample the project uses into `<data folder>/Samples` (spec: ui/data-folder.md §4): the channels use
    /// the copies from now on (Lemon Sampler loads them), which counts as a change of the project. Returns the message.
    pub fn copy_used_samples(&mut self) -> Option<String> {
        let dir = folder(&self.state)?;
        Some(self.copy_used_samples_to(&dir))
    }

    /// Copies every sample the project uses into `<dir>/Samples`, as `copy_used_samples` does for the data folder (the
    /// Save as and New project forms copy into the folder they make). Returns the message.
    pub fn copy_used_samples_to(&mut self, dir: &Path) -> String {
        let copies = SampleCopies::prepare(&mut self.state, dir);
        copies.adopt(&mut self.state);
        reread(&self.state);
        self.invalidate();
        let to = dir.join(SAMPLES_DIR);
        let copied = copies.entries.len();
        match copies.failed {
            0 => format!("Copied {copied} samples to {}", to.display()),
            n => format!("Copied {copied} samples to {} ({n} not found or not copied)", to.display()),
        }
    }

    /// The folder button (or the path beside it): a folder picker, then what to do with the project (spec:
    /// ui/data-folder.md §5).
    pub fn data_folder_pick(&mut self) {
        use crate::filedlg::{FileDlg, Mode};
        let start = folder(&self.state).filter(|d| d.is_dir());
        let dlg = FileDlg::new(Mode::Folder, PICK_TITLE, "data folder", Then::DataFolder(DThen::Picked)).start(start.as_deref());
        self.file_dialog(dlg);
    }

    /// The data folder becomes `dir`, with the choice "Store data in the specified folder" (a change of the project).
    pub fn set_data_folder(&mut self, dir: &Path) {
        put(&mut self.state, Some(DataFolder::SPECIFIED), Some(folder_text(dir)));
        self.invalidate();
    }

    /// Save a project in the picked folder before adopting the folder or copies of its media.
    fn save_to_data_folder(&mut self, dir: &Path) {
        use crate::project_io::WriteKind;

        let source = self.state.session.path.as_deref();
        let name = crate::backup::project_name(source);
        let target = dir.join(format!("{name}.{}", crate::project_files::EXT));
        let in_place = target.is_file() && source.filter(|path| !crate::project_files::is_flp(path))
            .and_then(|path| path.canonicalize().ok()).zip(target.canonicalize().ok())
            .is_some_and(|(source, target)| source == target);
        if !in_place && target.symlink_metadata().is_ok() {
            return self.tell(Kind::Warning, ATTENTION, spans(&[&format!("{} already exists. Choose a different data folder.", target.display())]));
        }

        let copies = if crate::prefs::check(&crate::prefs::COPY_USED_SAMPLES) {
            SampleCopies::prepare(&mut self.state, dir)
        } else {
            SampleCopies::default()
        };
        let data_folder = DataFolder { choice: DataFolder::SPECIFIED, folder: folder_text(dir) };
        let mut apply = |project: &mut Project| {
            project.data_folder = Some(data_folder.clone());
            copies.write_paths(project);
        };
        let kind = if in_place { WriteKind::Project } else { WriteKind::NewProject };
        if self.save_to_kind(target, &mut apply, kind) {
            copies.adopt(&mut self.state);
            self.set_data_folder(dir);
            apply(&mut self.state.session.saved.0);
            crate::missing_ui::apply(self);
            reread(&self.state);
        }
    }

    /// One of the data folder's dialogs was answered (`Then::DataFolder`).
    pub fn data_folder_done(&mut self, then: DThen, reply: Reply) {
        let yes = reply == Reply::Button(Answer::Yes);
        match (then, reply) {
            // Don't copy: nothing is copied, and the check stays ticked (Lemon Studio rule).
            (DThen::CopySamples, _) => {
                if yes {
                    self.state.message = self.copy_used_samples();
                }
            }
            (DThen::Picked, Reply::File(Some(dir))) => {
                let m = Msg::new(Kind::Question, ATTENTION, spans(&[CHANGED_QUESTION]), &[Answer::Yes, Answer::No], Then::DataFolder(DThen::Changed(dir)));
                self.show_msg(m.labelled(&CHANGED_LABELS));
            }
            (DThen::Picked, _) => {}
            (DThen::Changed(dir), _) => {
                if yes {
                    self.save_to_data_folder(&dir);
                } else {
                    self.set_data_folder(&dir);
                    self.state.message = Some(format!("Data folder: {}", dir.display()));
                }
            }
            (DThen::Rename { name, folder }, _) => {
                if yes {
                    self.rename_project(&name, folder.as_deref());
                }
            }
            (DThen::FormRoot, Reply::File(Some(dir))) => self.form_root_chosen(dir),
            (DThen::FormRoot, _) => {}
        }
        self.invalidate();
    }

    /// Rename (spec: ui/data-folder.md §6), confirmed: with `folder_name`, the data folder is renamed to it, the project
    /// file and samples move with it. Changes to live media references are adopted after saving the renamed project.
    pub fn rename_project(&mut self, name: &str, folder_name: Option<&str>) {
        let Some(file) = self.state.session.path.clone() else { return };
        if crate::project_files::is_flp(&file) {
            return self.tell(Kind::Info, "Rename project", spans(&[RENAME_IMPORT_HINT]));
        }
        // The folder's rename (old, new), where the project file is after it, and its new name.
        let folder_move = match folder_name.map(str::trim) {
            Some(f) => {
                let Some(old) = folder(&self.state) else { return };
                let new = old.with_file_name(f);
                (new != old).then_some((old, new))
            }
            None => None,
        };
        let file_after = match &folder_move {
            Some((old, new)) => file.strip_prefix(old).map_or_else(|_| file.clone(), |rel| new.join(rel)),
            None => file.clone(),
        };
        let target = file_after.with_file_name(format!("{}.{}", name.trim(), file.extension().map_or_else(|| crate::project_files::EXT.to_string(), |e| e.to_string_lossy().into_owned())));
        // Both names are checked before anything is renamed (the file's new name where the file is now).
        if let Some((_, new)) = folder_move.as_ref().filter(|(_, new)| std::fs::symlink_metadata(new).is_ok()) {
            return self.rename_refused(new);
        }
        let target_now = match &folder_move {
            Some((old, new)) => target.strip_prefix(new).map_or_else(|_| target.clone(), |rel| old.join(rel)),
            None => target.clone(),
        };
        if target_now != file && std::fs::symlink_metadata(&target_now).is_ok() {
            return self.rename_refused(&target_now);
        }
        let media = match folder_move.as_ref().map(|(old, new)| crate::project_files::FolderMedia::plan(&self.state.session, old, new)).transpose() {
            Ok(media) => media,
            Err(e) => return self.tell(Kind::Error, "Rename project", spans(&[e])),
        };
        let kind = media.as_ref().map_or(crate::project_io::WriteKind::Project, crate::project_io::WriteKind::FolderRename);
        let samples = folder_move.as_ref().map_or_else(SampleCopies::default, |(old, new)| SampleCopies::retarget_folder(&self.state, old, new));
        let moved_folder = folder_move.as_ref().map(|(_, new)| folder_text(new));
        if let Some((old, new)) = &folder_move {
            if let Err(e) = std::fs::rename(old, new) {
                return self.rename_failed(old, &e);
            }
        }
        let rename_error = if target != file_after { std::fs::rename(&file_after, &target).err() } else { None };
        let mut write_paths = |p: &mut Project| {
            if let (Some(folder), Some(data)) = (&moved_folder, &mut p.data_folder) {
                data.folder.clone_from(folder);
            }
            samples.write_paths(p);
        };
        if rename_error.is_some() || !self.save_to_kind(target.clone(), &mut write_paths, kind) {
            let mut current = if rename_error.is_some() { file_after.clone() } else { target };
            let mut problem = match rename_error {
                Some(e) => format!("Could not rename {} ({e})", file_after.display()),
                None => self.state.message.clone().unwrap_or_else(|| "Save failed".into()),
            };
            if let Err(e) = rollback_rename(&mut current, &file_after, folder_move.as_ref()) {
                self.state.session.path = Some(current.clone());
                samples.adopt(&mut self.state);
                if let Some(folder) = moved_folder {
                    put(&mut self.state, None, Some(folder));
                }
                problem.push_str(&format!("\n\nCould not restore the original names ({e}). The previous project is at {}.", current.display()));
                crate::missing_ui::apply(self);
                reread(&self.state);
            }
            return self.tell(Kind::Error, "Rename project", spans(&[&problem]));
        }
        write_paths(&mut self.state.session.saved.0);
        samples.adopt(&mut self.state);
        if let Some(folder) = moved_folder {
            put(&mut self.state, None, Some(folder));
        }
        crate::missing_ui::apply(self);
        if let Some(media) = &media {
            media.reload(&mut self.state.session);
        }
        reread(&self.state);
    }

    fn rename_refused(&mut self, taken: &Path) {
        let n = taken.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        self.tell(Kind::Warning, "Rename project", spans(&["", &n, " already exists. Nothing was renamed."]));
    }

    fn rename_failed(&mut self, what: &Path, e: &std::io::Error) {
        let n = what.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        self.tell(Kind::Error, "Rename project", spans(&["", &n, &format!(" could not be renamed: {e}")]));
    }

    /// A pick in one of the data folder's menus (`Cmd::DataFolder`); returns the message.
    pub fn data_folder_cmd(&mut self, c: DCmd) -> Option<String> {
        match c {
            DCmd::Choice(i) => self.set_data_folder_choice(i),
        }
    }

    /// The Data folder combo's choice `i` (spec: ui/data-folder.md §2, §5): Don't use a data folder empties event 202;
    /// relative makes the project file's folder the data folder (none until a project never saved is saved); the
    /// specified folder keeps the folder in use and opens no picker. A change counts as a change of the project.
    pub fn set_data_folder_choice(&mut self, i: u32) -> Option<String> {
        let s = &mut self.state;
        let Some(&label) = CHOICES.get(i as usize) else { return None };
        if i != choice(&s.session.project) {
            let now = folder(s);
            let text = match i {
                DataFolder::NONE => Some(String::new()),
                // Relative: the project file's folder; specified: the folder in use, else the one 202 holds.
                _ => if i == DataFolder::RELATIVE { s.session.path.as_deref().and_then(Path::parent).map(Path::to_path_buf) } else { now }.map(|d| folder_text(&d)),
            };
            put(s, Some(i), text);
        }
        self.invalidate();
        Some(format!("Data folder: {label}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Action;
    use crate::views::settings::{self, SAct};

    /// A file of `n` bytes at `p` (a stand-in sample; nothing reads its sound here).
    fn file(p: &Path, n: usize) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![7u8; n]).unwrap();
    }

    /// A fresh scratch folder for one test (removed again by the caller).
    pub fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("os_datafolder_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Relative: the opened file's own folder, whatever 202 says, none before the first save; specified: 202's folder;
    /// none: none (spec: ui/data-folder.md §2).
    #[test]
    fn where_the_data_folder_is() {
        let mut p = Project::default();
        let file = Path::new("/music/song/song.flp");
        assert_eq!(resolve(&p, Some(file)), None);
        p.data_folder = Some(DataFolder { choice: DataFolder::RELATIVE, folder: "C:\\Elsewhere\\".into() });
        assert_eq!(resolve(&p, Some(file)), Some(PathBuf::from("/music/song")));
        assert_eq!(resolve(&p, None), None, "never saved");
        p.data_folder = Some(DataFolder { choice: DataFolder::SPECIFIED, folder: "C:\\Elsewhere\\".into() });
        assert_eq!(resolve(&p, Some(file)), Some(PathBuf::from("C:\\Elsewhere")));
        assert_eq!(resolve(&p, None), Some(PathBuf::from("C:\\Elsewhere")));
        p.data_folder = Some(DataFolder { choice: DataFolder::NONE, folder: "C:\\Elsewhere\\".into() });
        assert_eq!(resolve(&p, Some(file)), None);
    }

    /// The combo's choices: relative takes the project's folder (none before a save), specified keeps the folder in
    /// use, none empties 202; each is a change of the project. A save writes the folder in use into 202, and a file
    /// whose 202 names another folder opens with its own folder.
    #[test]
    fn choosing_and_saving_the_data_folder() {
        let dir = scratch("choose");
        let mut app = App::new(None);
        assert_eq!((choice_text(&app.state.session.project), path_text(&app.state)), (CHOICES[0], NONE_TEXT.to_string()));
        app.set_data_folder_choice(DataFolder::RELATIVE);
        assert!(app.unsaved());
        assert_eq!(folder(&app.state), None, "never saved: none yet");
        let song = dir.join("song.flp");
        app.save_to(song.clone());
        assert_eq!(folder(&app.state), Some(dir.clone()));
        assert_eq!(path_text(&app.state), format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR));
        app.save_to(song.clone());
        let opened = App::new(Some(song.clone()));
        assert_eq!(opened.state.session.project.data_folder, Some(DataFolder { choice: DataFolder::RELATIVE, folder: folder_text(&dir) }));
        // A copy elsewhere still names `dir` in 202: opened, its data folder is its own folder; saved, 202 follows.
        let other = dir.join("moved");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::copy(&song, other.join("song.flp")).unwrap();
        let mut moved = App::new(Some(other.join("song.flp")));
        assert_eq!(folder(&moved.state), Some(other.clone()));
        moved.save_to(other.join("song.flp"));
        assert_eq!(App::new(Some(other.join("song.flp"))).state.session.project.data_folder.clone().unwrap().folder, folder_text(&other));
        // Specified keeps the folder; none empties 202.
        moved.set_data_folder_choice(DataFolder::SPECIFIED);
        assert_eq!(moved.state.session.project.data_folder.as_ref().unwrap().folder, folder_text(&other));
        assert_eq!(folder(&moved.state), Some(other.clone()));
        moved.set_data_folder_choice(DataFolder::NONE);
        assert_eq!(moved.state.session.project.data_folder, Some(DataFolder::default()));
        assert_eq!(path_text(&moved.state), NONE_TEXT);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With a data folder and Location's "project data folder" (the default), a save first copies the file it replaces
    /// into `<data folder>/Backup`; with "Always save to the global folder", or without a data folder, into the global
    /// folder (spec: ui/data-folder.md §3).
    #[test]
    fn backups_go_to_the_data_folder() {
        let dir = scratch("backup");
        let global = dir.join("global");
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = Some(global.clone()));
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let mut app = App::new(None);
        app.save_to(work.join("t.flp"));
        app.state.set_tempo(99.0);
        app.save_to(work.join("t.flp"));
        let count = |d: &Path| std::fs::read_dir(d).map(|r| r.count()).unwrap_or(0);
        assert_eq!((count(&global), count(&work.join(BACKUP_DIR))), (1, 0), "no data folder: the global folder");
        app.set_data_folder_choice(DataFolder::RELATIVE);
        app.state.set_tempo(98.0);
        app.save_to(work.join("t.flp"));
        assert_eq!((count(&global), count(&work.join(BACKUP_DIR))), (1, 1), "into <data folder>/Backup");
        let path = app.state.session.path.clone();
        assert_eq!(backup_folder(&app.state.session, path.as_deref()), Some(work.join(BACKUP_DIR)));
        crate::prefs::set_choice(&crate::prefs::BACKUP_LOCATION, 0);
        assert_eq!(backup_folder(&app.state.session, path.as_deref()), Some(global.clone()), "Always save to the global folder");
        crate::prefs::set_choice(&crate::prefs::BACKUP_LOCATION, 1);
        // A specified folder that does not exist (a project from another computer): the global folder.
        app.state.session.project.get_mut().data_folder = Some(DataFolder { choice: DataFolder::SPECIFIED, folder: folder_text(&dir.join("gone")) });
        assert_eq!(backup_folder(&app.state.session, path.as_deref()), Some(global.clone()));
        crate::backup::TEST_DIR.with(|d| *d.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn hit(app: &App, a: &Action) -> Option<os_ui::Rect> {
        app.hits.iter().rev().find(|h| &h.action == a).map(|h| h.rect)
    }

    fn click(app: &mut App, c: &mut os_ui::Canvas, r: os_ui::Rect) {
        app.mouse_move(r.cx(), r.cy());
        app.mouse_down();
        app.mouse_up();
        app.paint(c, None);
    }

    /// The Project page's group: the combo (its menu marks the choice), Rename greyed without a saved project with a
    /// data folder, the path or `(none)`, Ask for data folder (default When saving unsaved projects only) and Copy used
    /// samples greyed without a data folder; the hints as the spec has them.
    #[test]
    fn the_project_page_group() {
        let Ok(mut c) = os_ui::Canvas::new(1920, 1080, 1.0) else { return };
        let dir = scratch("page");
        let mut app = App::new(None);
        app.open_settings(settings::PROJECT);
        app.paint(&mut c, None);
        let combo = app.hits.iter().find(|h| matches!(h.action, Action::Settings(SAct::Combo(COMBO, ..)))).expect("the combo works");
        assert_eq!(combo.hint, COMBO_HINT);
        assert!(hit(&app, &Action::Settings(SAct::Button(RENAME))).is_none(), "Rename is greyed");
        assert!(hit(&app, &Action::Settings(SAct::Check(crate::prefs::COPY_USED_SAMPLES.label))).is_none(), "Copy is greyed");
        assert!(hit(&app, &Action::Settings(SAct::Button(SET_FOLDER))).is_some(), "the folder button works");
        let ask = app.hits.iter().find(|h| matches!(h.action, Action::Settings(SAct::Combo(l, ..)) if l == crate::prefs::ASK_DATA_FOLDER.label)).expect("Ask works");
        assert_eq!(ask.hint, ASK_HINT);
        assert_eq!(crate::prefs::choice(&crate::prefs::ASK_DATA_FOLDER), "When saving unsaved projects only");
        // The combo's menu: three choices, the project's marked; a pick sets it.
        let r = combo.rect;
        click(&mut app, &mut c, r);
        let p = app.state.playlist.popup.as_ref().expect("its menu");
        assert_eq!(p.items.iter().map(|i| i.label.as_ref()).collect::<Vec<_>>(), CHOICES);
        assert_eq!(p.items[0].mark, crate::playlist::Mark::Radio(true));
        let r = hit(&app, &Action::PlPopup(1)).unwrap();
        click(&mut app, &mut c, r);
        assert_eq!(choice(&app.state.session.project), DataFolder::RELATIVE);
        assert_eq!(app.state.message.as_deref(), Some("Data folder: Store data relative to the project file"));
        // Saved: Rename and Copy work; the path shows the folder.
        app.save_to(dir.join("p.lemon"));
        app.paint(&mut c, None);
        let r = hit(&app, &Action::Settings(SAct::Button(RENAME))).expect("Rename works");
        assert_eq!(app.hits.iter().rev().find(|h| h.rect == r).unwrap().hint, RENAME_HINT);
        let copy = app.hits.iter().find(|h| h.action == Action::Settings(SAct::Check(crate::prefs::COPY_USED_SAMPLES.label))).expect("Copy works");
        assert_eq!(copy.hint, COPY_HINT);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A project saved under its own folder with the relative data-folder choice.
    fn saved_with_folder(dir: &Path, name: &str, extension: &str) -> App {
        let mut app = App::new(None);
        app.set_data_folder_choice(DataFolder::RELATIVE);
        std::fs::create_dir_all(dir.join(name)).unwrap();
        app.save_to(dir.join(name).join(format!("{name}.{extension}")));
        assert_eq!(folder(&app.state), Some(dir.join(name)));
        app
    }

    /// The top message box's title, text and button labels.
    fn top_msg(app: &App) -> Option<(String, String, Vec<&'static str>)> {
        match &app.state.dialogs.last()?.body {
            crate::dialog::Body::Msg(m) => Some((m.title.clone(), m.plain(), (0..m.buttons.len()).map(|i| m.label(i)).collect())),
            _ => None,
        }
    }

    /// Ticking Copy used samples asks (Attention, Copy to the data folder / Don't copy); Copy copies every sample into
    /// `<data folder>/Samples`, the channels use the copies and the project counts as changed; Don't copy copies
    /// nothing and the check stays ticked. While it is ticked, a sample loaded into a channel is copied at once.
    #[test]
    fn copy_used_samples() {
        let dir = scratch("copy");
        let mut app = saved_with_folder(&dir, "song", "flp");
        let kick = dir.join("lib").join("kick.wav");
        file(&kick, 12);
        app.state.session.project.get_mut().channels[0].sample_path = Some(kick.to_string_lossy().into_owned());
        app.mark_saved();
        // Don't copy.
        app.toggle_copy_samples();
        assert_eq!(top_msg(&app), Some((ATTENTION.into(), COPY_QUESTION.into(), COPY_LABELS.to_vec())));
        app.dialog_click(crate::dialog::DHit::Button(1));
        assert!(app.state.dialogs.is_empty());
        assert!(crate::prefs::check(&crate::prefs::COPY_USED_SAMPLES), "stays ticked");
        assert!(!dir.join("song").join(SAMPLES_DIR).exists() && !app.unsaved());
        // Off, then on again: Copy to the data folder.
        app.toggle_copy_samples();
        assert!(app.state.dialogs.is_empty(), "unticking asks nothing");
        app.toggle_copy_samples();
        app.dialog_click(crate::dialog::DHit::Button(0));
        let copy = dir.join("song").join(SAMPLES_DIR).join("kick.wav");
        assert!(copy.is_file());
        assert_eq!(app.state.session.project.channels[0].sample_path.as_deref(), Some(copy.to_string_lossy().as_ref()));
        assert!(app.unsaved(), "a change of the project");
        // The next save writes the new path.
        app.save_to(dir.join("song").join("song.flp"));
        let opened = App::new(Some(dir.join("song").join("song.flp")));
        assert_eq!(opened.state.session.project.channels[0].sample_path.as_deref(), Some(copy.to_string_lossy().as_ref()));
        // A sample loaded while it is ticked.
        let snare = dir.join("lib").join("snare.wav");
        file(&snare, 5);
        crate::rack::sample_chosen(&mut app, 0, snare.clone());
        let copy = dir.join("song").join(SAMPLES_DIR).join("snare.wav");
        assert!(copy.is_file());
        assert_eq!(app.state.session.project.channels[0].sample_path.as_deref(), Some(copy.to_string_lossy().as_ref()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The folder button: a picker titled "Select a directory", then Attention. Save to the folder saves the project as
    /// `<folder>/<name>.lemon` with the specified folder (and copies the samples while Copy is ticked); the old file stays.
    /// Don't save to the folder only sets the folder.
    #[test]
    fn the_folder_button() {
        let dir = scratch("pick");
        let mut app = saved_with_folder(&dir, "song", "flp");
        let kick = dir.join("lib").join("kick.wav");
        file(&kick, 12);
        app.state.session.project.get_mut().channels[0].sample_path = Some(kick.to_string_lossy().into_owned());
        let picked = dir.join("picked");
        std::fs::create_dir_all(&picked).unwrap();
        // Don't save to the folder.
        crate::dialog::fake::answer(Some(picked.clone()));
        app.data_folder_pick();
        assert_eq!(top_msg(&app), Some((ATTENTION.into(), CHANGED_QUESTION.into(), CHANGED_LABELS.to_vec())));
        app.dialog_click(crate::dialog::DHit::Button(1));
        assert_eq!(app.state.session.project.data_folder, Some(DataFolder { choice: DataFolder::SPECIFIED, folder: folder_text(&picked) }));
        assert_eq!(app.state.session.path, Some(dir.join("song").join("song.flp")), "nothing saved");
        assert!(std::fs::read_dir(&picked).unwrap().next().is_none());
        // Save to the folder, with Copy ticked.
        crate::prefs::set_check(&crate::prefs::COPY_USED_SAMPLES, true);
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        crate::dialog::fake::answer(Some(other.clone()));
        app.data_folder_pick();
        app.dialog_click(crate::dialog::DHit::Button(0));
        assert_eq!(app.state.session.path, Some(other.join("song.lemon")));
        assert!(!app.unsaved());
        let opened = App::new(Some(other.join("song.lemon")));
        assert_eq!(opened.state.session.project.data_folder, Some(DataFolder { choice: DataFolder::SPECIFIED, folder: folder_text(&other) }));
        let copy = other.join(SAMPLES_DIR).join("kick.wav");
        assert_eq!(opened.state.session.project.channels[0].sample_path.as_deref(), Some(copy.to_string_lossy().as_ref()));
        assert!(dir.join("song").join("song.flp").is_file(), "the old file stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_to_the_picked_data_folder_keeps_another_project_and_its_audio() {
        let dir = scratch("pick-occupied-project");
        let old = dir.join("Current");
        let occupied = dir.join("Other project");
        let fresh = dir.join("New project");
        for folder in [&old, &occupied, &fresh] { std::fs::create_dir(folder).unwrap(); }
        let seed = |folder: &Path, level: f32| {
            let audio = folder.join("Take.wav");
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&audio).unwrap(), 44_100, &[level; 512]).unwrap();
            let mut app = App::new(None);
            app.state.session.project.get_mut().channels[0].sample_path = Some(audio.to_str().unwrap().into());
            app.set_data_folder(folder);
            assert!(app.save_to_result(folder.join("Song.lemon")));
            app
        };
        drop(seed(&occupied, -0.25));
        let other_project = occupied.join("Song.lemon");
        let other_bytes = std::fs::read(&other_project).unwrap();
        let other_audio = std::fs::read(occupied.join("Take.wav")).unwrap();
        let mut app = seed(&old, 0.25);
        let source = old.join("Song.lemon");
        let source_bytes = std::fs::read(&source).unwrap();
        let source_audio = std::fs::read(old.join("Take.wav")).unwrap();
        app.state.set_tempo(147.0);
        let model = app.state.session.project.clone();
        let history = app.state.session.history.changes();

        let pick = |app: &mut App, folder: &Path| {
            app.data_folder_pick();
            let crate::dialog::Body::File(file) = &mut app.state.dialogs.last_mut().unwrap().body else { panic!("folder picker") };
            file.name.set(folder.to_str().unwrap());
            app.dialog_click(crate::dialog::DHit::Accept);
            assert_eq!(top_msg(app), Some((ATTENTION.into(), CHANGED_QUESTION.into(), CHANGED_LABELS.to_vec())));
            app.dialog_click(crate::dialog::DHit::Button(0));
        };
        crate::dialog::fake::live(true);
        let copy_samples = crate::prefs::check(&crate::prefs::COPY_USED_SAMPLES);
        crate::prefs::set_check(&crate::prefs::COPY_USED_SAMPLES, true);
        pick(&mut app, &occupied);
        assert!(std::fs::read(&other_project).unwrap() == other_bytes, "the picked folder's project is independent");
        assert_eq!(app.state.session.path.as_deref(), Some(source.as_path()));
        assert_eq!(app.state.session.project, model);
        assert_eq!(app.state.session.history.changes(), history);
        assert!(app.unsaved());
        assert!(!occupied.join(SAMPLES_DIR).exists());
        app.dialog_click(crate::dialog::DHit::Button(0));

        pick(&mut app, &fresh);
        let target = fresh.join("Song.lemon");
        assert_eq!(app.state.session.path.as_deref(), Some(target.as_path()));
        assert!(!app.unsaved());
        let opened = App::new(Some(target.clone()));
        assert_eq!(opened.state.tempo(), 147.0);
        assert_eq!(folder(&opened.state), Some(fresh.clone()));
        let stored = opened.state.session.project.channels[0].sample_path.as_deref().unwrap();
        let copied = fresh.join(SAMPLES_DIR).join("Take.wav");
        assert_eq!(Path::new(stored), copied);
        assert_eq!(std::fs::read(&copied).unwrap(), source_audio);
        assert_eq!(os_engine::sample::load_shared(&copied).unwrap().left[0], 0.25);
        assert_eq!(os_engine::sample::load_shared(&occupied.join("Take.wav")).unwrap().left[0], -0.25);
        assert!(std::fs::read(&other_project).unwrap() == other_bytes);
        assert!(std::fs::read(&source).unwrap() == source_bytes);
        assert_eq!(std::fs::read(occupied.join("Take.wav")).unwrap(), other_audio);
        assert_eq!(std::fs::read(old.join("Take.wav")).unwrap(), source_audio);
        app.state.set_tempo(148.0);
        pick(&mut app, &fresh);
        assert_eq!(crate::project_io::read(&target).unwrap().1.tempo, Some(148.0));
        assert!(!app.unsaved());
        assert_eq!(std::fs::read(&copied).unwrap(), source_audio);
        crate::prefs::set_check(&crate::prefs::COPY_USED_SAMPLES, copy_samples);
        crate::dialog::fake::live(false);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn renaming_an_imported_flp_preserves_the_source() {
        let dir = scratch("rename-import");
        let original = dir.join("Original.flp");
        let mut seed = App::new(None);
        seed.set_data_folder_choice(DataFolder::RELATIVE);
        seed.save_to(original.clone());
        let bytes = std::fs::read(&original).unwrap();
        let mut app = App::new(Some(original.clone()));
        assert_eq!(folder(&app.state).as_deref(), Some(dir.as_path()));
        assert!(!can_rename(&app.state));
        app.rename_project("Renamed", None);
        assert_eq!(std::fs::read(&original).unwrap(), bytes);
        assert_eq!(app.state.session.path.as_ref(), Some(&original));
        assert!(!dir.join("Renamed.flp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn rename_fixture(dir: &Path) -> (App, Vec<u8>, Vec<u8>) {
        let mut app = saved_with_folder(dir, "Before", "lemon");
        let song = dir.join("Before/Before.lemon");
        let inside = dir.join("Before/Samples/Inside.wav");
        let outside = dir.join("Outside.wav");
        let first = crate::missing_ui::tests::wav(441);
        let second = crate::missing_ui::tests::wav(661);
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, &first).unwrap();
        std::fs::write(&outside, &second).unwrap();
        app.state.session.project.get_mut().channels[0].sample_path = Some(inside.to_string_lossy().into_owned());
        app.state.session.project.get_mut().channels[1].sample_path = Some(outside.to_string_lossy().into_owned());
        app.save_to(song.clone());
        let mut app = App::new(Some(song));
        app.state.set_tempo(154.0);
        (app, first, second)
    }

    fn check_rename_retry(app: &mut App, dir: &Path, first: &[u8], second: &[u8]) {
        app.state.dialogs.clear();
        app.rename_project("Renamed", Some("After"));
        let renamed = dir.join("After/Renamed.lemon");
        assert_eq!(app.state.session.path.as_deref(), Some(renamed.as_path()));
        assert!(!app.unsaved());
        assert!(!dir.join("Before").exists());
        let settings = crate::settings_file::SettingsStore::memory();
        let mut opened = crate::session::Session::new(
            crate::projects::default_project(&settings), crate::transport::Transport::new(None), settings,
        );
        crate::project_io::open_headless(&mut opened, &renamed).unwrap();
        assert_eq!(opened.tempo(), 154.0);
        assert_eq!(opened.project.channels[0].sample_path.as_deref(), dir.join("After/Samples/Inside.wav").to_str());
        assert_eq!(opened.project.channels[1].sample_path.as_deref(), dir.join("Outside.wav").to_str());
        for (row, expected) in [first, second].into_iter().enumerate() {
            let stored = opened.project.channels[row].sample_path.as_deref().unwrap();
            assert_eq!(std::fs::read(crate::plugins::resolve_sample(&opened.settings, stored)).unwrap(), expected);
        }
        os_engine::sample::set_thread_search_folders(Vec::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_blocked_project_filename_rolls_back_the_folder_rename() {
        let dir = scratch("rename-blocked-target");
        let (mut app, first, second) = rename_fixture(&dir);
        let path = dir.join("Before/Before.lemon");
        let original = std::fs::read(&path).unwrap();
        let before = app.state.session.project.clone();
        app.rename_project(&"x".repeat(255), Some("After"));

        assert!(top_msg(&app).is_some());
        assert_eq!(app.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(app.state.session.project, before);
        assert!(app.unsaved());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read(dir.join("Before/Samples/Inside.wav")).unwrap(), first);
        assert_eq!(std::fs::read(dir.join("Outside.wav")).unwrap(), second);
        assert!(!dir.join("After").exists());
        check_rename_retry(&mut app, &dir, &first, &second);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_late_save_error_rolls_back_both_renames() {
        let dir = scratch("rename-late-save");
        let (mut app, first, second) = rename_fixture(&dir);
        let path = dir.join("Before/Before.lemon");
        let original = std::fs::read(&path).unwrap();
        let before = app.state.session.project.clone();
        let saved = app.state.session.saved.clone();
        let history = (app.state.session.history.steps.len(), app.state.session.history.done);
        let file = app.state.session.file.clone().unwrap();
        let header = file.chunks.iter().find(|chunk| chunk.tag == os_flp::Tag::HEADER).unwrap().clone();
        app.state.session.file.as_mut().unwrap().chunks.push(header);
        app.rename_project("Renamed", Some("After"));

        assert!(top_msg(&app).is_some_and(|m| m.1.contains("Save failed")));
        assert_eq!(app.state.session.path.as_deref(), Some(path.as_path()));
        assert_eq!(app.state.session.project, before);
        assert_eq!(app.state.session.saved, saved);
        assert_eq!((app.state.session.history.steps.len(), app.state.session.history.done), history);
        assert!(app.unsaved());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read(dir.join("Before/Samples/Inside.wav")).unwrap(), first);
        assert_eq!(std::fs::read(dir.join("Outside.wav")).unwrap(), second);
        assert!(!dir.join("After").exists());
        app.state.session.file = Some(file);
        check_rename_retry(&mut app, &dir, &first, &second);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(all(feature = "stock-drum-sampler", feature = "stock-slicer", feature = "stock-soundfont", feature = "stock-trio"))]
    fn folder_rename_preserves_recognized_plugin_media() {
        use lemon_drum_sampler::state::{Node, PAD, new_layer};

        let dir = scratch("rename-plugin-media");
        let old = dir.join("Before");
        let new = dir.join("After");
        let mut app = saved_with_folder(&dir, "Before", "lemon");
        let assets = ["Samples/Beat.wav", "Layer.wav", "Samples/Loop.wav", "Loop.wav", "Samples/Shape.wav", "Shape.wav"];
        let before: Vec<_> = assets.iter().enumerate().map(|(i, leaf)| {
            let path = old.join(leaf);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let frames = vec![(i + 1) as f32 / 16.0; 1024 + 146 * i];
            os_engine::wav::write_f32_stereo(&mut std::fs::File::create(&path).unwrap(), 44_100, &frames).unwrap();
            os_engine::sample::load(&path).unwrap()
        }).collect();
        let font = old.join("Samples/Instrument.sf2");
        let font_bytes = b"SoundFont media fixture payload";
        std::fs::write(&font, font_bytes).unwrap();
        std::fs::write(old.join("Instrument.sf2"), b"Different SoundFont media fixture").unwrap();
        let outside = dir.join("Layer.wav");
        let outside_bytes = crate::missing_ui::tests::wav(1200);
        std::fs::write(&outside, &outside_bytes).unwrap();
        let unknown = vec![1, 36, 0, 42, 255, 0];

        let project = app.state.session.project.get_mut();
        let mut drums = lemon_drum_sampler::state::State::default();
        drums.set_sample(0, old.join(assets[0]).to_str().unwrap());
        let Node::Tree(_, layers) = drums.nodes.iter_mut().find(|n| matches!(n, Node::Tree(id, _) if *id == PAD)).unwrap() else { unreachable!() };
        layers.push(new_layer("./Layer.wav"));
        layers.push(new_layer(outside.to_str().unwrap()));
        let missing = dir.join("missing/Layer.wav");
        layers.push(new_layer(missing.to_str().unwrap()));
        layers.push(new_layer("Z:\\missing\\Layer.wav"));
        let drum_row = crate::projects::add_plugin_channel(project, os_session::drums::FILE_NAME);
        project.channels[drum_row].plugin_state = Some(drums.to_bytes());

        let mut slicer_rows = Vec::new();
        let mut font_rows = Vec::new();
        let mut trio_rows = Vec::new();
        for (slicer_path, font_path, trio_path) in [
            (old.join(assets[2]), font, old.join(assets[4])),
            (PathBuf::from("./Loop.wav"), PathBuf::from("./Instrument.sf2"), PathBuf::from("./Shape.wav")),
        ] {
            let mut slicer = lemon_slicer::state::State::default();
            slicer.set_path(slicer_path.to_str().unwrap());
            let row = crate::projects::add_plugin_channel(project, os_session::slicer::FILE_NAME);
            project.channels[row].plugin_state = Some(slicer.to_bytes());
            slicer_rows.push(row);

            let mut font = lemon_soundfont::state::State::default();
            font.set_path(font_path.to_str().unwrap());
            let row = crate::projects::add_plugin_channel(project, os_session::soundfont::FILE_NAME);
            let mut raw = font.to_bytes();
            raw.extend([0, 0x9d, 0xaf, 0x55]);
            project.channels[row].plugin_state = Some(raw);
            font_rows.push(row);

            let row = crate::projects::add_plugin_channel(project, os_session::osc3::FILE_NAME);
            project.channels[row].sample_path = Some(trio_path.to_str().unwrap().into());
            trio_rows.push(row);
        }
        let unknown_row = crate::projects::add_plugin_channel(project, "Opaque fixture plugin");
        project.channels[unknown_row].plugin_state = Some(unknown.clone());
        let original = old.join("Before.lemon");
        app.save_to(original.clone());
        let mut app = App::new(Some(original.clone()));
        app.state.session.plugins.available = crate::plugins::builtin();
        app.sync_drums();
        app.sync_osc3();
        assert!(app.state.session.hosted_rows.contains(&drum_row));
        assert!(app.state.session.hosted_rows.contains(&trio_rows[1]));
        drums.set_sample(1, old.join(assets[0]).to_str().unwrap());
        let drum_state = os_session::drums::plugin_state(&app.state.session.settings, &drums.to_bytes());
        assert!(app.state.session.plugins.set_state(drum_row, &drum_state));

        #[cfg(unix)]
        {
            let long = "X".repeat(240);
            let original_bytes = std::fs::read(&original).unwrap();
            app.rename_project("Renamed", Some(&long));
            assert!(top_msg(&app).is_some_and(|m| m.1.contains("Slicer sample path must fit")));
            assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
            assert!(!dir.join(long).exists());
            assert_eq!(app.state.session.path.as_deref(), Some(original.as_path()));
            app.state.dialogs.clear();
        }

        app.rename_project("Renamed", Some("After"));

        let file = new.join("Renamed.lemon");
        assert_eq!(app.state.session.path.as_deref(), Some(file.as_path()));
        assert!(!app.unsaved());
        assert_eq!(app.state.session.plugins.osc3_sample(trio_rows[1], true).as_deref(), new.join(assets[5]).to_str());
        app.save_to(file.clone());
        let settings = crate::settings_file::SettingsStore::memory();
        let mut opened = crate::session::Session::new(
            crate::projects::default_project(&settings), crate::transport::Transport::new(None), settings,
        );
        crate::project_io::open_headless(&mut opened, &file).unwrap();
        let channels = &opened.project.channels;
        let raw = |row: usize| channels[row].plugin_state.as_deref().unwrap();
        let drums = lemon_drum_sampler::state::State::parse(raw(drum_row)).unwrap();
        let parts = drums.pad(0).unwrap().layers;
        assert_eq!(parts[0].path, new.join(assets[0]).to_str().unwrap());
        assert_eq!(parts[1].path, "./Layer.wav");
        assert_eq!(parts[2].path, outside.to_str().unwrap());
        assert_eq!(parts[3].path, missing.to_str().unwrap());
        assert_eq!(parts[4].path, "Z:\\missing\\Layer.wav");
        assert_eq!(drums.pad(1).unwrap().layers[0].path, new.join(assets[0]).to_str().unwrap());
        assert_eq!(std::fs::read(&outside).unwrap(), outside_bytes);
        let resolve = |stored: &str| PathBuf::from(crate::plugins::resolve_sample(&opened.settings, stored));
        let slicer_path = |row| lemon_slicer::state::State::parse(raw(row)).unwrap().path();
        let font_path = |row| lemon_soundfont::state::State::parse(raw(row)).unwrap().path();
        assert_eq!(slicer_path(slicer_rows[0]), new.join(assets[2]).to_str().unwrap());
        assert_eq!(slicer_path(slicer_rows[1]), "./Loop.wav");
        assert_eq!(font_path(font_rows[0]), new.join("Samples/Instrument.sf2").to_str().unwrap());
        assert_eq!(font_path(font_rows[1]), "./Instrument.sf2");
        for &row in &font_rows {
            assert!(raw(row).ends_with(&[0, 0x9d, 0xaf, 0x55]));
        }
        assert_eq!(std::fs::read(resolve(&font_path(font_rows[0]))).unwrap(), font_bytes);
        assert_eq!(std::fs::read(resolve(&font_path(font_rows[1]))).unwrap(), b"Different SoundFont media fixture");
        let paths = [
            parts[0].path.clone(), parts[1].path.clone(), slicer_path(slicer_rows[0]), slicer_path(slicer_rows[1]),
            channels[trio_rows[0]].sample_path.clone().unwrap(), channels[trio_rows[1]].sample_path.clone().unwrap(),
        ];
        assert_eq!(paths[4], new.join(assets[4]).to_str().unwrap());
        assert_eq!(paths[5], "./Shape.wav");
        for (stored, expected) in paths.iter().zip(before) {
            assert_eq!(os_engine::sample::load(&resolve(stored)).unwrap(), expected, "{stored}");
        }
        assert_eq!(raw(unknown_row), unknown);
        assert!(!old.exists());
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Rename (spec: ui/data-folder.md §6): the form holds the names (the project's selected), Rename asks for
    /// confirmation; Yes renames the folder and the file in it, the samples inside follow, and the project is saved (the
    /// replaced file goes to Backup). A name that is taken is refused and nothing changes; unticked, only the file is
    /// renamed.
    #[test]
    fn renaming_the_project() {
        use crate::project_forms::{Form, Rename};
        use crate::keys::{Key, NamedKey};
        let dir = scratch("rename");
        let mut app = saved_with_folder(&dir, "t2spec", "lemon");
        let kick = dir.join("t2spec").join(SAMPLES_DIR).join("kick.wav");
        file(&kick, 12);
        app.state.session.project.get_mut().channels[0].sample_path = Some(kick.to_string_lossy().into_owned());
        app.save_to(dir.join("t2spec").join("t2spec.lemon"));
        app.open_rename();
        let form = |app: &App| match &app.state.dialogs.last().unwrap().body {
            crate::dialog::Body::Project(Form::Rename(f)) => f.clone(),
            _ => panic!("the Rename form is on top"),
        };
        let f = form(&app);
        assert_eq!((f.name.text.as_str(), f.name.all, f.folder.text.as_str(), f.rename_folder, f.use_name), ("t2spec", true, "t2spec", true, false));
        // Use the project name: the folder's name follows the project's.
        app.form_click(crate::project_forms::FHit::Check(1));
        app.key(&Key::Character("T3".into()), false, false);
        assert_eq!(form(&app).folder_name(), "T3");
        app.key(&Key::Named(NamedKey::Enter), false, false);
        assert_eq!(top_msg(&app).map(|m| (m.0, m.1)), Some(("Confirmation".into(), "Are you sure you want to rename this project and its data folder?".into())));
        app.dialog_click(crate::dialog::DHit::Button(0));
        let new = dir.join("T3");
        assert!(!dir.join("t2spec").exists() && new.join("T3.lemon").is_file() && !new.join("t2spec.lemon").exists());
        assert_eq!(app.state.session.path, Some(new.join("T3.lemon")));
        let moved = new.join(SAMPLES_DIR).join("kick.wav");
        let opened = App::new(Some(new.join("T3.lemon")));
        assert_eq!(opened.state.session.project.channels[0].sample_path.as_deref(), Some(moved.to_string_lossy().as_ref()));
        assert_eq!(opened.state.session.project.data_folder.clone().unwrap().folder, folder_text(&new), "the save wrote the folder");
        let backup_dir = crate::backup::project_folder(&new.join(BACKUP_DIR), &new.join("T3.lemon"));
        let backups: Vec<String> = std::fs::read_dir(backup_dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(backups.iter().any(|n| n.starts_with("T3 (overwritten on ")), "the replaced file went to Backup: {backups:?}");
        // A folder name that is taken: refused, nothing changes.
        std::fs::create_dir_all(dir.join("Taken")).unwrap();
        app.rename_project("Taken", Some("Taken"));
        assert_eq!(top_msg(&app).map(|m| m.0), Some(Rename::TITLE.to_string()));
        assert!(new.join("T3.lemon").is_file() && app.state.session.path == Some(new.join("T3.lemon")));
        app.dialog_click(crate::dialog::DHit::Button(0));
        // Unticked: only the file.
        app.open_rename();
        app.form_click(crate::project_forms::FHit::Check(0));
        app.key(&Key::Character("T4".into()), false, false);
        app.key(&Key::Named(NamedKey::Enter), false, false);
        assert_eq!(top_msg(&app).map(|m| m.1), Some("Are you sure you want to rename this project?".into()));
        app.dialog_click(crate::dialog::DHit::Button(0));
        assert!(new.join("T4.lemon").is_file() && !new.join("T3.lemon").exists());
        // Cancel and an empty name do nothing.
        app.open_rename();
        app.key(&Key::Named(NamedKey::Backspace), false, false);
        app.key(&Key::Named(NamedKey::Enter), false, false);
        assert_eq!(top_msg(&app).map(|m| m.0), Some(Rename::TITLE.to_string()), "an empty name is refused");
        app.dialog_click(crate::dialog::DHit::Button(0));
        app.key(&Key::Named(NamedKey::Escape), false, false);
        assert!(app.state.dialogs.is_empty());
        assert!(new.join("T4.lemon").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Rename form is drawn with its parts; its buttons and checks take clicks.
    #[test]
    fn the_rename_form_is_drawn() {
        let Ok(mut c) = os_ui::Canvas::new(1920, 1080, 1.0) else { return };
        let dir = scratch("rename_ui");
        let mut app = saved_with_folder(&dir, "p", "lemon");
        app.open_settings(settings::PROJECT);
        app.paint(&mut c, None);
        let r = hit(&app, &Action::Settings(SAct::Button(RENAME))).expect("Rename works");
        click(&mut app, &mut c, r);
        use crate::dialog::DHit;
        use crate::project_forms::FHit;
        for h in [DHit::Form(FHit::Field(0)), DHit::Form(FHit::Field(1)), DHit::Form(FHit::Check(0)), DHit::Form(FHit::Check(1)), DHit::Form(FHit::Main), DHit::Cancel] {
            assert!(hit(&app, &Action::Dlg(h)).is_some(), "{h:?}");
        }
        let r = hit(&app, &Action::Dlg(DHit::Cancel)).unwrap();
        click(&mut app, &mut c, r);
        assert!(app.state.dialogs.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The browser's Current project tree: a Project data entry just before Samples, only while the project has a data
    /// folder; it opens like a folder (spec: ui/data-folder.md §3).
    #[test]
    fn the_browser_lists_the_data_folder() {
        use crate::views::browser as view;
        let dir = scratch("browser");
        let mut app = App::new(None);
        let key = format!("{}/{}", view::project_root(), view::PROJECT_DATA);
        let shown = |app: &mut App| {
            app.state.browser_tab = view::PROJECT_TAB;
            app.state.browser_open.insert(view::project_root());
            view::rows(&app.state)
        };
        assert!(!shown(&mut app).iter().any(|r| r.key == key), "no data folder: no entry");
        let mut app = saved_with_folder(&dir, "song", "flp");
        file(&dir.join("song").join(SAMPLES_DIR).join("kick.wav"), 4);
        let rows = shown(&mut app);
        let i = rows.iter().position(|r| r.key == key).expect("Project data");
        assert_eq!((rows[i].label.as_str(), rows[i].open, rows[i].path.clone()), (view::PROJECT_DATA, Some(false), Some(dir.join("song"))));
        assert_eq!(rows[i + 1].label, "Samples", "just before Samples");
        app.state.browser_open.insert(key.clone());
        app.state.browser_open.insert(format!("{key}/{SAMPLES_DIR}"));
        let rows = shown(&mut app);
        let inside: Vec<_> = rows.iter().filter(|r| r.key.starts_with(&format!("{key}/"))).map(|r| (r.depth, r.label.clone())).collect();
        assert_eq!(inside, vec![(2, SAMPLES_DIR.to_string()), (3, "kick".to_string()), (2, "song.flp".to_string())]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Name clashes in Samples (Lemon Studio rule): a file of the same name and size is used as it is; another file of
    /// that name gives `name (2).ext`, then `name (3).ext`. A copy keeps the original's modified time.
    #[test]
    fn copies_and_name_clashes() {
        let dir = scratch("clash");
        let samples = dir.join("df").join(SAMPLES_DIR);
        let kick = dir.join("a").join("kick.wav");
        file(&kick, 10);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        std::fs::OpenOptions::new().write(true).open(&kick).unwrap().set_modified(old).unwrap();
        assert_eq!(copy_target(&kick, &samples), Some((samples.join("kick.wav"), true)));
        let to = copy_sample(&kick, &dir.join("df")).unwrap();
        assert_eq!(to, samples.join("kick.wav"));
        assert_eq!(std::fs::metadata(&to).unwrap().modified().unwrap(), old, "the copy keeps the file time");
        assert_eq!(copy_target(&kick, &samples), Some((samples.join("kick.wav"), false)), "same name and size: used as it is");
        assert_eq!(copy_target(&to, &samples), Some((to.clone(), false)), "a sample already there");
        let other = dir.join("b").join("kick.wav");
        file(&other, 20);
        assert_eq!(copy_sample(&other, &dir.join("df")).unwrap(), samples.join("kick (2).wav"));
        let third = dir.join("c").join("kick.wav");
        file(&third, 30);
        assert_eq!(copy_target(&third, &samples), Some((samples.join("kick (3).wav"), true)));
        assert_eq!(copy_target(&other, &samples), Some((samples.join("kick (2).wav"), false)));
        assert_eq!(copy_target(&dir.join("missing.wav"), &samples), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
