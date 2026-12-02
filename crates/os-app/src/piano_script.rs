// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Run local Python scripts against an isolated copy of one channel's Piano Roll notes.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use os_model::Note;
use serde::{Deserialize, Serialize};

use crate::app::{App, State, Win};
use crate::control::command::NoteIn;
use crate::dialog::{self, Kind, Then};
use crate::filedlg::{FileDlg, Mode};
use crate::note_batch::{self, Target};

const SCRIPT_LIMIT: u64 = 1024 * 1024;
const RESULT_LIMIT: u64 = 16 * 1024 * 1024;
const NOTES_LIMIT: usize = 32_768;
const TIMEOUT: Duration = Duration::from_secs(5);

pub struct Pending {
    target: Target,
    original: Vec<WireNote>,
    ppq: u16,
    result: Receiver<Result<Report, String>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, Deserialize)]
struct Report {
    notes: Option<Vec<WireNote>>,
    output: String,
    error: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
struct WireNote {
    #[serde(rename = "_id")]
    id: Option<u32>,
    time: f64,
    length: f64,
    number: u16,
    velocity: f64,
    release: f64,
    pan: f64,
    pitchofs: i16,
    color: u8,
    fcut: f64,
    fres: f64,
    slide: bool,
    muted: bool,
    porta: bool,
    group: u16,
    repeats: u8,
    selected: bool,
}

impl WireNote {
    fn from_note(note: &Note, selected: bool) -> Self {
        Self {
            id: Some(note.id.0), time: f64::from(note.position), length: f64::from(note.length),
            number: note.key, velocity: f64::from(note.velocity) / 128.0, release: f64::from(note.release) / 128.0,
            pan: f64::from(note.pan) / 128.0, pitchofs: i16::from(note.fine_pitch) - 120, color: note.colour(),
            fcut: f64::from(note.mod_x) / 255.0, fres: f64::from(note.mod_y) / 255.0,
            slide: note.slide(), muted: note.muted(), porta: note.porta(), group: note.unk14,
            repeats: note.repeat, selected,
        }
    }

    fn into_note(self, channel: u32, held: Option<&Note>) -> Result<NoteIn, String> {
        let old = held.map(|n| Self::from_note(n, false));
        let level = |name: &str, value: f64, before: Option<f64>, units: f64| {
            if before == Some(value) {
                return Ok(None);
            }
            if !(0.0..=1.0).contains(&value) {
                return Err(format!("{name} must be between 0 and 1"));
            }
            Ok(Some((value * units).round() as u8))
        };
        let checked = |name: &str, value: u8, before: Option<u8>, maximum| {
            if before == Some(value) {
                return Ok(None);
            }
            if value > maximum {
                return Err(format!("{name} must be at most {maximum}"));
            }
            Ok(Some(value))
        };
        let tick = |name: &str, value: f64| {
            if !(0.0..=f64::from(u32::MAX)).contains(&value) {
                return Err(format!("{name} must be a nonnegative tick"));
            }
            Ok(value.round() as u32)
        };
        let flags = held.copied().unwrap_or_else(|| Note::step(0, 0));
        let pitchofs = if old.as_ref().is_some_and(|n| n.pitchofs == self.pitchofs) {
            None
        } else if (-120..=120).contains(&self.pitchofs) {
            Some((120 + self.pitchofs) as u8)
        } else {
            return Err("pitchofs must be between -120 and 120".into());
        };
        Ok(NoteIn {
            channel, id: self.id, position: tick("time", self.time)?, length: tick("length", self.length)?, key: self.number,
            velocity: level("velocity", self.velocity, old.as_ref().map(|n| n.velocity), 128.0)?,
            release: level("release", self.release, old.as_ref().map(|n| n.release), 128.0)?,
            pan: level("pan", self.pan, old.as_ref().map(|n| n.pan), 128.0)?,
            mod_x: level("fcut", self.fcut, old.as_ref().map(|n| n.fcut), 255.0)?,
            mod_y: level("fres", self.fres, old.as_ref().map(|n| n.fres), 255.0)?,
            repeat: checked("repeats", self.repeats, old.as_ref().map(|n| n.repeats), Note::MAX_REPEAT)?,
            color: checked("color", self.color, old.as_ref().map(|n| n.color), 15)?,
            fine_pitch: pitchofs, slide: Some(self.slide), muted: Some(self.muted), porta: Some(self.porta),
            raw: Some([flags.flags, u16::from(flags.group), self.group]),
        })
    }
}

pub fn choose(app: &mut App) {
    if app.piano_script.is_some() {
        app.say("A Piano Roll script is still running".into());
        return;
    }
    let Some(target) = note_batch::prepare(app) else { return };
    let dialog = FileDlg::new(Mode::Open, "Run trusted Piano Roll script", "piano-script", Then::PianoScript(target))
        .filter("Python script", &["py", "pyscript"]);
    app.file_dialog(dialog);
}

fn snapshot(s: &State, target: Target) -> Vec<WireNote> {
    let picked: HashSet<_> = s.piano.selection(s.pattern(), Some(target.channel_index)).iter().copied().collect();
    crate::piano::notes(&s.session).iter().enumerate().filter(|(_, note)| note.channel == target.channel_index)
        .map(|(i, note)| WireNote::from_note(note, picked.contains(&i))).collect()
}

pub fn start(app: &mut App, target: Target, path: PathBuf) {
    if app.piano_script.is_some() {
        app.say("A Piano Roll script is still running".into());
        return;
    }
    if Target::current(&mut app.state) != Some(target) {
        app.say("The piano roll's pattern or channel changed".into());
        return;
    }
    let original = snapshot(&app.state, target);
    if original.len() > NOTES_LIMIT {
        app.say(format!("Piano Roll scripts support at most {NOTES_LIMIT} notes in one channel"));
        return;
    }
    let notes = original.clone();
    let ppq = app.state.session.project.ppq;
    let (tx, result) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancelled);
    let worker = std::thread::Builder::new().name("piano-script".into()).spawn(move || {
        let _ = tx.send(run_file(&path, ppq, notes, TIMEOUT, &stop));
    });
    match worker {
        Ok(_) => {
            app.piano_script = Some(Pending { target, original, ppq, result, cancelled });
            app.say("Running Piano Roll script…".into());
        }
        Err(error) => app.say(format!("Could not start Piano Roll script: {error}")),
    }
}

