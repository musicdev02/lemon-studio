// Copyright (C) 2026 ItsAlphaNeon
// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Project backups (settings window, File ▸ Backup). While a project is open the interval of the Autosave choice runs;
//! when it ends and the project changed since the last backup or save, the project is written to
//! `<user folder>/Projects/Backup` as `<name> (autosaved on M-D-YYYY at HhMM).lemon`, and the oldest autosaves of that
//! project beyond Maximum are deleted. Saving over a file first copies the old file there as
//! `<name> (overwritten on M-D-YYYY at HhMM).lemon`. Named projects each have a directory within the backup folder.
//! With Location's "project data folder" (the default), a project with a
//! data folder backs up to `<data folder>/Backup` instead (`crate::data_folder::backup_folder`). Not yet: Never's
//! reminder and the backups "before risky operations".
// spec: ui/settings-choices.md "Backup files", ui/data-folder.md §3

use std::fs::File;
use std::io::{self, Seek};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{Datelike, NaiveDateTime, Timelike};
use os_model::Project; // This code is a part of L e m o n S t u d i o.
use sha2::{Digest, Sha256};

use crate::prefs;

pub mod recovery;

/// The Autosave timer and what the last backup wrote.
#[derive(Debug, Default)]
pub struct Backup {
    /// The running interval (None: Never) and when it ends.
    every: Option<Duration>,
    due: Option<Instant>,
    /// This session's last backup and the project, tempo and hosted edits it holds.
    last: Option<LastBackup>,
    recovery: recovery::Journal,
}

#[derive(Debug)]
struct LastBackup {
    source: Option<PathBuf>,
    target: PathBuf,
    project: Project,
    tempo: f64,
    plugin_edit_revision: u64,
}

impl Backup {
    pub(crate) fn clear_recovery(&mut self) {
        self.recovery.lease = None;
        self.last = None;
    }
}

/// The interval of Autosave entry `i`: Never none, Rarely 15, Occasionally 10, Regularly 5, Frequently 5, Very
/// frequently 1 minute.
pub fn interval(i: usize) -> Option<Duration> {
    const MINUTES: [u64; 6] = [0, 15, 10, 5, 5, 1];
    MINUTES.get(i).copied().filter(|&m| m > 0).map(|m| Duration::from_secs(m * 60))
}

/// The global backup folder: `<user folder>/Projects/Backup` (a project with a data folder may back up there instead:
/// `crate::data_folder::backup_folder`). Tests: the folder their thread set in `TEST_DIR`, else none (nothing is
/// written).
pub fn folder() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-util"))]
    return TEST_DIR.with(|d| d.borrow().clone());
    #[cfg(not(any(test, feature = "test-util")))]
    os_paths::user_dir().map(|d| d.join("Projects").join("Backup"))
}

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    pub static TEST_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    /// The time used to name overwrite backups on this test thread.
    pub static TEST_OVERWRITE_TIME: std::cell::Cell<Option<NaiveDateTime>> = const { std::cell::Cell::new(None) };
}

/// FL's time stamp in backup names: `M-D-YYYY at HhMM`, 24-hour clock, no leading zeros but the minutes'.
pub fn stamp(t: NaiveDateTime) -> String {
    format!("{}-{}-{} at {}h{:02}", t.month(), t.day(), t.year(), t.hour(), t.minute())
}

/// A backup's file name: `<name> (<what> on <stamp>).lemon`; `what` is "autosaved" or "overwritten" (FL's names,
/// Lemon Studio's file: spec flp/lemon-format.md "Backups").
pub fn file_name(name: &str, what: &str, t: NaiveDateTime) -> String {
    BackupNames::new(name, what, t).name(0)
}

struct BackupNames {
    prefix: String,
    end: String,
}

impl BackupNames {
    fn new(title: &str, kind: &str, time: NaiveDateTime) -> Self {
        Self { prefix: format!("{title} ({kind} on {}", stamp(time)), end: format!(").{}", crate::project_files::EXT) }
    }

    fn name(&self, number: u32) -> String {
        let suffix = if number == 0 { String::new() } else { format!("+{number}") };
        format!("{}{suffix}{}", self.prefix, self.end)
    }

    /// Retention can remove the unnumbered copy while leaving newer numbers for the same minute.
    fn latest(&self, dir: &Path) -> io::Result<Option<u32>> {
        Ok(std::fs::read_dir(dir)?.flatten().filter_map(|entry| {
            let name = entry.file_name();
            let number = name.to_str()?.strip_prefix(&self.prefix)?.strip_suffix(&self.end)?;
            if number.is_empty() { Some(0) } else { number.strip_prefix('+')?.parse::<u32>().ok() }
        }).max())
    }
}

