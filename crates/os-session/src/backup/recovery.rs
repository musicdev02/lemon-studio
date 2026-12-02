// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! An autosave can be offered after an unclean exit. A separate OS file lock distinguishes a live
//! session from a stopped one. The index points to complete autosaves and owns none of their media.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::session::Session;

static NEXT: AtomicU64 = AtomicU64::new(0);
const PREVIOUS_SNAPSHOTS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    project: Option<PathBuf>,
    backup: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous: Vec<PathBuf>,
}

/// An autosave from a session that no longer holds its recovery lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    index: PathBuf,
    record: Record,
    fallback: Option<usize>,
}

impl Snapshot {
    pub fn project(&self) -> Option<&Path> {
        self.record.project.as_deref()
    }

    pub fn backup(&self) -> &Path {
        self.fallback.map_or(self.record.backup.as_path(), |index| self.record.previous[index].as_path())
    }

    /// Chooses the first readable backup written by this session, including across data folder changes.
    pub fn readable(mut self) -> Option<Self> {
        if crate::project_io::read(&self.record.backup).is_ok() {
            self.fallback = None;
            return Some(self);
        }
        self.fallback = Some(self.record.previous.iter().take(PREVIOUS_SNAPSHOTS)
            .position(|path| crate::project_io::read(path).is_ok())?);
        Some(self)
    }

    pub fn is_fallback(&self) -> bool {
        self.fallback.is_some()
    }

    /// Guards against two started windows opening the same recovery snapshot.
    pub fn claim(&self) -> io::Result<Lease> {
        let lock = available(&self.index)?.ok_or_else(|| io::Error::from(io::ErrorKind::WouldBlock))?;
        if read(&self.index)? != self.record {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the recovery snapshot changed"));
        }
        Ok(Lease { index: self.index.clone(), lock: Some(lock), clear: false })
    }
}

#[derive(Debug)]
pub struct Lease {
    index: PathBuf,
    lock: Option<File>,
    clear: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.clear {
            let _ = fs::remove_file(&self.index);
        }
        drop(self.lock.take());
        if self.clear && !self.index.exists() {
            let _ = fs::remove_file(self.index.with_extension("lock"));
        }
    }
}

#[derive(Debug)]
pub(super) struct Journal {
    pub(super) id: String,
    pub(super) lease: Option<Lease>,
}

impl Default for Journal {
    fn default() -> Self {
        let clock = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        Self { id: format!("{}-{clock}-{seq}", std::process::id()), lease: None }
    }
}

impl Journal {
    pub(super) fn write(&mut self, project: Option<&Path>, backup: &Path) -> io::Result<()> {
        let Some(dir) = directory() else { return Ok(()) };
        let mut record = Record {
            project: project.map(std::path::absolute).transpose()?,
            backup: std::path::absolute(backup)?,
            previous: Vec::new(),
        };
        if self.lease.is_none() {
            fs::create_dir_all(&dir)?;
            let index = dir.join(format!("{}.json", self.id));
            let lock_path = index.with_extension("lock");
            let lock = OpenOptions::new().read(true).write(true).create_new(true).open(&lock_path)?;
            if let Err(error) = lock.lock() {
                drop(lock);
                let _ = fs::remove_file(lock_path);
                return Err(error);
            }
            self.lease = Some(Lease { index, lock: Some(lock), clear: true });
        }
        let index = &self.lease.as_ref().expect("the session holds its recovery lock").index;
        // A journal keeps only backups it has committed for this project, regardless of their directories.
        if let Ok(old) = read(index) && old.project == record.project {
            record.previous = std::iter::once(old.backup).chain(old.previous)
                .filter(|path| *path != record.backup).take(PREVIOUS_SNAPSHOTS).collect();
        }
        crate::replace_file::replace(index, &serde_json::to_vec(&record)?)
    }
}

fn directory() -> Option<PathBuf> {
    super::folder().map(|p| p.join(".recovery"))
}

fn available(index: &Path) -> io::Result<Option<File>> {
    let lock = OpenOptions::new().read(true).write(true).open(index.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

fn read(index: &Path) -> io::Result<Record> {
    let meta = fs::metadata(index)?;
    if !meta.is_file() || meta.len() > 64 * 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(serde_json::from_slice(&fs::read(index)?)?)
}

/// Unclaimed recovery records, newest first. Malformed records and active sessions are skipped.
pub fn pending() -> Vec<Snapshot> {
    let Some(entries) = directory().and_then(|dir| fs::read_dir(dir).ok()) else { return Vec::new() };
    let mut pending: Vec<_> = entries.flatten().filter_map(|entry| {
        let index = entry.path();
        if !index.extension().is_some_and(|ext| ext == "json") {
            return None;
        }
        let _lock = available(&index).ok()??;
        let record = read(&index).ok()?;
        let modified = entry.metadata().ok()?.modified().ok()?;
        Some((modified, Snapshot { index, record, fallback: None }))
    }).collect();
    pending.sort_by(|a, b| b.0.cmp(&a.0));
    pending.into_iter().map(|(_, snapshot)| snapshot).collect()
}

/// Resolves the recovery notification but preserves the actual backup.
pub fn dismiss(snapshot: &Snapshot) -> io::Result<()> {
    let mut lease = snapshot.claim()?;
    lease.clear = true;
    Ok(())
}

/// Keeps the same recovery record active until the restored project is saved or discarded.
pub fn adopt(session: &mut Session, mut lease: Lease) {
    lease.clear = true;
    session.backup.recovery.lease = Some(lease);
}

/// Releases the lock without normal shutdown cleanup for the app startup regression.
#[cfg(any(test, feature = "test-util"))]
pub fn simulate_interruption(session: &mut Session) {
    if let Some(mut lease) = session.backup.recovery.lease.take() {
        lease.clear = false;
    }
}
