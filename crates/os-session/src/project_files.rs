// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! FILE's project file rows (also TOOLS ▸ Delete unused files and save project): Revert to last backup, Save as
//! template..., New from template ▸, Save to new project folder... and Delete unused files and save project.
//!
//! Revert opens the newest backup of the project (autosaved or overwritten, by the time in its name) from the
//! project's backup folder and the global one, under the project's own name: the project file is not touched until the
//! next save. Lemon Studio has no factory templates: Save as template... writes a copy of the project into the
//! Templates folder of the user folder (`crate::templates`, category `User` unless a category folder was picked), and
//! New from template ▸ lists the templates there by category, then Empty. Save to new project folder... saves into a
//! new folder named after the project, in the folder picked, which becomes its data folder. Delete unused files looks
//! only in the data folder's Samples, Recorded and Rendered folders, and only when no other project file lies in the
//! data folder.
// spec: ui/project-templates.md, ui/menu-submenus.md §1, §4, ui/data-folder.md

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};



/// The category Save as template... writes to when no category folder was picked.
pub const USER_CATEGORY: &str = "User";
/// The data folder's folders Delete unused files looks in: the copied samples, the recordings and the renders.
pub const SCANNED: [&str; 3] = [crate::data_folder::SAMPLES_DIR, "Recorded", "Rendered"];
/// The names the delete question lists before "and N more".
pub const LISTED: usize = 10;

/// Backup candidates ordered by the dates in their names. An autosave wins a timestamp tie.
pub fn backup_candidates(dirs: &[PathBuf], name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            if !e.path().is_file() {
                continue;
            }
            let Some(file) = e.file_name().to_str().map(str::to_string) else { continue };
            let at = crate::backup::saved_order(&file, name, "autosaved").map(|(t, n)| (t, true, n))
                .or_else(|| crate::backup::saved_order(&file, name, "overwritten").map(|(t, n)| (t, false, n)));
            let Some(order) = at else { continue };
            found.push((order, e.path()));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, path)| path).collect()
}

/// The newest named backup, without parsing its project data.
pub fn newest_backup(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    backup_candidates(dirs, name).into_iter().next()
}

/// The file that anchors media paths, including when the project was opened through a symbolic link.
pub fn physical_project_path(path: &Path) -> std::borrow::Cow<'_, Path> {
    if path.is_symlink() && let Ok(target) = path.canonicalize() {
        std::borrow::Cow::Owned(target)
    } else {
        std::borrow::Cow::Borrowed(path)
    }
}

/// Two paths name the same file (Windows: whatever the case).
fn same_file(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let s = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().replace('\\', "/");
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    norm(a) == norm(b)
}

/// The files under `dir`, every folder down.
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return };
    if !meta.is_dir() {
        return;
    }
    // Junctions and other redirecting reparse points can appear as directories on Windows.
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & REPARSE_POINT != 0 {
            return;
        }
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => files_under(&p, out),
            Ok(t) if t.is_file() => out.push(p),
            _ => {}
        }
    }
}

/// The files of data folder `dir` the project does not use (`used`: the files it refers to): those in its Samples,
/// What Save writes: Lemon Studio's own project file (spec: flp/lemon-format.md).
pub const EXT: &str = "lemon";

/// The project files Lemon Studio opens: its own, and the FLPs it migrates from (spec: flp/lemon-format.md).
pub const PROJECT_EXTS: [&str; 2] = [EXT, "flp"];

/// Whether `p` is a project file by its extension (`.lemon` or `.flp`).
pub fn is_project(p: &Path) -> bool {
    p.extension().is_some_and(|e| PROJECT_EXTS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Whether the selected filename has the FLP extension.
pub fn is_flp(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("flp"))
}

/// Whether the selected project opens an FLP and should be saved under a new name.
pub fn is_flp_source(p: &Path) -> bool {
    is_flp(p) || is_flp(&physical_project_path(p))
}

/// `p` with the `.lemon` extension.
pub fn as_lemon(p: &Path) -> PathBuf {
    p.with_extension(EXT)
}

/// Recorded and Rendered folders, project files never. Sorted by path.
pub fn unused_files(dir: &Path, used: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for sub in SCANNED {
        files_under(&dir.join(sub), &mut found);
    }
    let resolved: HashSet<_> = used.iter().filter_map(|p| std::fs::canonicalize(p).ok()).collect();
    found.retain(|f| {
        !is_project(f) && !used.iter().any(|u| same_file(f, u))
            && !std::fs::canonicalize(f).is_ok_and(|p| resolved.contains(&p))
    });
    found.sort();
    found
}

/// Whether data folder `dir` holds a project file other than `own`: then it is not this project's alone, and Delete
/// unused files leaves it alone.
pub fn shared_folder(dir: &Path, own: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|r| {
        r.flatten().any(|e| is_project(&e.path()) && e.path().is_file() && !same_file(&e.path(), own))
    })
}

