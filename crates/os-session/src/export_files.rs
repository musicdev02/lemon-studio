// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Staging and rollback for a render that publishes several audio files.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use same_file::Handle;
use tempfile::{NamedTempFile, TempPath};

#[derive(Default)]
pub(crate) struct Batch {
    outputs: Vec<Output>,
    destinations: HashSet<PathBuf>,
    created_dir: Option<PathBuf>,
}

struct Previous {
    identity: Handle,
    bytes: TempPath,
}

struct Output {
    name: PathBuf,
    target: PathBuf,
    staged: Option<TempPath>,
    identity: Handle,
    previous: Option<Previous>,
}

fn temporary(parent: &Path) -> io::Result<NamedTempFile> {
    tempfile::Builder::new().prefix(".lemon-export.").suffix(".tmp").tempfile_in(parent)
}

fn missing_is_none(target: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(target) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn file_identity(target: &Path) -> io::Result<Handle> {
    if !fs::symlink_metadata(target)?.is_file() {
        return Err(io::Error::other("The destination is no longer a regular file"));
    }
    Handle::from_path(target)
}

impl Batch {
    pub(crate) fn create_dir(&mut self, path: &Path) -> io::Result<()> {
        match fs::create_dir(path) {
            Ok(()) => self.created_dir = Some(path.to_owned()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }

    pub(crate) fn stage(&mut self, name: &Path, bytes: &[u8], create_new: bool) -> io::Result<()> {
        let parent = name.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new(".")).canonicalize()?;
        let leaf = name.file_name().ok_or_else(|| io::Error::other("Invalid export filename"))?;
        let mut target = parent.join(leaf);
        let mut metadata = missing_is_none(&target)?;
        if metadata.is_some() && create_new {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "An output with this name already exists"));
        }
        if metadata.as_ref().is_some_and(|m| m.is_symlink()) {
            target = target.canonicalize()?;
            metadata = missing_is_none(&target)?;
        }
        if !self.destinations.insert(target.clone()) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Two export outputs use the same file"));
        }
        let parent = target.parent().ok_or_else(|| io::Error::other("Invalid export folder"))?;
        let mut staged = temporary(parent)?;
        let previous = if let Some(metadata) = metadata {
            if !metadata.is_file() || metadata.permissions().readonly() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "The destination is not a writable file"));
            }
            let mut source = File::open(&target)?;
            let identity = Handle::from_file(source.try_clone()?)?;
            let mut saved = temporary(parent)?;
            io::copy(&mut source, saved.as_file_mut())?;
            saved.as_file().set_permissions(metadata.permissions())?;
            saved.as_file().sync_all()?;
            staged.as_file().set_permissions(metadata.permissions())?;
            Some(Previous { identity, bytes: saved.into_temp_path() })
        } else {
            None
        };
        staged.write_all(bytes)?;
        staged.as_file().sync_all()?;
        let identity = Handle::from_file(staged.as_file().try_clone()?)?;
        self.outputs.push(Output { name: name.to_owned(), target, staged: Some(staged.into_temp_path()), identity, previous });
        Ok(())
    }

    pub(crate) fn publish(mut self) -> Result<Vec<PathBuf>, String> {
        for i in 0..self.outputs.len() {
            if let Err(e) = self.outputs[i].publish() {
                let mut error = format!("{}: {e}", self.outputs[i].name.display());
                for output in self.outputs[..i].iter_mut().rev() {
                    if let Err(problem) = output.rollback() {
                        error.push_str(&format!("\n{}: {problem}", output.name.display()));
                    }
                }
                return Err(error);
            }
        }
        self.created_dir = None;
        Ok(self.outputs.iter().map(|output| output.name.clone()).collect())
    }

    /// A worker already staged and synced this WAV in the batch's temporary directory.
    fn adopt(&mut self, source: &Path, target: PathBuf) -> io::Result<()> {
        let identity = file_identity(source)?;
        let staged = TempPath::try_from_path(source)?;
        self.outputs.push(Output { name: target.clone(), target, staged: Some(staged), identity, previous: None });
        Ok(())
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        self.outputs.clear();
        if let Some(dir) = &self.created_dir {
            let _ = fs::remove_dir(dir);
        }
    }
}

impl Output {
    fn publish(&mut self) -> io::Result<()> {
        let staged = self.staged.take().unwrap();
        let result = if let Some(previous) = &self.previous {
            if file_identity(&self.target)? != previous.identity {
                return Err(io::Error::other("The destination changed during export"));
            }
            staged.persist(&self.target)
        } else {
            staged.persist_noclobber(&self.target)
        };
        result.map_err(|e| e.error)?;
        crate::replace_file::sync_parent(&self.target);
        Ok(())
    }

