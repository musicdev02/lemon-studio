// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Zipped projects: a project file and its samples in one .zip, as FL's zipped loop packages are (the project file and
//! the samples side by side at the top of the zip). Opening a .zip unzips it into a folder beside it, then opens its
//! project file with sample paths relative to that folder. FILE > Export zipped
//! project... writes the project and every sample it uses into a .zip. Both run on a thread of their own behind a
//! progress panel.
//!
// spec: ui/zipped-projects.md

#![allow(deprecated)] // writes the project directly (`crate::locked`; control-plane step 14 removes this)
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use sha2::{Digest, Sha256};


/// Where a zip is unzipped when its own folder cannot be written to (a read-only drive, say): this folder in the user
/// folder.
pub const UNZIP_DIR: &str = "Unzipped projects";
/// Files already compressed are stored as they are.
const STORED: &[&str] = &["mp3", "ogg", "flac", "m4a", "aac", "opus", "zip"];

/// A zip being unzipped or written: the panel's title and file, and the bytes done of the total.
pub struct Zipping {
    pub rx: Receiver<Result<Done, String>>,
    pub job: Job,
    pub name: String,
    pub done: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Import,
    Export,
}

impl Job {
    pub fn title(self) -> &'static str {
        match self {
            Self::Import => "Unzipping project",
            Self::Export => "Zipping project",
        }
    }
}

pub enum Done {
    /// The project file unzipped, with any changes that were already in the active project when it started.
    Unzipped { project: PathBuf, approved: Option<Box<OpenBaseline>> },
    /// The zip written, how many samples it holds, and the samples not found (not in it).
    Zipped { zip: PathBuf, samples: usize, missing: Vec<String> },
}

/// The active project's unsaved state already considered by the open request, before the extraction worker started.
pub struct OpenBaseline {
    pub project: os_model::Project,
    pub tempo: f64,
    pub form: Vec<u8>,
    pub plugin_edit_revision: u64,
    pub history: u64,
}

/// The file name of a stored sample path (either slash).
pub fn file_name(p: &str) -> &str {
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

fn is_project(p: &Path) -> bool {
    crate::project_files::is_project(p)
}

// --- Opening a zip ---

/// A file in the zip: its index, its path inside the zip, its size.
type Entry = (usize, PathBuf, u64);

/// A portable project archive's entry count and total uncompressed bytes (2 GiB).
const MAX_ENTRIES: usize = 10_000;
const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Unzips `zip` into a folder beside it named after it (`unzip_into`), else under `fallback`; returns the project file:
/// the one nearest the top of the zip (then by name). Names that would leave the folder are skipped.
pub fn unzip(zip: &Path, fallback: Option<&Path>, done: &AtomicU64, total: &AtomicU64) -> Result<PathBuf, String> {
    unzip_with_limits(zip, fallback, done, total, MAX_ENTRIES, MAX_ARCHIVE_BYTES)
}

fn unzip_with_limits(
    zip: &Path,
    fallback: Option<&Path>,
    done: &AtomicU64,
    total: &AtomicU64,
    max_entries: usize,
    max_bytes: u64,
) -> Result<PathBuf, String> {
    let mut a = zip::ZipArchive::new(io::BufReader::new(File::open(zip).map_err(|e| e.to_string())?)).map_err(|e| e.to_string())?;
    if a.len() > max_entries {
        return Err(format!("the zip holds too many files (more than {max_entries})"));
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut declared_total: u64 = 0;
    let mut signature = Sha256::new();
    for i in 0..a.len() {
        let f = a.by_index_raw(i).map_err(|e| e.to_string())?;
        if f.is_dir() {
            continue;
        }
        if let Some(rel) = f.enclosed_name().filter(|p| p.components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir))) {
            let size = f.size();
            declared_total = declared_total.checked_add(size).ok_or_else(|| "the zip is too large to unzip".to_string())?;
            if declared_total > max_bytes {
                return Err("the zip is too large to unzip".to_string());
            }
            let name = rel.as_os_str().as_encoded_bytes();
            signature.update((name.len() as u64).to_le_bytes());
            signature.update(name);
            signature.update(size.to_le_bytes());
            signature.update(f.crc32().to_le_bytes());
            entries.push((i, rel, size));
        }
    }
    let project = entries
        .iter()
        .filter(|e| is_project(&e.1))
        .min_by_key(|e| (e.1.components().count(), e.1.to_string_lossy().to_lowercase()))
        .map(|e| e.1.clone())
        .ok_or_else(|| "it holds no FLP project".to_string())?;
    // Unfinished extraction folders may contain verified media, but the project is the last entry published.
    entries.sort_by_key(|(_, path, _)| u8::from(is_project(path)) + u8::from(path == &project));
    let signature = format!("{:x}", signature.finalize());
    total.store(declared_total, Ordering::Relaxed);
    let name = zip.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    let stem = if portable_name(name) { name } else { "Project" };
    let beside = zip.parent().map(|d| if d.as_os_str().is_empty() { Path::new(".") } else { d });
    let mut first_error = None;
    for base in beside.into_iter().chain(fallback) {
        let Some((dest, fresh)) = folder_for(&mut a, base, stem, &entries, &project, &signature) else { continue };
        if fresh && let Err(error) = begin_extraction(base, &dest, &signature) {
            first_error.get_or_insert_with(|| format!("{}: {error}", dest.display()));
            continue;
        }
        done.store(0, Ordering::Relaxed);
        match unzip_into(&mut a, &entries, &dest, done, max_bytes) {
            Ok(()) => {
                if pending_matches(&dest, &signature) {
                    let _ = std::fs::remove_file(pending_marker(&dest));
                }
                return Ok(dest.join(&project));
            }
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    Err(first_error.unwrap_or_else(|| "no folder to unzip it into".into()))
}

/// An existing directory can be reused if its files match the archive byte for byte and it either already has the
/// project or was reserved by an earlier extraction of this archive.
fn folder_for<R: Read + io::Seek>(archive: &mut zip::ZipArchive<R>, base: &Path, stem: &str, entries: &[Entry], project: &Path, signature: &str) -> Option<(PathBuf, bool)> {
    for n in 1..100 {
        let dir = if n == 1 { base.join(stem) } else { base.join(format!("{stem} ({n})")) };
        match std::fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // An incomplete extraction's reservation can outlive its directory.
                if std::fs::symlink_metadata(pending_marker(&dir)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                    || pending_matches(&dir, signature)
                {
                    return Some((dir, true));
                }
                continue;
            }
            Ok(m) if m.is_dir() => {}
            _ => continue,
        }
        let resuming = pending_matches(&dir, signature);
        if entries.iter().all(|entry| {
            let Some(out) = destination(&dir, &entry.1) else { return false };
            match std::fs::symlink_metadata(&out) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => resuming || entry.1 != project,
                Ok(m) if m.is_file() && m.len() == entry.2 => same_entry(archive, entry.0, &out),
                _ => false,
            }
        }) {
            return Some((dir, false));
        }
    }
    None
}