/// The name backups give the project: its file's, or `untitled` for a project never saved.
pub fn project_name(path: Option<&Path>) -> String {
    path.and_then(Path::file_stem).map_or_else(|| "untitled".to_string(), |n| n.to_string_lossy().into_owned())
}

/// A stable directory for this project file within a potentially shared backup location.
pub fn project_folder(base: &Path, project: &Path) -> PathBuf {
    let path = std::fs::canonicalize(project).unwrap_or_else(|_| {
        let absolute = std::path::absolute(project).unwrap_or_else(|_| project.to_path_buf());
        if let Some((parent, name)) = absolute.parent().zip(absolute.file_name())
            && let Ok(parent) = std::fs::canonicalize(parent)
        {
            return parent.join(name);
        }
        absolute
    });
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    base.join(format!("{digest:x}"))
}

/// When file `file` was autosaved, if it is an autosave of `name`: (year, month, day, hour, minute).
pub fn autosaved_at(file: &str, name: &str) -> Option<(u32, u32, u32, u32, u32)> {
    saved_at(file, name, "autosaved")
}

/// When backup `file` of `name` was written, if it is one of kind `what` ("autosaved" or "overwritten"): (year,
/// month, day, hour, minute).
pub fn saved_at(file: &str, name: &str, what: &str) -> Option<(u32, u32, u32, u32, u32)> {
    saved_order(file, name, what).map(|(minute, _)| minute)
}

type BackupMinute = (u32, u32, u32, u32, u32);

/// Backups written in the same minute have a numbered suffix, with the first copy unnumbered.
pub(crate) fn saved_order(file: &str, name: &str, what: &str) -> Option<(BackupMinute, u32)> {
    // Older backups are FLPs.
    let rest = file.strip_prefix(name)?.strip_prefix(" (")?.strip_prefix(what)?.strip_prefix(" on ")?;
    let rest = rest.strip_suffix(").lemon").or_else(|| rest.strip_suffix(").flp"))?;
    let (date, time) = rest.split_once(" at ")?;
    let (time, sequence) = match time.split_once('+') {
        Some((time, sequence)) if matches!(what, "autosaved" | "overwritten") && file.ends_with(".lemon")
            && sequence.bytes().all(|byte| byte.is_ascii_digit()) => (time, sequence.parse().ok()?),
        Some(_) => return None,
        None => (time, 0),
    };
    let mut d = date.split('-').map(str::parse::<u32>);
    let (Some(Ok(m)), Some(Ok(day)), Some(Ok(y)), None) = (d.next(), d.next(), d.next(), d.next()) else { return None };
    let (h, min) = time.split_once('h')?;
    Some(((y, m, day, h.parse().ok()?, min.parse().ok()?), sequence))
}