pub fn tick(app: &mut App) {
    if app.modal_open() || app.drag.is_some() {
        return;
    }
    let Some(pending) = &app.piano_script else { return };
    let report = match pending.result.try_recv() {
        Ok(report) => report,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err("The script worker stopped".into()),
    };
    let pending = app.piano_script.take().expect("checked");
    let (result, output) = match report {
        Err(error) => (Err(error), String::new()),
        Ok(report) => {
            let result = match (report.notes, report.error) {
                (_, Some(error)) => Err(error),
                (Some(notes), None) => apply(&mut app.state, &pending, notes),
                (None, None) => Err("Python returned no notes".into()),
            };
            (result, report.output)
        }
    };
    let (kind, title, text) = match result {
        Ok(()) => (Kind::Info, "Piano Roll script output", "Piano Roll script applied".to_owned()),
        Err(error) => (Kind::Warning, "Piano Roll script failed", error),
    };
    if output.trim().is_empty() && kind == Kind::Info {
        app.say(text);
    } else {
        let content = if output.trim().is_empty() { text } else { format!("{text}\n\n{output}") };
        app.tell(kind, title, dialog::spans(&[&message_excerpt(&content)]));
    }
}

fn message_excerpt(content: &str) -> String {
    let mut lines = content.lines();
    let mut truncated = false;
    let excerpt = lines.by_ref().take(12).map(|line| {
        let mut chars = line.chars();
        let line = chars.by_ref().take(112).collect::<String>();
        truncated |= chars.next().is_some();
        line
    }).collect::<Vec<_>>().join("\n");
    if truncated || lines.next().is_some() { format!("{excerpt}\n[Output truncated]") } else { excerpt }
}

fn apply(s: &mut State, pending: &Pending, notes: Vec<WireNote>) -> Result<(), String> {
    let target = pending.target;
    if Target::current(s) != Some(target) || s.session.project.ppq != pending.ppq
        || snapshot(s, target) != pending.original || [Win::PianoDlg, Win::Strum, Win::Arp].iter().any(|&win| s.shown(win))
    {
        return Err("The piano roll changed while the script was running".into());
    }
    if notes.len() > NOTES_LIMIT {
        return Err(format!("A script may return at most {NOTES_LIMIT} notes"));
    }
    if notes == pending.original {
        return Ok(());
    }

    let selected: Vec<_> = notes.iter().map(|n| n.selected).collect();
    let held: HashMap<_, _> = crate::piano::notes(&s.session).iter().filter(|n| n.channel == target.channel_index)
        .map(|n| (n.id.0, *n)).collect();
    let mut used = HashSet::new();
    let command = notes.into_iter().enumerate().map(|(i, note)| {
        let old = note.id.map(|id| held.get(&id).filter(|_| used.insert(id)).ok_or("unknown or repeated note ID")).transpose();
        let parsed = old.map_err(str::to_owned).and_then(|old| note.into_note(target.channel, old));
        parsed.map_err(|error| format!("Note {}: {error}", i + 1))
    }).collect::<Result<Vec<_>, _>>()?;
    let ids = note_batch::replace(s, target, command)?;
    let chosen: HashSet<_> = ids.into_iter().zip(selected).filter_map(|(id, selected)| selected.then_some(id)).collect();
    let indices = crate::piano::notes(&s.session).iter().enumerate()
        .filter_map(|(i, note)| chosen.contains(&note.id.0).then_some(i)).collect();
    s.piano.select(s.pattern(), target.channel_index, indices);
    Ok(())
}

