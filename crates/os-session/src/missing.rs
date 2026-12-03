// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! An opened project's missing files. Samples whose stored path is not found are looked for by name in the project's
//! own folders (a project unzipped or moved from another computer keeps its samples beside it). Once the project has
//! loaded, a box lists the samples and plugins still missing; Find samples... looks for the samples by name in a folder
//! the user picks and its subfolders, on a thread of its own, behind a progress panel.
//!
// spec: flp/sample-paths.md "Missing samples", ui/project-loading.md §5-6

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};


/// The most names the box lists per kind before "and N more".
const LISTED: usize = 8;
/// A search stops after this long, or after this many folders, with what it found by then.
pub const SEARCH_TIME: Duration = Duration::from_secs(60);
const SEARCH_FOLDERS: usize = 100_000;
/// Folders deeper than this under the picked one are not searched.
const SEARCH_DEPTH: usize = 16;

/// What the missing files box knows about the open project.
#[derive(Default)]
pub struct Missing {
    /// The project was opened and the box has not been considered yet: it is, once the project has loaded.
    pub pending: bool,
    /// Existing sample files the loader could not read, with their decoder errors.
    pub unreadable_samples: Vec<String>,
    /// A Find samples... search running.
    pub search: Option<Search>,
}

/// A running search and the channel paths it was requested to find.
pub struct Search {
    pub rx: Receiver<HashMap<String, PathBuf>>,
    pub requested: HashMap<u32, String>,
    pub folder: PathBuf,
    pub started: Instant,
}

/// The file name of a stored sample path (either slash).
pub fn file_name(p: &str) -> &str {
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

/// `names` sorted, each once, at most `LISTED` of them, then "and N more".
pub fn listed(mut names: Vec<String>) -> String {
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    let more = names.len().saturating_sub(LISTED);
    let mut s = names.into_iter().take(LISTED).collect::<Vec<_>>().join(", ");
    if more > 0 {
        s.push_str(&format!(" and {more} more"));
    }
    s
}

/// The first readable sample found for each wanted basename in the selected folder and its subfolders.
pub fn find_in(root: &Path, mut wanted: HashSet<String>, deadline: Instant) -> HashMap<String, PathBuf> {
    let mut found = HashMap::new();
    let Ok(root) = std::path::absolute(root) else { return found };
    if !os_engine::sample::reachable(&root) {
        return found;
    }
    let mut stack = vec![(root, 0)];
    let mut listed = 0;
    while let Some((dir, depth)) = stack.pop() {
        if wanted.is_empty() || Instant::now() >= deadline || listed >= SEARCH_FOLDERS {
            break;
        }
        listed += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            if wanted.is_empty() || Instant::now() >= deadline {
                break;
            }
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                if depth < SEARCH_DEPTH {
                    stack.push((e.path(), depth + 1));
                }
                continue;
            }
            let name = e.file_name().to_string_lossy().to_lowercase();
            if !wanted.contains(&name) {
                continue;
            }
            let path = e.path();
            if path.to_str().is_some() && path.is_file()
                && os_engine::sample::length(&path).is_some_and(|(frames, _)| frames > 0)
            {
                wanted.remove(&name);
                found.insert(name, path);
            }
        }
    }
    found
}