/// Sample and stock-plugin assets in the project and its live instruments.
pub fn media_files(session: &crate::session::Session) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    visit_project_media(session, |_, path, _| {
        if !path.trim().is_empty() {
            paths.push(PathBuf::from(crate::plugins::resolve_sample(&session.settings, path)));
        }
    });
    paths
}

fn visit_project_media(session: &crate::session::Session, mut inspect: impl FnMut(usize, &str, bool)) {
    let plugins = &session.plugins;
    for (row, channel) in session.project.channels.iter().enumerate() {
        let live_sample = if crate::osc3::is_osc3(channel) {
            plugins.osc3_sample(row, true)
        } else {
            plugins.sampler_path(row)
        };
        for path in [channel.sample_path.as_deref(), live_sample.as_deref()].into_iter().flatten() {
            inspect(row, path, false);
        }
        #[cfg(feature = "stock-slicer")]
        if let Some(blob) = plugins.slicer_native_state(row)
            && (!crate::slicer::is_slicer(channel) || lemon_slicer::params::second_from_plugin_state(&blob).is_some())
        {
            let _ = lemon_slicer::params::map_native_media(&blob, |path| {
                inspect(row, path, true);
                None
            });
        }
        let live_state = if crate::drums::is_fpc(channel) {
            plugins.drums_file_state(row)
        } else if crate::slicer::is_slicer(channel) {
            plugins.slicer_file_state(row)
        } else if crate::soundfont::is_soundfont(channel) {
            plugins.soundfont_file_state(row)
        } else {
            None
        };
        for raw in [channel.plugin_state.as_deref(), live_state.as_deref()].into_iter().flatten() {
            // Reading does not request a replacement, so path encoding cannot fail.
            let _ = map_plugin_media(channel, raw, |path, _| {
                inspect(row, path, true);
                None
            });
        }
    }
}

/// The stock instrument media that follows a renamed data folder. Resolve it before either name moves.
#[derive(Default)]
pub struct FolderMedia {
    paths: HashMap<String, String>,
    affected: HashSet<usize>,
}

impl FolderMedia {
    pub fn plan(session: &crate::session::Session, from: &Path, to: &Path) -> Result<Self, &'static str> {
        let absolute = |p: &Path| std::path::absolute(p).map_err(|_| "Could not make the data folder path absolute");
        let from = absolute(from)?;
        let to = absolute(to)?;
        let project_dir = session.path.as_deref().and_then(Path::parent).and_then(|p| absolute(p).ok());
        let samples = from.join(crate::data_folder::SAMPLES_DIR);
        let library = os_engine::SampleLibrary::new(crate::factory_folder::dir(&session.settings));
        let mut plan = Self::default();
        let mut non_unicode = false;
        visit_project_media(session, |row, stored, plugin_state| {
            if stored.is_empty() || (!plugin_state && !crate::osc3::is_osc3(&session.project.channels[row])) {
                return;
            }
            let Some(source) = library.resolve(stored).and_then(|p| absolute(&p).ok()).filter(|p| p.is_file()) else { return };
            let Ok(relative) = source.strip_prefix(&from) else { return };
            let authored = stored.replace('\\', "/");
            let drive = authored.as_bytes().get(1..3) == Some(b":/");
            let wine_path = drive && !cfg!(windows) && authored.as_bytes()[0].eq_ignore_ascii_case(&b'z');
            let literal = Path::new(if wine_path { &authored[2..] } else { &authored });
            // The missing-media lookup can find a namesake inside the data folder for a missing absolute path.
            if (literal.has_root() || drive) && !same_file(literal, &source) {
                return;
            }
            plan.affected.insert(row);
            let alias = stored.strip_prefix("./").or_else(|| stored.strip_prefix(".\\"));
            let standard_root = source.parent().is_some_and(|d| d == from || d == samples || Some(d) == project_dir.as_deref());
            if alias.is_some_and(|name| !name.contains(['/', '\\'])) && standard_root {
                return;
            }
            match to.join(relative).into_os_string().into_string() {
                Ok(path) => { plan.paths.insert(stored.into(), path); }
                Err(_) => non_unicode = true,
            }
        });
        if non_unicode {
            return Err("A relocated instrument media path cannot be stored as Unicode");
        }
        Ok(plan)
    }

    /// Apply to the current instrument state after the writer captures any edits from open plugin editors.
    pub(crate) fn apply(&self, project: &mut os_model::Project) -> Result<Vec<(usize, String)>, &'static str> {
        let mut shapes = Vec::new();
        for (row, channel) in project.channels.iter_mut().enumerate() {
            if !self.affected.contains(&row) {
                continue;
            }
            if crate::osc3::is_osc3(channel)
                && let Some(path) = channel.sample_path.as_mut()
                && let Some(replacement) = self.paths.get(path)
            {
                path.clone_from(replacement);
                shapes.push((row, replacement.clone()));
            }
            if let Some(raw) = channel.plugin_state.as_deref()
                && let Some(state) = map_plugin_media(channel, raw, |stored, _| self.paths.get(stored).cloned())?
            {
                channel.plugin_state = Some(state);
            }
        }
        Ok(shapes)
    }

    /// Refresh media in the built-in instances after the save commits and the sample search folders have changed.
    pub fn reload(&self, session: &mut crate::session::Session) {
        let settings = &session.settings;
        let plugins = &mut session.plugins;
        for &row in &self.affected {
            let ch = &session.project.channels[row];
            if crate::osc3::is_osc3(ch) && plugins.osc3_sample(row, true).is_some() {
                if let Some(stored) = &ch.sample_path {
                    plugins.load_sample(row, &crate::plugins::resolve_sample(settings, stored));
                }
                continue;
            }
            let Some(raw) = ch.plugin_state.as_deref() else { continue };
            #[cfg(feature = "stock-slicer")]
            if let Some(wrapped) = crate::slicer::wrapped_native(ch, raw)
                && plugins.slicer_file_state(row).is_some()
            {
                plugins.set_state(row, &wrapped.state);
                continue;
            }
            let state = if crate::drums::is_fpc(ch) && plugins.drums_file_state(row).is_some() {
                crate::drums::plugin_state(settings, raw)
            } else if crate::slicer::is_slicer(ch) && plugins.slicer_file_state(row).is_some() {
                crate::slicer::plugin_state(settings, raw)
            } else if crate::soundfont::is_soundfont(ch) && plugins.soundfont_file_state(row).is_some() {
                crate::soundfont::plugin_state_with_quality(settings, raw, session.soundfont_quality.get(&ch.id.0).copied())
            } else {
                continue;
            };
            plugins.set_state(row, &state);
        }
    }
}