fn run_file(path: &Path, ppq: u16, notes: Vec<WireNote>, timeout: Duration, cancelled: &AtomicBool) -> Result<Report, String> {
    if !std::fs::metadata(path).map_err(|e| e.to_string())?.is_file() {
        return Err("Choose a regular script file".into());
    }
    let source = read_limited(File::open(path).map_err(|e| e.to_string())?, SCRIPT_LIMIT, "Script file")?;
    let source = String::from_utf8(source).map_err(|_| "Save the Python script as UTF-8")?;
    let input = serde_json::to_vec(&serde_json::json!({
        "source": source.trim_start_matches('\u{feff}'),
        "filename": path.to_string_lossy(),
        "ppq": ppq,
        "notes": notes,
    })).map_err(|e| e.to_string())?;
    let mut child = python()?;
    let mut stdin = child.stdin.take().expect("piped");
    let _ = std::thread::spawn(move || stdin.write_all(&input));
    let stdout = read_pipe(child.stdout.take().expect("piped"), RESULT_LIMIT, "Script result");
    let stderr = read_pipe(child.stderr.take().expect("piped"), 4096, "Python diagnostics");
    let deadline = Instant::now() + timeout;
    let expired = || "Piano Roll script timed out".to_owned();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline && !cancelled.load(Ordering::Relaxed) => std::thread::sleep(Duration::from_millis(10)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result.err().map_or_else(expired, |e| e.to_string()));
            }
        }
    };
    let receive = |rx: Receiver<Result<Vec<u8>, String>>| {
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|_| expired())?
    };
    let stderr = receive(stderr)?;
    let stdout = receive(stdout)?;
    if !status.success() {
        let diagnostic = String::from_utf8_lossy(&stderr);
        return Err(if diagnostic.is_empty() { format!("Python stopped with {status}") } else { diagnostic.into_owned() });
    }
    serde_json::from_slice(&stdout).map_err(|e| format!("Invalid script result: {e}"))
}

fn read_pipe(pipe: impl Read + Send + 'static, limit: u64, what: &'static str) -> Receiver<Result<Vec<u8>, String>> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::spawn(move || {
        let _ = tx.send(read_limited(pipe, limit, what));
    });
    rx
}

fn read_limited(reader: impl Read, limit: u64, what: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    reader.take(limit + 1).read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.len() as u64 > limit {
        return Err(format!("{what} exceeded its size limit"));
    }
    Ok(out)
}

