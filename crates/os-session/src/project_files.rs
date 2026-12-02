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
use std::collections::HashSet;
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
            let at = crate::backup::saved_at(&file, name, "autosaved").map(|t| (t, true))
                .or_else(|| crate::backup::saved_at(&file, name, "overwritten").map(|t| (t, false)));
            let Some((t, auto)) = at else { continue };
            found.push((t, auto, e.path()));
        }
    }
    found.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    found.into_iter().map(|(_, _, path)| path).collect()
}

/// The newest named backup, without parsing its project data.
pub fn newest_backup(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    backup_candidates(dirs, name).into_iter().next()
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

/// Whether `p` is an FLP: Save does not write over it but asks for a `.lemon` name (spec: flp/lemon-format.md
/// "Opening and saving").
pub fn is_flp(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("flp"))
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
    let mut record = |path: &str| {
        if !path.trim().is_empty() {
            paths.push(PathBuf::from(crate::plugins::resolve_sample(&session.settings, path)));
        }
        None
    };
    let plugins = &session.plugins;
    for (row, channel) in session.project.channels.iter().enumerate() {
        let live_sample = if crate::osc3::is_osc3(channel) {
            plugins.osc3_sample(row, true)
        } else {
            plugins.sampler_path(row)
        };
        for path in [channel.sample_path.as_deref(), live_sample.as_deref()].into_iter().flatten() {
            record(path);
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
            let _ = map_plugin_media(channel, raw, |path, _| record(path));
        }
    }
    paths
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
    if crate::slicer::is_slicer(ch)
        && raw.starts_with(&lemon_slicer::state::VERSION.to_le_bytes())
        && let Some(mut state) = lemon_slicer::state::State::parse(raw)
        && let Some(replacement) = map(&state.path(), false)
    {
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