fn pending_marker(dest: &Path) -> PathBuf {
    let name = dest.file_name().unwrap_or(dest.as_os_str());
    let key = Sha256::digest(name.as_encoded_bytes());
    dest.with_file_name(format!(".lemon-unzip-{key:x}"))
}

fn pending_matches(dest: &Path, signature: &str) -> bool {
    let marker = pending_marker(dest);
    std::fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file() && m.len() == signature.len() as u64)
        && std::fs::read_to_string(marker).is_ok_and(|key| key == signature)
}

fn begin_extraction(base: &Path, dest: &Path, signature: &str) -> io::Result<()> {
    std::fs::create_dir_all(base)?;
    std::fs::create_dir(dest)?;
    if !pending_matches(dest, signature) {
        if let Err(error) = crate::replace_file::write_new(&pending_marker(dest), |file| file.write_all(signature.as_bytes())) {
            let _ = std::fs::remove_dir(dest);
            return Err(error);
        }
    }
    Ok(())
}

/// Archive components are relative. An existing symlink in the destination may point outside it.
fn destination(dest: &Path, rel: &Path) -> Option<PathBuf> {
    let mut path = dest.to_path_buf();
    for part in rel.components() {
        path.push(part.as_os_str());
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_symlink() => return None,
            Err(e) if e.kind() != io::ErrorKind::NotFound => return None,
            _ => {}
        }
    }
    Some(path)
}

fn same_entry<R: Read + io::Seek>(archive: &mut zip::ZipArchive<R>, index: usize, path: &Path) -> bool {
    let (Ok(entry), Ok(existing)) = (archive.by_index(index), File::open(path)) else { return false };
    crate::data_folder::same_contents(entry, existing).unwrap_or(false)
}

/// Writes the zip's files into `dest`; a file already there with the same contents is kept. Each file is written beside
/// its place, then moved in, so a stopped unzip leaves no part file under a real name.
fn unzip_into<R: Read + io::Seek>(
    a: &mut zip::ZipArchive<R>,
    entries: &[Entry],
    dest: &Path,
    done: &AtomicU64,
    max_bytes: u64,
) -> Result<(), String> {
    let err = |p: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
    let mut extracted: u64 = 0;
    for (i, rel, size) in entries {
        let out = destination(dest, rel).ok_or_else(|| err(rel, &"unsafe extraction destination"))?;
        if let Ok(m) = std::fs::symlink_metadata(&out) {
            if !m.is_file() || m.len() != *size || !same_entry(a, *i, &out) {
                return Err(err(&out, &"a different file already exists"));
            }
            extracted = extracted.checked_add(*size).filter(|n| *n <= max_bytes)
                .ok_or_else(|| err(&out, &"unzipped data exceeds size limit"))?;
            done.fetch_add(*size, Ordering::Relaxed);
            continue;
        }
        if let Some(d) = out.parent() {
            std::fs::create_dir_all(d).map_err(|e| err(d, &e))?;
        }
        let remaining = max_bytes.saturating_sub(extracted);
        let mut f = a.by_index(*i).map_err(|e| err(rel, &e))?;
        let copied = crate::replace_file::write_new(&out, |file| {
            let copied = copy_limited(&mut f, io::BufWriter::new(file), done, remaining.min(*size))?;
            if copied != *size {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "archive entry is shorter than its declared size"));
            }
            Ok(copied)
        }).map_err(|e| err(&out, &e))?;
        extracted = extracted.saturating_add(copied);
    }
    Ok(())
}

