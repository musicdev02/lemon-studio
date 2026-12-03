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
    pub rx: Receiver<SearchResults>,
    pub requested: HashMap<u32, String>,
    pub folder: PathBuf,
    pub started: Instant,
}

#[derive(Default)]
pub struct SearchResults {
    pub paths: HashMap<String, PathBuf>,
    pub ambiguous: HashSet<String>,
    pub limited: bool,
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

/// Find the best readable match for each stored path in the folder the user selected.
pub fn find_in(root: &Path, wanted: HashSet<String>, deadline: Instant) -> SearchResults {
    let mut result = SearchResults::default();
    let Ok(root) = std::path::absolute(root) else { return result };
    if wanted.is_empty() || !os_engine::sample::reachable(&root) {
        return result;
    }
    let mut candidates: HashMap<String, Vec<PathBuf>> = wanted.iter().map(|path| (file_name(path).to_lowercase(), Vec::new())).collect();
    let mut stack = vec![(root.clone(), 0)];
    let mut listed = 0;
    while let Some((dir, depth)) = stack.pop() {
        if Instant::now() >= deadline || listed >= SEARCH_FOLDERS {
            return SearchResults { limited: true, ..result };
        }
        listed += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            if Instant::now() >= deadline {
                return SearchResults { limited: true, ..result };
            }
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                if depth < SEARCH_DEPTH {
                    stack.push((e.path(), depth + 1));
                }
                continue;
            }
            let name = e.file_name().to_string_lossy().to_lowercase();
            let Some(matches) = candidates.get_mut(&name) else { continue };
            let path = e.path();
            if path.to_str().is_some() && path.is_file()
                && os_engine::sample::length(&path).is_some_and(|(frames, _)| frames > 0)
            {
                matches.push(path);
            }
        }
    }
    // A single recovered file may fit several different original paths. Relink it only to the strongest
    // unique match. Channels that reference the same original path share its result.
    let mut chosen: HashMap<&Path, Vec<((bool, usize), String)>> = HashMap::new();
    for stored in wanted {
        let mut best = None;
        let mut chosen_path = None;
        for candidate in &candidates[&file_name(&stored).to_lowercase()] {
            if Instant::now() >= deadline {
                return SearchResults { limited: true, ..SearchResults::default() };
            }
            let relative = candidate.strip_prefix(&root).unwrap_or(candidate);
            let rank = match_rank(&stored, relative);
            match best {
                Some(score) if rank < score => {}
                Some(score) if rank == score => chosen_path = None,
                _ => {
                    best = Some(rank);
                    chosen_path = Some(candidate.as_path());
                }
            }
        }
        if let Some(rank) = best {
            if let Some(path) = chosen_path {
                chosen.entry(path).or_default().push((rank, stored));
            } else {
                result.ambiguous.insert(stored);
            }
        }
    }
    for (path, mut matches) in chosen {
        matches.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
        let (best, stored) = matches.remove(0);
        if matches.first().is_some_and(|next| next.0 == best) {
            result.ambiguous.insert(stored);
        } else {
            result.paths.insert(stored, path.to_path_buf());
        }
        result.ambiguous.extend(matches.into_iter().map(|(_, stored)| stored));
    }
    result
}

/// An explicit path relative to the selected root takes precedence, then the longest matching suffix.
fn match_rank(stored: &str, relative: &Path) -> (bool, usize) {
    let parts = stored.rsplit(['\\', '/']).filter(|part| !part.is_empty());
    let matched = parts.zip(relative.iter().rev()).take_while(|(stored, actual)| {
        actual.to_str().is_some_and(|actual| stored.eq_ignore_ascii_case(actual) || stored.to_lowercase() == actual.to_lowercase())
    }).count();
    let anchored = os_engine::sample::project_relative_path(stored).is_some_and(|path| {
        path.components().count() == matched && relative.components().count() == matched
    });
    (anchored, matched)
}