/// Visits paths understood by the writer. A callback returning no replacement leaves the original bytes in place.
pub(crate) fn visit_media(ch: &mut os_model::Channel, mut map: impl FnMut(&str, bool) -> Option<String>) -> Result<(), &'static str> {
    if let Some(path) = &mut ch.sample_path
        && let Some(replacement) = map(path, false)
    {
        *path = replacement;
    }
    if let Some(raw) = ch.plugin_state.as_deref() && let Some(state) = map_plugin_media(ch, raw, map)? {
        ch.plugin_state = Some(state);
    }
    Ok(())
}

/// Inspects the stock formats shared by cleanup and portable writes, returning new state only when a path changes.
fn map_plugin_media(ch: &os_model::Channel, raw: &[u8], mut map: impl FnMut(&str, bool) -> Option<String>) -> Result<Option<Vec<u8>>, &'static str> {
    #[cfg(feature = "stock-slicer")]
    if let Some(mut wrapped) = crate::slicer::wrapped_native(ch, raw) {
        let Some(state) = lemon_slicer::params::map_native_media(&wrapped.state, |path| map(path, false))? else {
            return Ok(None);
        };
        wrapped.state = state;
        return Ok(Some(os_flp::wrapper::encode(Some(raw), &wrapped)));
    }
    #[cfg(feature = "stock-slicer")]
    if crate::slicer::is_slicer(ch)
        && raw.starts_with(&lemon_slicer::state::VERSION.to_le_bytes())
        && let Some(mut state) = lemon_slicer::state::State::parse(raw)
        && let Some(replacement) = map(&state.path(), false)
    {
        if replacement.len() > usize::from(u8::MAX) {
            return Err("Slicer sample path must fit in 255 UTF-8 bytes");
        }
        state.set_path(&replacement);
        return Ok(Some(state.to_bytes()));
    }
    #[cfg(feature = "stock-drum-sampler")]
    if crate::drums::is_fpc(ch)
        && let Some(mut state) = lemon_drum_sampler::state::State::parse(raw)
        && state.map_sample_paths(|path| map(path, false))
    {
        return Ok(Some(state.to_bytes()));
    }
    if crate::soundfont::is_soundfont(ch) {
        return crate::soundfont::map_media(raw, |path| map(path, true));
    }
    Ok(None)
}

#[cfg(any(test, feature = "test-util"))]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("os_projfiles_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn at(m: u32, d: u32, h: u32, min: u32) -> chrono::NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, m, d).unwrap().and_hms_opt(h, min, 0).unwrap()
    }

}
