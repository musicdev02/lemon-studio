// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! WAVs newly created by a recording step. Undo may move unreferenced files into the project's
//! recording trash. Keeping their location in the step lets Redo restore the audio.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone)]
pub(crate) struct RecordingFile {
    pub path: PathBuf,
    pub saved: bool,
    trashed: Option<PathBuf>,
    stamp: (u64, SystemTime),
}

fn stamp(path: &Path) -> io::Result<(u64, SystemTime)> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::other("expected a recording file"));
    }
    Ok((metadata.len(), metadata.modified()?))
}

impl RecordingFile {
    pub fn new(path: PathBuf) -> Option<Self> {
        let stamp = stamp(&path).ok()?;
        Some(Self { path, saved: false, trashed: None, stamp })
    }

    pub fn trash(&mut self) -> io::Result<()> {
        if self.saved || self.trashed.is_some() || stamp(&self.path)? != self.stamp {
            return Ok(());
        }
        let parent = self.path.parent().ok_or_else(|| io::Error::other("recording folder not found"))?;
        let bin = parent.join(".Trash");
        match fs::create_dir(&bin) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(&bin)?.is_dir() => {}
            Err(e) => return Err(e),
        }
        let name = self.path.file_name().ok_or_else(|| io::Error::other("recording name not found"))?;
        self.trashed = Some(move_unique(&self.path, &bin.join(name))?);
        Ok(())
    }

    /// Restore the file; if the original name has been taken, preserve both files and return the new name.
    pub fn restore(&mut self) -> io::Result<Option<(PathBuf, PathBuf)>> {
        let Some(trashed) = &self.trashed else { return Ok(None) };
        if !trashed.exists() && stamp(&self.path).is_ok_and(|s| s == self.stamp) {
            self.trashed = None;
            return Ok(None);
        }
        let new = move_unique(trashed, &self.path)?;
        self.trashed = None;
        let previous = std::mem::replace(&mut self.path, new.clone());
        Ok((previous != new).then_some((previous, new)))
    }

    pub fn in_trash(&self) -> Option<&Path> {
        self.trashed.as_deref().filter(|p| p.is_file())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redo_recovers_the_audio_even_if_its_original_name_has_been_taken() {
        let root = std::env::temp_dir().join(format!("lemon_recording_trash_{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("take.wav");
        fs::write(&path, b"recorded audio").unwrap();
        let mut recording = RecordingFile::new(path.clone()).unwrap();
        recording.trash().unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(recording.in_trash().unwrap()).unwrap(), b"recorded audio");
        fs::write(&path, b"another file").unwrap();
        let (before, after) = recording.restore().unwrap().unwrap();
        assert_eq!(before, path);
        assert_eq!(fs::read(&before).unwrap(), b"another file");
        assert_eq!(fs::read(&after).unwrap(), b"recorded audio");
        recording.saved = true;
        recording.trash().unwrap();
        assert!(after.exists());
        fs::remove_dir_all(root).unwrap();
    }
}

/// Only remove the old name after acquiring a new name on disk, without replacing any other file.
fn move_unique(from: &Path, desired: &Path) -> io::Result<PathBuf> {
    for n in 1.. {
        let target = if n == 1 { desired.to_path_buf() } else { crate::capture::suffixed(desired, &format!(" ({n})")) };
        match fs::hard_link(from, &target) {
            Ok(()) => {
                if let Err(e) = fs::remove_file(from) {
                    let _ = fs::remove_file(&target);
                    return Err(e);
                }
                return Ok(target);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}