/// Copies up to `limit` bytes from `r` into `w` using `Read::take(limit + 1)`, failing if the stream yields more bytes
/// than `limit`. Used for extraction and for media whose length may change while an export is running.
fn copy_limited(r: &mut impl Read, mut w: impl Write, done: &AtomicU64, limit: u64) -> io::Result<u64> {
    let mut limited = r.take(limit.saturating_add(1));
    let mut buf = vec![0u8; 256 * 1024];
    let mut copied: u64 = 0;
    loop {
        let n = match limited.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        copied = copied.saturating_add(n as u64);
        if copied > limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "archive entry exceeds its size limit"));
        }
        w.write_all(&buf[..n])?;
        done.fetch_add(n as u64, Ordering::Relaxed);
    }
    w.flush()?;
    Ok(copied)
}

// --- Writing a zip ---

/// What goes into the zip besides the project file: each sample file once, under the name it has in the zip.
#[derive(Default)]
pub struct Pack {
    /// The project file's name in the zip (no sample takes it).
    pub project: String,
    pub files: Vec<(PathBuf, String)>,
    /// Samples the project names that were not found (file names).
    pub missing: Vec<String>,
}

impl Pack {
    /// The archived model uses paths relative to itself; the normal project keeps its original paths. Reserve the
    /// names of missing sources so opening the archive cannot replace a missing source with a packaged namesake.
    pub fn gather(&mut self, st: &crate::settings_file::SettingsStore, p: &mut os_model::Project) -> Result<(), &'static str> {
        use os_model::DataFolder;

        let mut available = Vec::new();
        let mut latin1 = HashSet::new();
        for ch in &mut p.channels {
            crate::project_files::visit_media(ch, |stored, latin1_only| {
                if !stored.trim().is_empty() {
                    let real = PathBuf::from(crate::plugins::resolve_sample(st, stored));
                    if real.is_file() {
                        if latin1_only {
                            latin1.insert(real.clone());
                        }
                        available.push((stored.to_owned(), real));
                    } else {
                        self.missing.push(file_name(stored).to_owned());
                    }
                }
                None
            })?;
        }
        let mut paths = HashMap::new();
        for (stored, real) in available {
            let name = match self.files.iter().find(|(f, _)| *f == real) {
                Some((_, n)) => n.clone(),
                None => {
                    let original = real.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    let original = if latin1.contains(&real) {
                        original.chars().map(|c| if u8::try_from(c).is_ok() { c } else { '_' }).collect()
                    } else {
                        original
                    };
                    let name = self.free_name(&original);
                    // A stock sampler may store its path in a single-byte length field.
                    let name = if name.len() > 253 {
                        let (stem, ext) = original.rsplit_once('.').unwrap_or((&original, ""));
                        let stem = &stem[..stem.floor_char_boundary(180)];
                        let ext = &ext[..ext.floor_char_boundary(48)];
                        self.free_name(&if ext.is_empty() { stem.to_owned() } else { format!("{stem}.{ext}") })
                    } else {
                        name
                    };
                    self.files.push((real, name.clone()));
                    name
                }
            };
            paths.insert(stored, format!("./{name}"));
        }
        for ch in &mut p.channels {
            crate::project_files::visit_media(ch, |stored, _| paths.get(stored).cloned())?;
        }
        // The extracted copy belongs to its own data folder. Drop the source machine's stored directory.
        if let Some(folder) = &mut p.data_folder
            && matches!(folder.choice, DataFolder::RELATIVE | DataFolder::SPECIFIED)
        {
            folder.choice = DataFolder::RELATIVE;
            folder.folder.clear();
        }
        Ok(())
    }

    /// `name`, else `<stem>_2.<ext>` and on, so no two files in the zip share a name (case does not count).
    fn free_name(&self, name: &str) -> String {
        let taken = |n: &str| {
            let lower = n.to_lowercase();
            self.project.to_lowercase() == lower
                || self.files.iter().any(|(_, f)| f.to_lowercase() == lower)
                || self.missing.iter().any(|f| f.to_lowercase() == lower)
        };
        if !taken(name) {
            return name.to_string();
        }
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
            _ => (name, String::new()),
        };
        (2..).map(|n| format!("{stem}_{n}{ext}")).find(|n| !taken(n)).expect("a free name")
    }
}

fn portable_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && matches!(&stem.as_bytes()[..3], b"COM" | b"LPT") && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    crate::data_folder::valid_name(name) && name.trim() == name && !name.ends_with('.') && !reserved
}

/// Writes the zip: the project file, then the samples, side by side at its top. Written beside `zip`, then moved in.
pub fn write_zip(zip: &Path, flp: &[u8], pack: &Pack, done: &AtomicU64, total: &AtomicU64) -> Result<(), String> {
    write_zip_with_limits(zip, flp, pack, done, total, MAX_ENTRIES, MAX_ARCHIVE_BYTES)
}