fn python() -> Result<Child, String> {
    let name = if cfg!(windows) { "python.exe" } else { "python3" };
    let mut cmd = Command::new(name);
    cmd.args(["-I", "-S", "-c", include_str!("piano_script.py")])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("Install Python 3 and make {name} available on PATH to run Piano Roll scripts")
        } else {
            format!("Could not start Python 3: {error}")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::piano_tools::{self, NCmd};

    struct Script(PathBuf);

    impl Script {
        fn new(source: &str) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("lemon-piano-test-{}-{nanos}.pyscript", std::process::id()));
            std::fs::write(&path, source).unwrap();
            Self(path)
        }

        fn choose(&self, app: &mut App) {
            dialog::fake::answer(Some(self.0.clone()));
            piano_tools::run(app, NCmd::RunScript);
            assert!(app.piano_script.is_some());
        }
    }

    impl Drop for Script {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn have_python() -> bool {
        let Ok(mut process) = python() else {
            eprintln!("Python 3 is required to run the script integration assertions");
            return false;
        };
        let _ = process.kill();
        let _ = process.wait();
        true
    }

    fn finish(app: &mut App) {
        let deadline = Instant::now() + TIMEOUT + Duration::from_secs(2);
        while app.piano_script.is_some() && Instant::now() < deadline {
            tick(app);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.piano_script.is_none(), "script worker finishes");
    }

    fn rows(app: &App) -> Vec<(Note, u32)> {
        crate::piano::notes(&app.state.session).iter().map(|note| (*note, note.id.0)).collect()
    }

    #[test]
    fn piano_script_tool_captures_output_and_applies_one_undo_step() {
        if !have_python() { return; }
        let mut app = App::new(None);
        let ch = crate::piano::channel(&app.state).unwrap();
        let other = app.state.session.project.channels.iter().find(|c| c.index != ch).unwrap().index;
        let mut note = Note { length: 48, key: 61, unk14: 9, ..Note::step(ch, 12) };
        note.set_colour(2);
        let untouched = Note { key: 46, length: 24, ..Note::step(other, 3) };
        crate::piano::pattern_mut(&mut app.state.session).notes = vec![untouched, note];
        app.mark_saved();
        app.state.piano.select(app.state.pattern(), ch, vec![1]);
        let before = rows(&app);
        let history = app.state.session.history.done;
        let script = Script::new(r#"
from flpianoroll import Note, score
def apply(form):
    assert form is None and score.noteCount == 1 and score.PPQ == 96
    note = score.getNote(0)
    assert note.selected and note.group == 9
    note.time += score.PPQ / 4
    note.release = 0.75
    note.pan = 0.25
    note.fcut = 0.2
    note.slide = True
    copied = note.clone()
    copied.time = 96
    copied.color = 6
    copied.selected = False
    score.addNote(copied)
    print("Moved and copied our note ♫")
"#);
        script.choose(&mut app);
        assert_eq!(rows(&app), before, "queued script uses a detached score");
        finish(&mut app);
        let (title, text) = app.top_message().unwrap();
        assert_eq!(title, "Piano Roll script output");
        assert!(text.contains("Moved and copied our note ♫"));
        let after = rows(&app);
        assert_eq!(after.len(), 3);
        assert_eq!(after[0], before[0]);
        assert_eq!(after[1].1, before[1].1);
        assert_ne!(after[2].1, before[1].1);
        assert_ne!(after[2].1, 0);
        let changed = after[1].0;
        assert_eq!((changed.position, changed.length, changed.release, changed.pan, changed.mod_x, changed.unk14), (36, 48, 96, 32, 51, 9));
        assert!(changed.slide());
        assert_eq!((after[2].0.position, after[2].0.colour()), (96, 6));
        assert_eq!(app.state.piano.selection(app.state.pattern(), Some(ch)), [1]);
        assert_eq!(app.state.session.history.done, history + 1);
        app.state.dialogs.clear();
        app.undo_key(false);
        assert_eq!(rows(&app), before);
    }

    #[test]
    fn piano_script_preserves_notes_on_errors_or_a_stale_score() {
        if !have_python() { return; }
        let mut app = App::new(None);
        let ch = crate::piano::channel(&app.state).unwrap();
        crate::piano::pattern_mut(&mut app.state.session).notes = vec![Note::step(ch, 10)];
        app.mark_saved();
        let before = rows(&app);
        let history = app.state.session.history.done;
        for (source, expected) in [
            ("from flpianoroll import score\nscore.getNote(0).time = 80\nprint('before failure')\nraise RuntimeError('script failed explicitly')", "script failed explicitly"),
            ("from flpianoroll import score\nscore.getNote(0).time = -1", "time must be a nonnegative tick"),
        ] {
            let script = Script::new(source);
            script.choose(&mut app);
            finish(&mut app);
            let (title, text) = app.top_message().unwrap();
            assert_eq!(title, "Piano Roll script failed");
            assert!(text.contains(expected), "{text}");
            if source.contains("before failure") {
                assert!(text.contains("before failure"), "{text}");
            }
            assert_eq!(rows(&app), before);
            assert_eq!(app.state.session.history.done, history);
            assert!(!app.unsaved());
            app.state.dialogs.clear();
        }

        let script = Script::new("from flpianoroll import score\nscore.getNote(0).time = 100");
        script.choose(&mut app);
        crate::piano::pattern_mut(&mut app.state.session).notes[0].position = 33;
        let changed = rows(&app);
        finish(&mut app);
        assert_eq!(rows(&app), changed);
        assert!(app.top_message().unwrap().1.contains("changed while the script was running"));
    }

    #[test]
    fn piano_script_limits_runtime_and_captured_output() {
        if !have_python() { return; }
        let cancel = AtomicBool::new(false);
        let looping = Script::new("while True:\n    pass");
        let error = run_file(&looping.0, 96, Vec::new(), Duration::from_millis(100), &cancel).unwrap_err();
        assert_eq!(error, "Piano Roll script timed out");
        let noisy = Script::new("print('x' * 100000)");
        let report = run_file(&noisy.0, 96, Vec::new(), TIMEOUT, &cancel).unwrap();
        assert!(report.notes.unwrap().is_empty());
        assert!(report.output.ends_with("[Output truncated]"));
        assert!(report.output.len() < 2200);
        assert_eq!(message_excerpt(&report.output).lines().next().unwrap().len(), 112);
    }
}