/// Deletes the oldest autosaves of `name` in `dir` beyond `max` (by the time in their names). Other projects' backups
/// and "overwritten on" copies are left alone.
pub fn prune(dir: &Path, name: &str, max: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut found: Vec<_> = entries
        .flatten()
        .filter_map(|e| {
            let at = saved_order(e.file_name().to_str()?, name, "autosaved")?;
            Some((at, e.path()))
        })
        .collect();
    if found.len() > max {
        found.sort();
        for (_, p) in &found[..found.len() - max] {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Copy the file about to be replaced into its backup folder, numbering distinct versions within the same minute.
pub fn keep_overwritten(target: &Path, dir: Option<PathBuf>) -> io::Result<()> {
    let Some(dir) = dir.filter(|_| target.is_file()) else { return Ok(()) };
    let dir = project_folder(&dir, target);
    let time = chrono::Local::now().naive_local();
    #[cfg(any(test, feature = "test-util"))]
    let time = TEST_OVERWRITE_TIME.get().unwrap_or(time);
    std::fs::create_dir_all(&dir)?;
    let names = BackupNames::new(&project_name(Some(target)), "overwritten", time);
    let latest = names.latest(&dir)?;
    let mut source = File::open(target)?;
    if let Some(number) = latest {
        let last = dir.join(names.name(number));
        if last.symlink_metadata().is_ok_and(|meta| meta.is_file()) && let Ok(snapshot) = File::open(last) {
            if crate::data_folder::same_contents(&mut source, snapshot).unwrap_or(false) {
                return Ok(());
            }
            source.rewind()?;
        }
    }
    let free = || io::Error::other("no free overwrite backup name");
    let first = latest.map_or(Some(0), |number| number.checked_add(1)).ok_or_else(free)?;
    for number in first..=u32::MAX {
        let to = dir.join(names.name(number));
        match crate::replace_file::copy_new(&mut source, &to) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => source.rewind()?,
            result => return result,
        }
    }
    Err(free())
}

/// Whether the Autosave timer ran out (it follows the interval set: Never stops it).
pub fn due(st: &crate::settings_file::SettingsStore, b: &mut Backup, now: Instant) -> bool {
    let every = interval(st.index(&prefs::AUTOSAVE));
    if every != b.every {
        b.every = every;
        b.due = every.map(|e| now + e);
    }
    b.due.is_some_and(|due| now >= due)
}

/// The timer starts again after a backup (or after finding none was needed).
pub fn rearm(b: &mut Backup, now: Instant) {
    if let Some(every) = b.every {
        b.due = Some(now + every);
    }
}

/// Whether the project changed since it was last backed up; `unsaved`: since it was last saved (or opened, or made).
pub fn changed_since(ses: &crate::session::Session, unsaved: bool) -> bool {
    changed_since_project(ses, unsaved, &ses.project)
}

/// Compares the project that will be backed up, which can omit an interface's audible preview.
pub fn changed_since_project(ses: &crate::session::Session, unsaved: bool, project: &Project) -> bool {
    unsaved && ses.backup.last.as_ref().is_none_or(|last| {
        last.source != ses.path || &last.project != project || last.tempo != ses.tempo()
            || last.plugin_edit_revision != ses.plugin_edit_revision
    })
}

/// Where a backup named for local time `t` goes (`place`).
pub enum Place {
    /// Write it there; the project and tempo it backs up.
    Write(BackupTarget, (Project, f64)),
    /// This session already wrote its copy for this minute.
    Done(PathBuf),
}

pub struct BackupTarget {
    dir: PathBuf,
    title: String,
    time: NaiveDateTime,
}

impl BackupTarget {
    /// Publishes a new copy using an exclusive writer. A concurrent claim advances to the next number.
    pub fn publish(self, mut write: impl FnMut(PathBuf) -> Option<Result<(), String>>) -> Option<Result<PathBuf, String>> {
        let names = BackupNames::new(&self.title, "autosaved", self.time);
        let previous = match names.latest(&self.dir) {
            Ok(previous) => previous,
            Err(error) => return Some(Err(format!("{}: {error}", self.dir.display()))),
        };
        let Some(first) = previous.map_or(Some(0), |number| number.checked_add(1)) else {
            return Some(Err("no free autosave name".into()));
        };
        for number in first..=u32::MAX {
            let target = self.dir.join(names.name(number));
            if target.symlink_metadata().is_ok() {
                continue;
            }
            match write(target.clone())? {
                Ok(()) => return Some(Ok(target)),
                Err(_) if target.symlink_metadata().is_ok() => continue,
                Err(error) => return Some(Err(error)),
            }
        }
        Some(Err("no free autosave name".into()))
    }
}

/// Where the backup named for local time `t` goes, its folder made.
pub fn place(ses: &crate::session::Session, t: NaiveDateTime) -> Result<Place, String> {
    let dir = snapshot_folder(ses).ok_or_else(|| "no user folder".to_string())?;
    let name = project_name(ses.path.as_deref());
    if let Some(last) = &ses.backup.last
        && last.source == ses.path && last.target.parent() == Some(dir.as_path()) && last.target.is_file()
        && last.target.file_name().and_then(|n| autosaved_at(n.to_str()?, &name))
            == autosaved_at(&file_name(&name, "autosaved", t), &name)
    {
        return Ok(Place::Done(last.target.clone()));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(Place::Write(BackupTarget { dir, title: name, time: t }, (ses.project.clone(), ses.tempo())))
}

/// The current project's backup namespace. Unsaved sessions use their own namespace.
pub fn snapshot_folder(ses: &crate::session::Session) -> Option<PathBuf> {
    let dir = crate::data_folder::backup_folder(ses, ses.path.as_deref())?;
    Some(if let Some(path) = ses.path.as_deref() {
        project_folder(&dir, path)
    } else {
        dir.join(format!("untitled-{}", ses.backup.recovery.id))
    })
}

/// A backup of `snap` was written to `target`: it is the last one, and the oldest autosaves beyond Maximum go.
pub fn wrote(ses: &mut crate::session::Session, target: &Path, snap: (Project, f64)) -> std::io::Result<()> {
    ses.backup.last = Some(LastBackup {
        source: ses.path.clone(), target: target.to_path_buf(), project: snap.0, tempo: snap.1,
        plugin_edit_revision: ses.plugin_edit_revision,
    });
    let recovery = ses.backup.recovery.write(ses.path.as_deref(), target);
    if recovery.is_ok() && let Some(dir) = target.parent() {
        prune(dir, &project_name(ses.path.as_deref()), usize::from(ses.settings.number(&prefs::BACKUP_MAXIMUM)));
    }
    recovery
}

pub fn recovery_error(error: &std::io::Error) -> String {
    format!("Backup saved, but its startup recovery record could not be kept ({error})")
}

/// The Autosave timer of a session without an interface (`--serve`): as `App::backup_tick`, the copy written by the
/// session (`project_io::copy`). Returns what failed.
pub fn tick_headless(ses: &mut crate::session::Session, now: Instant) -> Option<String> {
    if !due(&ses.settings, &mut ses.backup, now) {
        return None;
    }
    let mut failed = None;
    if ses.loading.is_some() || ses.export.is_some() {
        return None;
    }
    if changed_since(ses, crate::project_io::unsaved(ses, &crate::lemon_state::Looks::none())) {
        match place(ses, chrono::Local::now().naive_local()) {
            Ok(Place::Write(target, snap)) => match target.publish(|path| Some(crate::project_io::copy(ses, &path))) {
                Some(Ok(target)) => {
                    if let Err(e) = wrote(ses, &target, snap) {
                        failed = Some(recovery_error(&e));
                    }
                }
                Some(Err(e)) => failed = Some(format!("Backup failed: {e}")),
                None => return None,
            },
            Ok(Place::Done(_)) => {}
            Err(e) => failed = Some(format!("Backup failed: {e}")),
        }
    }
    rearm(&mut ses.backup, now);
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, m, d).unwrap().and_hms_opt(h, min, 30).unwrap()
    }

    /// A fresh folder for this test's backups (this thread's `folder`).
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("os_backup_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        TEST_DIR.with(|d| *d.borrow_mut() = Some(dir.clone()));
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).map(|r| r.flatten().filter_map(|e| e.file_name().into_string().ok()).collect()).unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn names_follow_fl() {
        assert_eq!(file_name("gs7", "autosaved", at(10, 15, 0, 13)), "gs7 (autosaved on 10-15-2026 at 0h13).lemon");
        assert_eq!(file_name("untitled", "overwritten", at(3, 4, 18, 5)), "untitled (overwritten on 3-4-2026 at 18h05).lemon");
        assert_eq!(project_name(None), "untitled");
        assert_eq!(project_name(Some(Path::new("/music/My song.flp"))), "My song");
        assert_eq!(autosaved_at("gs7 (autosaved on 10-15-2026 at 0h13).lemon", "gs7"), Some((2026, 10, 15, 0, 13)));
        assert_eq!(autosaved_at("gs7 (autosaved on 10-15-2026 at 0h13).flp", "gs7"), Some((2026, 10, 15, 0, 13)), "an older backup");
        for other in ["gs7 (overwritten on 10-15-2026 at 0h13).flp", "gs70 (autosaved on 10-15-2026 at 0h13).flp", "gs7.flp"] {
            assert_eq!(autosaved_at(other, "gs7"), None, "{other}");
        }
        assert_eq!(interval(2), Some(Duration::from_secs(600)), "Occasionally");
        assert_eq!((interval(0), interval(5), interval(6)), (None, Some(Duration::from_secs(60)), None));
    }

    /// The oldest autosaves of the project's name go; other names and "overwritten on" copies stay.
    #[test]
    fn prune_keeps_the_newest() {
        let dir = scratch("prune");
        std::fs::create_dir_all(&dir).unwrap();
        let files = [
            file_name("a", "autosaved", at(9, 30, 23, 59)),
            file_name("a", "autosaved", at(10, 1, 0, 0)),
            file_name("a", "autosaved", at(10, 1, 9, 5)),
            file_name("a", "autosaved", at(10, 1, 10, 0)),
            file_name("a", "overwritten", at(1, 1, 0, 0)),
            file_name("ab", "autosaved", at(1, 1, 0, 0)),
        ];
        for f in &files {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        prune(&dir, "a", 2);
        let mut want = vec![files[2].clone(), files[3].clone(), files[4].clone(), files[5].clone()];
        want.sort();
        assert_eq!(names(&dir), want);
        let _ = std::fs::remove_dir_all(&dir);
    }

}