fn write_zip_with_limits(
    zip: &Path,
    flp: &[u8],
    pack: &Pack,
    done: &AtomicU64,
    total: &AtomicU64,
    max_entries: usize,
    max_bytes: u64,
) -> Result<(), String> {
    use zip::write::SimpleFileOptions;
    use zip::CompressionMethod;
    if pack.files.len() >= max_entries {
        return Err(format!("a zipped project can contain at most {max_entries} files, including the project file"));
    }
    if let Some((_, name)) = pack.files.iter().find(|(_, name)| is_project(Path::new(name))) {
        return Err(format!("Cannot store sample {name:?} with a project filename"));
    }
    let mut names = std::collections::HashSet::new();
    for name in std::iter::once(&pack.project).chain(pack.files.iter().map(|(_, name)| name)) {
        if !portable_name(name) || !names.insert(name.to_lowercase()) {
            return Err(format!("Cannot store {name:?} as a unique portable archive filename"));
        }
    }
    let mut bytes = flp.len() as u64;
    let mut sizes = Vec::with_capacity(pack.files.len());
    let size_error = || format!("a zipped project can contain at most {max_bytes} uncompressed bytes");
    if bytes > max_bytes {
        return Err(size_error());
    }
    for (path, _) in &pack.files {
        let metadata = std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
        if !metadata.is_file() {
            return Err(format!("{} is not a file", path.display()));
        }
        let size = metadata.len();
        bytes = bytes.checked_add(size).filter(|&size| size <= max_bytes).ok_or_else(size_error)?;
        sizes.push(size);
    }
    done.store(0, Ordering::Relaxed);
    total.store(bytes, Ordering::Relaxed);
    let options = |name: &str, size: u64| {
        let stored = Path::new(name).extension().is_some_and(|e| STORED.iter().any(|s| e.eq_ignore_ascii_case(s)));
        SimpleFileOptions::default()
            .compression_method(if stored { CompressionMethod::Stored } else { CompressionMethod::Deflated })
            .large_file(size >= u64::from(u32::MAX))
    };
    crate::replace_file::staged_write(zip, None, |file| {
        let mut w = zip::ZipWriter::new(io::BufWriter::new(file));
        w.start_file(pack.project.as_str(), options(&pack.project, flp.len() as u64))?;
        w.write_all(flp)?;
        done.fetch_add(flp.len() as u64, Ordering::Relaxed);
        for ((file, name), size) in pack.files.iter().zip(&sizes) {
            let with_path = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", file.display()));
            let mut r = File::open(file).map_err(with_path)?;
            w.start_file(name.as_str(), options(name, *size))?;
            let copied = copy_limited(&mut r, &mut w, done, *size).map_err(with_path)?;
            if copied != *size {
                return Err(with_path(io::Error::new(io::ErrorKind::UnexpectedEof, "media became shorter during export")));
            }
        }
        w.finish()?.flush()
    }).map_err(|e| format!("{}: {e}", zip.display()))
}