    fn rollback(&mut self) -> Result<(), String> {
        let current = file_identity(&self.target);
        let is_ours = current.as_ref().is_ok_and(|id| *id == self.identity);
        let gone = current.is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
        match self.previous.take() {
            Some(previous) if is_ours || gone => {
                let restore = if gone { previous.bytes.persist_noclobber(&self.target) } else { previous.bytes.persist(&self.target) };
                if let Err(e) = restore {
                    return Err(keep_previous(e.path, &e.error.to_string()));
                }
            }
            Some(previous) => return Err(keep_previous(previous.bytes, "The destination changed during rollback")),
            None if is_ours => fs::remove_file(&self.target).map_err(|e| format!("Could not remove the incomplete batch output ({e})"))?,
            None if gone => {}
            None => return Err("The destination changed during rollback".into()),
        }
        crate::replace_file::sync_parent(&self.target);
        Ok(())
    }
}

fn keep_previous(path: TempPath, reason: &str) -> String {
    let backup = path.to_path_buf();
    match path.keep() {
        Ok(_) => format!("{reason}. Previous output kept at {}", backup.display()),
        Err(mut error) => {
            // Retain the original bytes if the filesystem cannot adjust the temp file's attributes.
            error.path.disable_cleanup(true);
            format!("{reason}. Previous output kept at {}", backup.display())
        }
    }
}

/// Playlist tracks each have their own render worker request. Keep their output together until the last worker ends.
#[derive(Debug)]
pub struct PlaylistStems {
    root: PathBuf,
    name: String,
    staging: tempfile::TempDir,
    files: Vec<PathBuf>,
}

impl PlaylistStems {
    pub fn new(root: &Path, name: &str) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let staging = tempfile::Builder::new().prefix(".lemon-tracks.").tempdir_in(root)?;
        Ok(Self { root: root.to_owned(), name: name.to_owned(), staging, files: Vec::new() })
    }

    pub fn staging_dir(&self) -> &Path {
        self.staging.path()
    }

    pub fn track_done(&mut self, files: Vec<PathBuf>) -> Result<(), &'static str> {
        let [file]: [PathBuf; 1] = files.try_into().map_err(|_| "The track did not produce one WAV")?;
        if file.parent() != Some(self.staging_dir()) {
            return Err("The track was rendered outside the staging folder");
        }
        self.files.push(file);
        Ok(())
    }

    pub fn publish(self) -> Result<(usize, PathBuf), String> {
        if self.files.is_empty() {
            return Err("No playlist tracks were rendered".into());
        }
        let dir = reserve_stem_dir(&self.root, &self.name).map_err(|e| e.to_string())?;
        let mut batch = Batch::default();
        batch.created_dir = Some(dir.clone());
        for source in &self.files {
            let name = source.file_name().ok_or("The rendered track has no filename")?;
            batch.adopt(source, dir.join(name)).map_err(|e| format!("{}: {e}", source.display()))?;
        }
        let count = batch.publish()?.len();
        Ok((count, dir))
    }
}

fn reserve_stem_dir(root: &Path, stem: &str) -> io::Result<PathBuf> {
    use crate::pattern_render::{FILE_NAME_BYTES, filename_prefix};
    for n in 1.. {
        let suffix = if n == 1 { " tracks".into() } else { format!(" tracks #{n}") };
        let prefix = filename_prefix(stem, FILE_NAME_BYTES - suffix.len());
        let dir = root.join(format!("{prefix}{suffix}"));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("No available track export folder"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_destination_that_appears_during_export_rolls_back_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("Old.wav");
        let new = dir.path().join("New.wav");
        let blocked = dir.path().join("Blocked.wav");
        fs::write(&old, b"original export").unwrap();
        let mut batch = Batch::default();
        batch.stage(&old, b"replaced export", false).unwrap();
        batch.stage(&new, b"new export", false).unwrap();
        batch.stage(&blocked, b"blocked export", false).unwrap();
        assert!(!new.exists() && !blocked.exists());
        assert_eq!(fs::read(&old).unwrap(), b"original export");

        fs::write(&blocked, b"someone else's file").unwrap();
        let message = batch.publish().unwrap_err();
        assert!(message.contains("Blocked.wav"), "{message}");
        assert_eq!(fs::read(old).unwrap(), b"original export");
        assert_eq!(fs::read(blocked).unwrap(), b"someone else's file");
        assert!(!new.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
