// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Saving a file whole or not at all: the new bytes go into a hidden file beside it, reach the disk, and then take the
//! old file's place in one rename. A crash, a full disk or a lost power part-way leaves the old file as it was, never
//! half of the new one.

use std::fs::{File, Permissions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

/// Puts `bytes` in place of the file at `path` (or creates it). A symlink stays a link: the file it points to is
/// replaced. The old file's permissions carry over.
pub fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    replace_checked(path, bytes, |_| Ok(()))
}

/// Validate the exact file a replacement will write, after following any symbolic link.
pub(crate) fn replace_checked(path: &Path, bytes: &[u8], check: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let target = if path.is_symlink() { std::fs::canonicalize(path)? } else { path.to_path_buf() };
    check(&target)?;
    let permissions = std::fs::metadata(&target).ok().map(|m| m.permissions());
    staged_write(&target, permissions, |f| f.write_all(bytes))
}

/// Publishes `bytes` at a new pathname, leaving any existing entry intact.
pub fn create_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_new(path, |file| file.write_all(bytes))
}

/// Copies a file through the same durable staging used by a native save, without holding its bytes in memory.
pub(crate) fn copy(source: &Path, target: &Path) -> io::Result<()> {
    let mut source = File::open(source)?;
    let permissions = source.metadata()?.permissions();
    staged_write(target, Some(permissions), |out| io::copy(&mut source, out).map(|_| ()))
}

pub(crate) fn staged_write(target: &Path, permissions: Option<Permissions>, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let tmp = beside(target);
    let mut f = File::create_new(&tmp)?;
    let written = (|| {
        write(&mut f)?;
        if let Some(permissions) = permissions {
            f.set_permissions(permissions)?;
        }
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, target)
    })();
    if written.is_err() {
        #[cfg(windows)]
        if let Ok(meta) = std::fs::metadata(&tmp) {
            let mut permissions = meta.permissions();
            if permissions.readonly() {
                permissions.set_readonly(false);
                let _ = std::fs::set_permissions(&tmp, permissions);
            }
        }
        let _ = std::fs::remove_file(&tmp);
        return written;
    }
    sync_parent(target);
    Ok(())
}

/// Stages a complete new file beside its destination. An occupied pathname, including a dangling symlink, wins.
pub(crate) fn write_new<T>(target: &Path, write: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let mut staged = tempfile::Builder::new().prefix(".lemon-save.").suffix(".tmp").tempfile_in(parent)?;
    let value = write(staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(target).map_err(|e| e.error)?;
    sync_parent(target);
    Ok(value)
}

/// Flush the directory entry after publication where the platform allows a directory handle.
pub(crate) fn sync_parent(target: &Path) {
    #[cfg(unix)]
    if let Some(dir) = target.parent().and_then(|d| std::fs::File::open(if d.as_os_str().is_empty() { Path::new(".") } else { d }).ok()) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = target;
}

/// The hidden file beside `target` the new bytes go into first: its name starts with a dot and does not end in the
/// project's extension, so neither the browser nor a file dialog lists it.
pub(crate) fn beside(target: &Path) -> PathBuf {
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".lemon-save.{}.{seq}.tmp", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lemon-replace-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The new bytes take the old ones' place, and nothing else is left in the folder.
    #[test]
    fn a_file_is_replaced_whole() {
        let d = dir("whole");
        let p = d.join("Song.lemon");
        replace(&p, b"first").unwrap();
        replace(&p, b"second, longer").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"second, longer");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no file left beside it");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_long_destination_keeps_a_short_temporary_name() {
        let d = dir("long-name");
        // Under common 255-character component limits, including NTFS, the destination is valid.
        let p = d.join(format!("{}.lemon", "x".repeat(244)));
        assert!(beside(&p).file_name().unwrap().len() < 64);
        // An older host or a mount with shorter full-path limits may reject the destination itself.
        if std::fs::write(&p, b"old").is_ok() {
            replace(&p, b"new").unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), b"new");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A write that cannot be made leaves the old file as it was, and no file beside it.
    #[test]
    fn a_failed_write_leaves_the_old_file() {
        let d = dir("failed");
        let p = d.join("Song.lemon");
        replace(&p, b"old").unwrap();
        // The target is a folder now: the rename over it fails after the new bytes were written.
        let q = d.join("Folder.lemon");
        std::fs::create_dir(&q).unwrap();
        std::fs::write(q.join("inside"), b"x").unwrap();
        assert!(replace(&q, b"new").is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"old");
        assert!(!std::fs::read_dir(&d).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".tmp")), "nothing left beside it");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn an_interrupted_stream_does_not_publish_a_partial_backup() {
        let d = dir("short-read");
        let backup = d.join("previous.lemon");
        let result = staged_write(&backup, None, |f| {
            f.write_all(b"partial")?;
            Err(io::ErrorKind::UnexpectedEof.into())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0);
        let original = d.join("current.lemon");
        std::fs::write(&original, b"previous project bytes").unwrap();
        copy(&original, &backup).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), b"previous project bytes");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_new_file_is_published_only_when_complete_and_unoccupied() {
        let d = dir("publish-new");
        let target = d.join("copy.wav");
        let result = write_new(&target, |file| {
            file.write_all(b"partial")?;
            Err::<(), _>(io::ErrorKind::UnexpectedEof.into())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0);

        let result = write_new(&target, |file| {
            file.write_all(b"completed")?;
            std::fs::write(&target, b"a different file")
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&target).unwrap(), b"a different file");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A symlink stays a link to the file it points to, which gets the new bytes; the file's permissions stay.
    #[cfg(unix)]
    #[test]
    fn a_link_and_the_permissions_stay() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("link");
        let real = d.join("real.lemon");
        std::fs::write(&real, b"old").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = d.join("link.lemon");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        replace(&link, b"new").unwrap();
        assert!(link.is_symlink(), "still a link");
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        let _ = std::fs::remove_dir_all(d);
    }

    /// Concurrent saves to the same path use distinct temp files and never collide.
    #[test]
    fn concurrent_replaces_do_not_collide() {
        let d = dir("concurrent");
        let p = d.join("Song.lemon");
        assert_ne!(beside(&p), beside(&p), "distinct temp names per save");
        std::thread::scope(|s| {
            for t in 0..8usize {
                let p = p.clone();
                s.spawn(move || {
                    for i in 0..10usize {
                        replace(&p, format!("thread-{t}-iter-{i}").as_bytes()).unwrap();
                    }
                });
            }
        });
        assert!(p.is_file());
        assert!(!std::fs::read_dir(&d).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        let _ = std::fs::remove_dir_all(d);
    }
}