// --- Both ---

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("os_zipped_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut w = zip::ZipWriter::new(File::create(path).unwrap());
        for (n, b) in files {
            w.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b).unwrap();
        }
        w.finish().unwrap();
    }

    fn names(zip: &Path) -> Vec<String> {
        let mut a = zip::ZipArchive::new(File::open(zip).unwrap()).unwrap();
        (0..a.len()).map(|i| a.by_index(i).unwrap().name().unwrap().to_string()).collect()
    }

    #[test]
    fn archived_project_keeps_its_audio_and_backups_in_the_extraction_folder() {
        use crate::project_io::{self, Kept, WriteKind};
        use os_model::DataFolder;

        let d = temp("portable-data");
        let data = d.join("Source data");
        std::fs::create_dir(&data).unwrap();
        let source = data.join("Take.wav");
        os_engine::wav::write_f32_stereo(&mut File::create(&source).unwrap(), 44100, &[0.25; 512]).unwrap();
        let source_audio = std::fs::read(&source).unwrap();
        let original = d.join("Source.lemon");
        let fresh = || crate::session::Session::new(crate::projects::test_project(),
            crate::transport::Transport::new(None), crate::settings_file::SettingsStore::memory());
        let mut session = fresh();
        session.project.get_mut().data_folder = Some(DataFolder {
            choice: DataFolder::SPECIFIED, folder: data.to_str().unwrap().into(),
        });
        session.project.get_mut().channels[0].sample_path = Some(source.to_str().unwrap().into());
        assert!(project_io::save(&mut session, &original).0.is_ok());
        let original_first = std::fs::read(&original).unwrap();
        session.project.get_mut().info.title = Some("Source edit".into());
        assert!(project_io::save(&mut session, &original).0.is_ok());
        let original_bytes = std::fs::read(&original).unwrap();
        let source_backups = data.join(crate::data_folder::BACKUP_DIR);
        let source_history = crate::backup::project_folder(&source_backups, &original);
        let overwritten = std::fs::read_dir(&source_history).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read(&overwritten).unwrap(), original_first);

        let kept = Kept::of(&session);
        let before = session.project.clone();
        let settings = session.settings.clone();
        let archive = d.join("archived.lemon");
        let mut pack = Pack { project: "Song.lemon".into(), ..Default::default() };
        let mut gathered = Ok(());
        assert!(project_io::write_in(&mut session, &archive, before, Vec::new(), WriteKind::Archive,
            &mut |p| gathered = pack.gather(&settings, p)).0.is_ok());
        gathered.unwrap();
        kept.put(&mut session);
        let zip = d.join("Portable.zip");
        let (done, total) = (AtomicU64::new(0), AtomicU64::new(0));
        write_zip(&zip, &std::fs::read(&archive).unwrap(), &pack, &done, &total).unwrap();
        let opened = unzip(&zip, None, &done, &total).unwrap();
        let mut reopened = fresh();
        project_io::open_headless(&mut reopened, &opened).unwrap();
        let path = reopened.project.channels[0].sample_path.as_deref().unwrap();
        let resolved = PathBuf::from(crate::plugins::resolve_sample(&settings, path));
        assert_eq!(resolved, opened.with_file_name("Take.wav"));
        assert_eq!(os_engine::sample::load_shared(&resolved).unwrap().left[0], 0.25);

        let portable_previous = std::fs::read(&opened).unwrap();
        reopened.project.get_mut().info.title = Some("Portable edit".into());
        assert!(project_io::save(&mut reopened, &opened).0.is_ok());
        let portable_history = crate::backup::project_folder(&opened.with_file_name(crate::data_folder::BACKUP_DIR), &opened);
        let misplaced = crate::backup::project_folder(&source_backups, &opened);
        assert!(!misplaced.exists(), "the portable project wrote backups into {}", source_backups.display());
        let portable_backup = std::fs::read_dir(portable_history).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read(portable_backup).unwrap(), portable_previous);
        project_io::open_headless(&mut reopened, &opened).unwrap();
        assert_eq!(reopened.project.info.title.as_deref(), Some("Portable edit"));
        assert_eq!(reopened.project.channels[0].sample_path.as_deref(), Some("./Take.wav"));
        assert_eq!(std::fs::read(overwritten).unwrap(), original_first);
        assert_eq!(std::fs::read(original).unwrap(), original_bytes);
        assert_eq!(std::fs::read(source).unwrap(), source_audio);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A zip unzips beside itself and the project nearest its top is the one opened; names leaving the folder are
    /// skipped; unzipping it again uses the same folder, and a folder holding other files of those names is not used.
    #[test]
    fn unzips_beside_the_zip() {
        let d = temp("unzip");
        let zip = d.join("Song pack.zip");
        make_zip(&zip, &[("old/Backup.flp", b"b"), ("Song.flp", b"song"), ("Kick.wav", b"kick"), ("../evil.txt", b"x")]);
        let (done, total) = (AtomicU64::new(0), AtomicU64::new(0));
        let project = unzip(&zip, None, &done, &total).unwrap();
        assert_eq!(project, d.join("Song pack").join("Song.flp"));
        assert_eq!(std::fs::read(d.join("Song pack/Kick.wav")).unwrap(), b"kick");
        assert!(!d.join("evil.txt").exists());
        assert_eq!(done.load(Ordering::Relaxed), total.load(Ordering::Relaxed));
        assert_eq!(unzip(&zip, None, &done, &total).unwrap(), project, "unzipped before: the same folder");
        std::fs::write(d.join("Song pack/Kick.wav"), b"KICK").unwrap();
        assert_eq!(unzip(&zip, None, &done, &total).unwrap(), d.join("Song pack (2)").join("Song.flp"));
        assert_eq!(std::fs::read(d.join("Song pack/Kick.wav")).unwrap(), b"KICK");
        assert_eq!(std::fs::read(d.join("Song pack (2)/Kick.wav")).unwrap(), b"kick");
        make_zip(&d.join("empty.zip"), &[("a.wav", b"a")]);
        assert!(unzip(&d.join("empty.zip"), None, &done, &total).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn interrupted_extract_hides_the_project_and_reuses_verified_media_on_retry() {
        let d = temp("interrupted");
        let zip = d.join("Song.zip");
        let settings = crate::settings_file::SettingsStore::memory();
        let mut session = crate::session::Session::new(crate::projects::default_project(&settings), crate::transport::Transport::new(None), settings.clone());
        session.project.get_mut().channels[0].sample_path = Some("./First.wav".into());
        let second = crate::projects::add_channel(session.project.get_mut());
        session.project.get_mut().channels[second].sample_path = Some("./Second.wav".into());
        let seed = d.join("Seed.lemon");
        assert!(crate::project_io::save(&mut session, &seed).0.is_ok());
        let bytes = std::fs::read(&seed).unwrap();
        let wave = |level| {
            let mut bytes = Vec::new();
            os_engine::wav::write_f32_stereo(&mut bytes, 44_100, &[level; 882]).unwrap();
            bytes
        };
        let first_media = wave(0.25);
        let second_media = wave(-0.5);
        let mut writer = zip::ZipWriter::new(File::create(&zip).unwrap());
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in [("Song.lemon", &bytes), ("First.wav", &first_media), ("Second.wav", &second_media)] {
            writer.start_file(name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
        let pristine = std::fs::read(&zip).unwrap();
        let mut corrupt = pristine.clone();
        let at = corrupt.windows(second_media.len()).position(|bytes| bytes == second_media).unwrap();
        corrupt[at + second_media.len() - 1] ^= 1;
        std::fs::write(&zip, corrupt).unwrap();

        let (done, total) = (AtomicU64::new(0), AtomicU64::new(0));
        let dest = d.join("Song");
        let project = dest.join("Song.lemon");
        assert!(unzip(&zip, None, &done, &total).is_err());
        assert!(!project.exists(), "the project is published only after its media");
        assert_eq!(Sha256::digest(std::fs::read(dest.join("First.wav")).unwrap()), Sha256::digest(&first_media));
        assert!(!dest.join("Second.wav").exists());

        std::fs::write(&zip, pristine).unwrap();
        assert_eq!(unzip(&zip, None, &done, &total).unwrap(), project);
        assert_eq!(std::fs::read(&project).unwrap(), bytes);
        for (file, content) in [("First.wav", &first_media), ("Second.wav", &second_media)] {
            assert_eq!(Sha256::digest(std::fs::read(dest.join(file)).unwrap()), Sha256::digest(content));
        }
        crate::project_io::open_headless(&mut session, &project).unwrap();
        let moved = d.join("Moved.lemon");
        session.set_tempo(146.0);
        assert!(crate::project_io::save(&mut session, &moved).0.is_ok());
        crate::project_io::open_headless(&mut session, &moved).unwrap();
        assert_eq!(session.tempo(), 146.0);
        for (row, content) in [&first_media, &second_media].into_iter().enumerate() {
            let stored = session.project.channels[row].sample_path.as_deref().unwrap();
            let actual = crate::plugins::resolve_sample(&settings, stored);
            assert_eq!(Sha256::digest(std::fs::read(actual).unwrap()), Sha256::digest(content));
        }
        assert_eq!(std::fs::read_dir(dest).unwrap().count(), 3);
        assert!(!pending_marker(&d.join("Song")).exists());
        assert!(!d.join("Song (2)").exists());
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn failed_export_preserves_the_destination_and_retry_replaces_it_whole() {
        let d = temp("export-interrupted");
        let zip = d.join("Prior.zip");
        make_zip(&zip, &[("Previous.lemon", b"original project")]);
        let original = std::fs::read(&zip).unwrap();
        #[cfg(unix)]
        let mut old_reader = {
            let reader = File::open(&zip).unwrap();
            reader.lock_shared().unwrap();
            reader
        };
        let media = d.join("Kick.wav");
        let pack = Pack { project: "Next.lemon".into(), files: vec![(media.clone(), "Kick.wav".into())], ..Default::default() };
        let (done, total) = (AtomicU64::new(0), AtomicU64::new(0));
        assert!(write_zip(&zip, b"edited", &pack, &done, &total).is_err());
        assert_eq!(std::fs::read(&zip).unwrap(), original);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        std::fs::write(&media, b"audio").unwrap();
        write_zip(&zip, b"edited", &pack, &done, &total).unwrap();
        assert_eq!(names(&zip), ["Next.lemon", "Kick.wav"]);
        assert_eq!(std::fs::read(&media).unwrap(), b"audio");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2);
        #[cfg(unix)]
        {
            let mut held_bytes = Vec::new();
            old_reader.read_to_end(&mut held_bytes).unwrap();
            assert_eq!(held_bytes, original);
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Two samples of one name: the second is renamed, in the zip and in its project file.
    #[test]
    fn names_in_the_zip_are_unique() {
        let mut p = Pack { project: "Song.flp".into(), ..Default::default() };
        p.files.push((PathBuf::from("a/Kick.wav"), "Kick.wav".into()));
        assert_eq!(p.free_name("kick.WAV"), "kick_2.WAV");
        assert_eq!(p.free_name("Song.flp"), "Song_2.flp");
        assert_eq!(p.free_name("Snare.wav"), "Snare.wav");
    }

    #[cfg(feature = "stock-slicer")]
    #[test]
    fn archived_slicer_loads_the_packaged_loop_and_keeps_its_settings() {
        use lemon_slicer::state::{Slice, State};

        let dir = temp("slicer");
        let source = dir.join("Loop.wav");
        let audio = vec![0.25; 882];
        os_engine::wav::write_f32_stereo(&mut File::create(&source).unwrap(), 44_100, &audio).unwrap();
        let mut state = State::default();
        state.set_path(source.to_str().unwrap());
        state.slices.push(Slice { flags: 1, ..Slice::at(220) });
        state.tail.extend([91, 0, 37]);
        let mut project = crate::projects::test_project();
        let ch = &mut project.channels[0];
        ch.kind = os_model::ChannelKind::Plugin;
        ch.plugin = Some(crate::slicer::FILE_NAME.into());
        ch.plugin_state = Some(state.to_bytes());
        project.channels.truncate(1);

        let archive = archive_project(&dir, project, |pack| {
            assert_eq!(pack.files, [(source.clone(), "Loop.wav".into())]);
            std::fs::remove_file(&source).unwrap();
        });
        let settings = crate::settings_file::SettingsStore::memory();
        os_engine::sample::set_thread_search_folders(vec![archive.parent().unwrap().to_owned()]);
        let (_, reopened, _) = crate::project_io::read(&archive).unwrap();
        let reopened = reopened.channels[0].plugin_state.as_deref().unwrap();
        state.set_path("./Loop.wav");
        assert_eq!(reopened, state.to_bytes());
        let loaded = crate::slicer::plugin_state(&settings, reopened);
        let path = crate::plugins::sample_path_of(&loaded).unwrap();
        assert_eq!(PathBuf::from(path), archive.with_file_name("Loop.wav"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(feature = "stock-drum-sampler")]
    #[test]
    fn archived_fpc_keeps_every_pad_layer_and_resolves_its_own_sample() {
        use lemon_drum_sampler::state::{new_layer, Node, State, L_PATH, L_VEL_HI};

        let dir = temp("fpc");
        let first = dir.join("one/Kick.wav");
        let second = dir.join("two/Kick.wav");
        for (path, value) in [(&first, 0.2), (&second, 0.4)] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            os_engine::wav::write_f32_stereo(&mut File::create(path).unwrap(), 44_100, &vec![value; 882]).unwrap();
        }
        let mut state = State::default();
        state.set_sample(0, first.to_str().unwrap());
        state.set_layer(0, 0, L_VEL_HI, 64);
        let Node::Tree(_, pad) = &mut state.nodes[0] else { unreachable!() };
        let mut second_layer = new_layer(second.to_str().unwrap());
        let Node::Tree(_, nodes) = &mut second_layer else { unreachable!() };
        let Node::Leaf(L_PATH, path) = &mut nodes[0] else { unreachable!() };
        path.extend([0, 0]);
        nodes.push(Node::Leaf(0xfeed, vec![12, 7, 9]));
        pad.push(second_layer);
        let original_state = state.to_bytes();

        let mut project = crate::projects::test_project();
        project.channels.truncate(2);
        project.channels[0].sample_path = Some(first.to_string_lossy().into_owned());
        let ch = &mut project.channels[1];
        ch.kind = os_model::ChannelKind::Plugin;
        ch.plugin = Some(crate::drums::FILE_NAME.into());
        ch.sample_path = None;
        ch.plugin_state = Some(original_state.clone());

        let archive = archive_project(&dir, project, |pack| {
            assert_eq!(pack.files, [(first.clone(), "Kick.wav".into()), (second.clone(), "Kick_2.wav".into())]);
            std::fs::remove_file(&first).unwrap();
            std::fs::remove_file(&second).unwrap();
        });
        let (_, reopened, _) = crate::project_io::read(&archive).unwrap();
        assert_eq!(reopened.channels[0].sample_path.as_deref(), Some("./Kick.wav"));
        let mut drum = State::parse(reopened.channels[1].plugin_state.as_deref().unwrap()).unwrap();
        let layers = drum.pad(0).unwrap().layers;
        assert_eq!(layers.iter().map(|l| l.path.as_str()).collect::<Vec<_>>(), ["./Kick.wav", "./Kick_2.wav"]);
        os_engine::sample::set_thread_search_folders(vec![archive.parent().unwrap().to_owned()]);
        for (layer, value) in layers.iter().zip([0.2_f32, 0.4]) {
            let file = crate::plugins::resolve_sample(&crate::settings_file::SettingsStore::memory(), &layer.path);
            assert!(os_engine::sample::load_shared(Path::new(&file)).is_ok());
            let bytes = std::fs::read(file).unwrap();
            assert_eq!(bytes[bytes.len() - 4..], value.to_le_bytes());
        }
        drum.map_sample_paths(|path| match path {
            "./Kick.wav" => Some(first.to_string_lossy().into_owned()),
            "./Kick_2.wav" => Some(second.to_string_lossy().into_owned()),
            _ => None,
        });
        assert_eq!(drum.to_bytes(), original_state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(feature = "stock-soundfont")]
    #[test]
    fn archived_soundfont_resolves_beside_the_project_and_keeps_its_state() {
        use lemon_soundfont::{params::PATH_FIELD, state::State};

        let dir = temp("font");
        let source = dir.join("Kit.sf2");
        let bytes = b"font file carried unchanged";
        std::fs::write(&source, bytes).unwrap();
        let mut font = State::default();
        font.set_path(source.to_str().unwrap());
        let mut raw = font.to_bytes();
        raw.extend([9, 18, 27]);
        let mut project = crate::projects::test_project();
        project.channels.truncate(1);
        let ch = &mut project.channels[0];
        ch.kind = os_model::ChannelKind::Plugin;
        ch.plugin = Some(crate::soundfont::FILE_NAME.into());
        ch.sample_path = None;
        ch.plugin_state = Some(raw);

        let archive = archive_project(&dir, project, |pack| {
            assert_eq!(pack.files, [(source.clone(), "Kit.sf2".into())]);
            std::fs::remove_file(&source).unwrap();
        });
        let (_, reopened, _) = crate::project_io::read(&archive).unwrap();
        let reopened = reopened.channels[0].plugin_state.as_deref().unwrap();
        font.set_path("./Kit.sf2");
        let mut expected = font.to_bytes();
        expected.extend([9, 18, 27]);
        assert_eq!(reopened, expected);
        os_engine::sample::set_thread_search_folders(vec![archive.parent().unwrap().to_owned()]);
        let state = crate::soundfont::plugin_state(&crate::settings_file::SettingsStore::memory(), reopened);
        let (_, json) = os_hostlink::state::json(&state);
        let json: serde_json::Value = serde_json::from_slice(json).unwrap();
        let font_path = PathBuf::from(serde_json::from_str::<String>(json["fields"][PATH_FIELD].as_str().unwrap()).unwrap());
        assert_eq!(font_path, archive.with_file_name("Kit.sf2"));
        assert_eq!(std::fs::read(font_path).unwrap(), bytes);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(any(feature = "stock-slicer", feature = "stock-drum-sampler", feature = "stock-soundfont"))]
    fn archive_project(dir: &Path, mut project: os_model::Project, after_write: impl FnOnce(&Pack)) -> PathBuf {
        let mut pack = Pack { project: "Song.lemon".into(), ..Pack::default() };
        pack.gather(&crate::settings_file::SettingsStore::memory(), &mut project).unwrap();
        let bytes = os_flp::project::create(&project).unwrap().to_bytes().unwrap();
        let zip = dir.join("Song.zip");
        let (done, total) = (AtomicU64::new(0), AtomicU64::new(0));
        write_zip(&zip, &bytes, &pack, &done, &total).unwrap();
        after_write(&pack);
        unzip(&zip, None, &done, &total).unwrap()
    }

    #[test]
    fn export_rejects_nonportable_names_without_clobbering_a_partial_destination() {
        let d = temp("export-name");
        let zip = d.join("Song.zip");
        let part = d.join("Song.zip.part");
        let (done, total) = (AtomicU64::new(0), AtomicU64::new(0));
        for name in ["../Song.lemon", "CON.lemon", "Song.lemon."] {
            let pack = Pack { project: name.into(), ..Default::default() };
            assert!(write_zip(&zip, b"song", &pack, &done, &total).is_err());
            assert!(!part.exists());
        }
        std::fs::write(&part, b"already here").unwrap();
        let sample_as_project = Pack {
            project: "Song.lemon".into(),
            files: vec![(part.clone(), "Another.lemon".into())],
            ..Default::default()
        };
        assert!(write_zip(&zip, b"song", &sample_as_project, &done, &total).is_err());
        let pack = Pack { project: "Song.lemon".into(), ..Default::default() };
        write_zip(&zip, b"song", &pack, &done, &total).unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), b"already here");
        assert_eq!(names(&zip), ["Song.lemon"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn export_rejects_more_entries_than_lemon_can_reopen() {
        let d = temp("export-entries");
        let source = d.join("Take.wav");
        os_engine::wav::write_f32_stereo(&mut File::create(&source).unwrap(), 44_100, &[0.25; 512]).unwrap();
        let wave = std::fs::read(&source).unwrap();
        let zip = d.join("Portable.zip");
        let settings = crate::settings_file::SettingsStore::memory();
        let mut session = crate::session::Session::new(crate::projects::test_project(),
            crate::transport::Transport::new(None), settings.clone());
        session.project.get_mut().channels[0].sample_path = Some("./Take.wav".into());
        let seed = d.join("Song.lemon");
        assert!(crate::project_io::save(&mut session, &seed).0.is_ok());
        let project = std::fs::read(&seed).unwrap();
        let (done, total) = (AtomicU64::new(0), AtomicU64::new(0));
        let mut pack = Pack { project: "Song.lemon".into(), files: vec![(source.clone(), "Take.wav".into())], ..Default::default() };
        write_zip(&zip, &project, &pack, &done, &total).unwrap();
        let previous = std::fs::read(&zip).unwrap();
        pack.files.extend((1..MAX_ENTRIES).map(|n| (source.clone(), format!("Take_{n}.wav"))));
        let failed = write_zip(&zip, &project, &pack, &done, &total);
        assert!(failed.is_err_and(|error| error.contains("10000 files")), "Lemon must refuse to export a package it cannot reopen");
        assert_eq!(std::fs::read(&zip).unwrap(), previous);

        pack.files.truncate(1);
        let size = (project.len() + wave.len()) as u64;
        let failed = write_zip_with_limits(&zip, &project, &pack, &done, &total, 2, size - 1);
        assert!(failed.is_err_and(|error| error.contains("uncompressed bytes")));
        assert_eq!(std::fs::read(&zip).unwrap(), previous);

        write_zip_with_limits(&zip, &project, &pack, &done, &total, 2, size).unwrap();
        assert_eq!(done.load(Ordering::Relaxed), total.load(Ordering::Relaxed));
        let opened = unzip_with_limits(&zip, None, &done, &total, 2, size).unwrap();
        assert_eq!(std::fs::read(&opened).unwrap(), project);
        crate::project_io::open_headless(&mut session, &opened).unwrap();
        let stored = session.project.channels[0].sample_path.as_deref().unwrap();
        let resolved = PathBuf::from(crate::plugins::resolve_sample(&settings, stored));
        assert_eq!(std::fs::read(&resolved).unwrap(), wave);
        assert_eq!(os_engine::sample::load_shared(&resolved).unwrap().left[0], 0.25);
        os_engine::sample::set_thread_search_folders(Vec::new());
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Rejects archives with too many entries, huge declared sizes, or spoofed headers whose actual decompressed
    /// payload exceeds the extraction budget.
    #[test]
    fn rejects_zip_bombs_and_spoofed_headers() {
        let d = temp("bomb");
        let (done, total) = (AtomicU64::new(0), AtomicU64::new(0));

        // 1. Entry count cap.
        let many = d.join("many.zip");
        make_zip(&many, &[("Song.flp", b"s"), ("a.wav", b"a"), ("b.wav", b"b"), ("c.wav", b"c")]);
        assert!(unzip_with_limits(&many, None, &done, &total, 3, 1024).is_err());

        // 2. Declared size cap.
        let big = d.join("big.zip");
        let payload = vec![0u8; 4096];
        make_zip(&big, &[("Song.flp", b"s"), ("Big.wav", &payload)]);
        assert!(unzip_with_limits(&big, None, &done, &total, 10, 1024).is_err());

        // 3. Spoofed uncompressed-size header (header claims 10 bytes, actual deflate stream yields 4096 bytes).
        let spoofed = d.join("spoofed.zip");
        let mut raw = std::fs::read(&big).unwrap();
        let needle = 4096u32.to_le_bytes();
        let fake = 10u32.to_le_bytes();
        let mut patched = 0usize;
        for w in 0..raw.len().saturating_sub(4) {
            if raw[w..w + 4] == needle {
                raw[w..w + 4].copy_from_slice(&fake);
                patched += 1;
            }
        }
        assert!(patched >= 2, "patched local and central header uncompressed sizes");
        std::fs::write(&spoofed, &raw).unwrap();
        assert!(unzip_with_limits(&spoofed, None, &done, &total, 10, 1024).is_err());
        assert!(!d.join("spoofed/Big.wav").exists(), "oversized file was not finalized");
        assert!(!d.join("spoofed/Big.wav.part").exists(), "partial bomb file was cleaned up");

        // 4. Direct stream enforcement via Read::take(limit + 1).
        let mut out = Vec::new();
        let err = copy_limited(&mut io::Cursor::new(&payload), &mut out, &done, 1024).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(out.len() <= 1024);
        let _ = std::fs::remove_dir_all(&d);
    }
}
