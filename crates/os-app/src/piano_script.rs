// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Run local Python scripts against a detached copy of the pattern markers and one channel's notes.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use os_model::{Note, TimeMarker};
use serde::{Deserialize, Serialize};

use crate::app::{App, State, Win};
use crate::control::command::{Command as ScoreCommand, NoteIn, Region};
use crate::dialog::{self, Kind, Then};
use crate::filedlg::{FileDlg, Mode};
use crate::note_batch::{self, Target};

mod marker;

const SCRIPT_LIMIT: u64 = 1024 * 1024;
const RESULT_LIMIT: u64 = 16 * 1024 * 1024;
const NOTES_LIMIT: usize = 32_768;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Eq, PartialEq)]
enum Operation { Inspect, Preview, Apply }

struct Context {
    target: Target,
    original: WireScore,
    markers: Vec<TimeMarker>,
    timebase: (u16, u16, u16),
    path: PathBuf,
}

pub struct Pending {
    context: Arc<Context>,
    operation: Operation,
    result: Receiver<Result<(Report, Arc<str>), String>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, Deserialize)]
struct Report {
    score: Option<WireScore>,
    dialog: Option<Parameters>,
    output: String,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Parameters {
    pub title: String,
    pub description: String,
    pub fields: Vec<Field>,
}

#[derive(Debug, Deserialize)]
pub struct Field {
    pub name: String,
    #[serde(flatten)]
    pub control: Parameter,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Parameter {
    Scalar { value: f64, minimum: f64, maximum: f64, integer: bool },
    Check { value: bool },
    Choice { value: usize, choices: Vec<String> },
}

impl Parameter {
    fn value(&self) -> serde_json::Value {
        match self {
            Self::Scalar { value, integer, .. } if *integer => serde_json::json!(*value as i64),
            Self::Scalar { value, .. } => serde_json::json!(value),
            Self::Check { value } => serde_json::json!(value),
            Self::Choice { value, .. } => serde_json::json!(value),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Self::Scalar { value, integer, .. } => if *integer { format!("{value:.0}") } else { format!("{value:.4}").trim_end_matches('0').trim_end_matches('.').to_owned() },
            Self::Check { value } => if *value { "On" } else { "Off" }.into(),
            Self::Choice { value, choices } => choices.get(*value).cloned().unwrap_or_default(),
        }
    }
}

pub struct Form {
    pub parameters: Parameters,
    pub busy: bool,
    pub status: String,
    context: Arc<Context>,
    program: Arc<str>,
    draft: Option<(WireScore, String)>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
struct WireScore {
    notes: Vec<WireNote>,
    markers: Vec<marker::Marker>,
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

fn markers(s: &State) -> &[TimeMarker] {
    s.session.project.pattern(s.pattern()).map_or(&[], |p| &p.markers)
}

fn timebase(s: &State) -> (u16, u16, u16) {
    let (tsnum, tsden) = s.session.project.signature().unwrap_or((4, 4));
    (s.session.project.ppq, tsnum, tsden)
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
    let notes = snapshot(&app.state, target);
    if notes.len() > NOTES_LIMIT {
        app.say(format!("Piano Roll scripts support at most {NOTES_LIMIT} notes in one channel"));
        return;
    }
    let markers = markers(&app.state).to_vec();
    if markers.len() > marker::LIMIT {
        app.say(format!("Piano Roll scripts support at most {} markers in a pattern", marker::LIMIT));
        return;
    }
    let original = WireScore { notes, markers: marker::Marker::snapshot(&markers) };
    let context = Arc::new(Context { target, original, markers, timebase: timebase(&app.state), path });
    launch(app, context, None, Operation::Inspect);
}

fn launch(app: &mut App, context: Arc<Context>, supplied: Option<(Arc<str>, serde_json::Value)>, operation: Operation) {
    let (tx, result) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancelled);
    let input = Arc::clone(&context);
    let worker = std::thread::Builder::new().name("piano-script".into()).spawn(move || {
        let data = (|| {
            let (program, values) = match supplied {
                Some((program, values)) => (program, Some(values)),
                None => (load(&input.path)?, None),
            };
            let report = run_source(&input.path, &program, input.timebase, &input.original, values, TIMEOUT, &stop)?;
            Ok((report, program))
        })();
        let _ = tx.send(data);
    });
    match worker {
        Ok(_) => {
            app.piano_script = Some(Pending { context, operation, result, cancelled });
            if let Some(form) = &mut app.state.piano_dlg.script {
                form.busy = true;
                form.status = "Running script…".into();
                app.invalidate();
            } else {
                app.say("Running Piano Roll script…".into());
            }
        }
        Err(error) => app.say(format!("Could not start Piano Roll script: {error}")),
    }
}

pub(crate) fn request(app: &mut App, apply: bool) {
    if app.piano_script.is_some() {
        return;
    }
    let Some(form) = app.state.piano_dlg.script.as_mut() else { return };
    let (context, program) = (Arc::clone(&form.context), Arc::clone(&form.program));
    let values = form.parameters.fields.iter().map(|f| (f.name.clone(), f.control.value())).collect::<serde_json::Map<_, _>>();
    let ready = form.draft.take();
    if !crate::piano_dlg::restore_script(&mut app.state) || !unchanged(&mut app.state, &context) {
        finish_form(app, Err("The piano roll changed while the script dialog was open".into()), "");
        return;
    }
    if apply {
        if let Some((score, output)) = ready {
            let result = commit(&mut app.state, &context, score);
            finish_form(app, result, &output);
            return;
        }
    }
    launch(app, context, Some((program, serde_json::Value::Object(values))), if apply { Operation::Apply } else { Operation::Preview });
}

fn changed(s: &mut State) -> bool {
    let Some(form) = &s.piano_dlg.script else { return false };
    if form.busy || !crate::piano_dlg::restore_script(s) {
        return false;
    }
    let form = s.piano_dlg.script.as_mut().expect("still open");
    form.draft = None;
    form.status.clear();
    true
}

pub(crate) fn adjust(s: &mut State, field: u8, increase: bool) {
    if !changed(s) { return; }
    let Some(field) = s.piano_dlg.script.as_mut().and_then(|f| f.parameters.fields.get_mut(usize::from(field))) else { return };
    match &mut field.control {
        Parameter::Check { value } => *value = !*value,
        Parameter::Choice { value, choices } if !choices.is_empty() => {
            let step = if increase { 1 } else { choices.len() - 1 };
            *value = (*value + step) % choices.len();
        }
        Parameter::Choice { .. } => {}
        Parameter::Scalar { value, minimum, maximum, integer } => {
            let step = if *integer { 1.0 } else { ((*maximum - *minimum) / 100.0).min(1.0) };
            *value = (*value + if increase { step } else { -step }).clamp(*minimum, *maximum);
        }
    }
}

pub(crate) fn number(s: &State, field: u8) -> String {
    s.piano_dlg.script.as_ref().and_then(|f| f.parameters.fields.get(usize::from(field))).map(|f| f.control.text()).unwrap_or_default()
}

pub(crate) fn edit_number(s: &mut State, field: u8, text: &str) -> String {
    let Ok(value) = text.trim().parse::<f64>() else { return "Enter a numeric value".into() };
    if !value.is_finite() || !changed(s) { return "The parameter did not change".into(); }
    if let Some(Field { control: Parameter::Scalar { value: old, minimum, maximum, integer }, .. }) =
        s.piano_dlg.script.as_mut().and_then(|f| f.parameters.fields.get_mut(usize::from(field)))
    {
        *old = (if *integer { value.round() } else { value }).clamp(*minimum, *maximum);
    }
    "Script parameter updated".into()
}

pub fn tick(app: &mut App) {
    let Some(pending) = &app.piano_script else { return };
    if pending.operation != Operation::Inspect && !app.state.piano_dlg.script.as_ref().is_some_and(|form| Arc::ptr_eq(&form.context, &pending.context)) {
        app.piano_script = None;
        return;
    }
    if app.modal_open() || app.drag.is_some() {
        return;
    }
    let result = match pending.result.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err("The script worker stopped".into()),
    };
    let pending = app.piano_script.take().expect("checked");
    let context = &pending.context;
    if let Some(form) = &mut app.state.piano_dlg.script { form.busy = false; }
    let (report, program) = match result {
        Ok(result) => result,
        Err(error) => return report_failure(app, error, ""),
    };
    if let Some(error) = report.error {
        return report_failure(app, error, &report.output);
    }
    if !unchanged(&mut app.state, context) {
        return finish_form(app, Err("The piano roll changed while the script was running".into()), &report.output);
    }
    if pending.operation == Operation::Inspect && [Win::PianoDlg, Win::Arp, Win::Strum].iter().any(|&win| app.state.shown(win)) {
        return report_failure(app, "Another piano roll tool opened while the script was running".into(), &report.output);
    }
    if let Some(parameters) = report.dialog.filter(|_| pending.operation == Operation::Inspect) {
        if !parameters.valid() { return report_failure(app, "Invalid script dialog parameters".into(), &report.output); }
        if !report.output.trim().is_empty() {
            app.append_script_output("Piano Roll script setup", &report.output);
        }
        app.open_piano_tool(crate::piano_dlg::Tool::Script);
        app.state.piano_dlg.script = Some(Form { parameters, busy: false, status: report.output.trim().into(),
            context: Arc::clone(context), program, draft: None });
        app.invalidate();
        return;
    }
    let Some(score) = report.score else { return report_failure(app, "Python returned no score".into(), &report.output) };
    if pending.operation == Operation::Preview {
        let marker_changes = score.markers != context.original.markers;
        let result = preview(&mut app.state, context, &score);
        if let Err(error) = result { return report_failure(app, error, &report.output); }
        if !report.output.trim().is_empty() {
            app.append_script_output("Piano Roll script preview", &report.output);
        }
        let form = app.state.piano_dlg.script.as_mut().expect("checked");
        form.status = if report.output.trim().is_empty() { "Preview ready".into() } else { report.output.trim().into() };
        if marker_changes {
            form.status.push_str("\nMarker changes will appear on Apply");
        }
        form.draft = Some((score, report.output));
        app.invalidate();
    } else {
        let result = commit(&mut app.state, context, score);
        finish_form(app, result, &report.output);
    }
}

impl Parameters {
    fn valid(&self) -> bool {
        self.fields.len() <= 8 && self.fields.iter().all(|field| match &field.control {
            Parameter::Scalar { value, minimum, maximum, .. } => *minimum <= *value && *value <= *maximum,
            Parameter::Choice { value, choices } => *value < choices.len() && choices.len() <= 64,
            Parameter::Check { .. } => true,
        })
    }
}

fn report_failure(app: &mut App, error: String, output: &str) {
    if let Some(form) = &mut app.state.piano_dlg.script {
        form.status = "Script failed".into();
    }
    report(app, Err(error), output);
}

fn finish_form(app: &mut App, result: Result<(), String>, output: &str) {
    if app.state.piano_dlg.script.take().is_some() {
        app.state.hide(Win::PianoDlg);
        app.invalidate();
    }
    report(app, result, output);
}

fn report(app: &mut App, result: Result<(), String>, output: &str) {
    let (kind, title, text) = match result {
        Ok(()) => (Kind::Info, "Piano Roll script output", "Piano Roll script applied".to_owned()),
        Err(error) => (Kind::Warning, "Piano Roll script failed", error),
    };
    if output.trim().is_empty() && kind == Kind::Info {
        app.say(text);
    } else {
        let content = if output.trim().is_empty() { text } else { format!("{text}\n\n{output}") };
        app.append_script_output(title, &content);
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

fn unchanged(s: &mut State, context: &Context) -> bool {
    Target::current(s) == Some(context.target) && timebase(s) == context.timebase
        && snapshot(s, context.target) == context.original.notes && markers(s) == context.markers
}

fn command(s: &State, target: Target, notes: Vec<WireNote>) -> Result<(Vec<NoteIn>, Vec<bool>), String> {
    if notes.len() > NOTES_LIMIT {
        return Err(format!("A script may return at most {NOTES_LIMIT} notes"));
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
    Ok((command, selected))
}

fn commit(s: &mut State, context: &Context, score: WireScore) -> Result<(), String> {
    if score == context.original { return Ok(()); }
    let marks = marker::Marker::validate(score.markers, &context.markers)?;
    let notes_changed = score.notes != context.original.notes;
    let target = context.target;
    if marks == context.markers {
        if notes_changed {
            let (notes, selected) = command(s, target, score.notes)?;
            let ids = note_batch::replace(s, target, notes, "Run piano roll script")?;
            select(s, target, ids, selected);
        }
        return Ok(());
    }

    let notes = notes_changed.then(|| command(s, target, score.notes)).transpose()?;
    crate::control_ui::edit(s, "Run piano roll script", Region::Project, |s| {
        let number = s.pattern();
        let old_len = s.session.project.pattern_length(number);
        let (pattern, creation_undo) = if let Some(id) = target.pattern_id() {
            (id, Vec::new())
        } else {
            let add = ScoreCommand::AddPattern { name: None, color: None, number: Some(number) };
            let (results, undo) = crate::control_ui::run(s, vec![add])?;
            (results[0]["pattern"].as_u64().expect("AddPattern returns its ID") as u32, undo)
        };
        if let Some((notes, selected)) = notes {
            let set = ScoreCommand::SetNotes { pattern, channel: Some(target.channel), notes };
            match crate::control_ui::run(s, vec![set]) {
                Ok((results, _)) => {
                    let ids = serde_json::from_value(results[0]["notes"].clone()).expect("SetNotes returns note IDs");
                    select(s, target, ids, selected);
                }
                Err(error) => {
                    if !creation_undo.is_empty() {
                        crate::control_ui::run(s, creation_undo)?;
                    }
                    return Err(error);
                }
            }
        }
        crate::piano::pattern_mut(&mut s.session).markers = marks;
        crate::edit::playlist::refit_pattern_clips(&mut s.session, number, old_len);
        Ok(())
    })
}

fn preview(s: &mut State, context: &Context, score: &WireScore) -> Result<(), String> {
    marker::Marker::validate(score.markers.clone(), &context.markers)?;
    if score.notes == context.original.notes { return Ok(()); }
    let target = context.target;
    let Some(pattern) = target.pattern_id() else { return Err("Apply to create this pattern before previewing it".into()) };
    let (notes, selected) = command(s, target, score.notes.clone())?;
    crate::piano_dlg::script_preview(s, |s| {
        let command = ScoreCommand::SetNotes { pattern, channel: Some(target.channel), notes };
        let (results, _) = crate::control_ui::run(s, vec![command])?;
        let ids = serde_json::from_value(results[0]["notes"].clone()).expect("SetNotes returns note IDs");
        select(s, target, ids, selected);
        Ok(())
    })
}

fn select(s: &mut State, target: Target, ids: Vec<u32>, selected: Vec<bool>) {
    let chosen: HashSet<_> = ids.into_iter().zip(selected).filter_map(|(id, selected)| selected.then_some(id)).collect();
    let indices = crate::piano::notes(&s.session).iter().enumerate()
        .filter_map(|(i, note)| chosen.contains(&note.id.0).then_some(i)).collect();
    s.piano.select(s.pattern(), target.channel_index, indices);
}

fn load(path: &Path) -> Result<Arc<str>, String> {
    if !std::fs::metadata(path).map_err(|e| e.to_string())?.is_file() {
        return Err("Choose a regular script file".into());
    }
    let source = read_limited(File::open(path).map_err(|e| e.to_string())?, SCRIPT_LIMIT, "Script file")?;
    let source = String::from_utf8(source).map_err(|_| "Save the Python script as UTF-8")?;
    Ok(Arc::from(source.trim_start_matches('\u{feff}')))
}

#[cfg(test)]
fn run_file(path: &Path, ppq: u16, notes: Vec<WireNote>, timeout: Duration, cancelled: &AtomicBool) -> Result<Report, String> {
    run_source(path, &load(path)?, (ppq, 4, 4), &WireScore { notes, markers: Vec::new() }, None, timeout, cancelled)
}

fn run_source(path: &Path, source: &str, (ppq, tsnum, tsden): (u16, u16, u16), score: &WireScore, values: Option<serde_json::Value>, timeout: Duration, cancelled: &AtomicBool) -> Result<Report, String> {
    let input = serde_json::to_vec(&serde_json::json!({
        "source": source,
        "filename": path.to_string_lossy(),
        "ppq": ppq,
        "tsnum": tsnum,
        "tsden": tsden,
        "score": score,
        "values": values,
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
    fn script_output_window_keeps_diagnostics_beyond_the_dialog_excerpt() {
        use crate::app::Action;
        use crate::views::{menus, script_output};
        if !have_python() { return; }
        let mut app = App::new(None);
        let ch = crate::piano::channel(&app.state).unwrap();
        crate::piano::pattern_mut(&mut app.state.session).notes = vec![Note::step(ch, 0)];
        let script = Script::new(r#"
def apply(form):
    for number in range(50):
        print(f"Output line {number:02} ♫")
"#);
        script.choose(&mut app);
        finish(&mut app);
        let (_, excerpt) = app.top_message().unwrap();
        assert!(excerpt.contains("[Output truncated]") && !excerpt.contains("Output line 49"));
        app.state.dialogs.clear();
        let mut canvas = os_ui::Canvas::new(1280, 720, 1.0).unwrap();
        let open_output = |app: &mut App, canvas: &mut os_ui::Canvas| {
            app.act(Action::Menu(menus::VIEW));
            app.paint(canvas, None);
            let hit = app.hits.iter().rev().find(|h| h.action == Action::ToggleWin(Win::ScriptOutput)).unwrap().rect;
            app.mouse_move(hit.cx(), hit.cy());
            app.mouse_down();
            app.mouse_up();
        };
        open_output(&mut app, &mut canvas);
        assert!(app.state.shown(Win::ScriptOutput));
        let visible = script_output::rows(&app.state);
        let newest = "Output line 49 ♫";
        assert_eq!(app.state.script_output.page(visible).last(), Some(newest));

        app.paint(&mut canvas, None);
        let hit = app.hits.iter().rev().find(|h| h.action == Action::ScriptOutputText).unwrap().rect;
        app.mouse_move(hit.cx(), hit.cy());
        app.wheel(0.0, 32.0, false, false);
        assert!(app.state.script_output.page(visible).any(|line| line == "Output line 00 ♫"));
        for action in [Action::ScriptOutputLatest, Action::CloseWin(Win::ScriptOutput)] {
            app.paint(&mut canvas, None);
            let hit = app.hits.iter().rev().find(|h| h.action == action).unwrap().rect;
            app.mouse_move(hit.cx(), hit.cy());
            app.mouse_down();
            app.mouse_up();
        }
        assert!(!app.state.shown(Win::ScriptOutput));
        open_output(&mut app, &mut canvas);
        assert_eq!(app.state.script_output.page(visible).last(), Some(newest));
        let saved = script.0.with_extension("txt");
        dialog::fake::answer(Some(saved.clone()));
        app.act(Action::ScriptOutputSave);
        let text = std::fs::read_to_string(&saved).unwrap();
        assert!(text.contains("Output line 00 ♫") && text.contains(newest));
        std::fs::remove_file(saved).unwrap();
        app.paint(&mut canvas, None);
        let clear = app.hits.iter().rev().find(|h| h.action == Action::ScriptOutputClear).unwrap().rect;
        app.mouse_move(clear.cx(), clear.cy());
        app.mouse_down();
        app.mouse_up();
        assert!(app.state.script_output.is_empty());

        let failure = Script::new("def apply(form):\n    raise ValueError('Captured failure')\n");
        failure.choose(&mut app);
        finish(&mut app);
        assert!(app.state.script_output.page(visible).any(|line| line.contains("Captured failure")));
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
    fn script_markers_commit_atomically_with_notes_and_refit_native_clips() {
        use os_model::{Clip, ClipSource};
        if !have_python() { return; }
        let mut app = App::new(None);
        let ch = crate::piano::channel(&app.state).unwrap();
        let number = app.state.pattern();
        let guide = TimeMarker::key(48, 3, 1);
        let initial = vec![TimeMarker::new(24, "Intro"), guide.clone()];
        let pattern = crate::piano::pattern_mut(&mut app.state.session);
        pattern.notes = vec![Note { length: 48, ..Note::step(ch, 216) }];
        pattern.markers = initial.clone();
        let natural = Clip::new(500, 384, 0, ClipSource::Pattern(number));
        let trimmed = Clip { window: Some((24.0, 120.0)), ..Clip::new(1000, 96, 0, natural.source) };
        crate::edit::playlist::arr_mut(&mut app.state.session).clips = vec![natural, trimmed];
        crate::control_ui::settle_ids(&mut app.state);
        app.mark_saved();
        let history = app.state.session.history.done;
        let before = rows(&app);
        let script = Script::new(r#"
from flpianoroll import Marker, score

def apply(form):
    assert (score.PPQ, score.tsnum, score.tsden) == (96, 4, 4)
    assert score.markerCount == 2 and score.getMarker(1).mode == 12
    assert score.getMarker(1).scale_root == 3
    score.getMarker(0).selected = True
    score.clearMarkers()
    assert score.markerCount == 1
    part = Marker()
    part.name = "Seven"
    part.time = 96
    part.mode = 8
    part.tsnum = 7
    part.tsden = 8
    score.addMarker(part)
    score.getNote(0).time = 288
"#);
        script.choose(&mut app);
        finish(&mut app);
        assert!(app.top_message().is_none(), "{:?}", app.top_message());
        let committed = markers(&app.state).to_vec();
        assert_eq!(committed[0], guide);
        assert_eq!((committed[1].position, committed[1].name.as_str(), committed[1].kind, committed[1].numerator, committed[1].denominator),
            (96, "Seven", TimeMarker::SIGNATURE, 7, 8));
        assert_eq!((rows(&app)[0].0.position, rows(&app)[0].1), (288, before[0].1));
        let check_clips = |app: &App, first| {
            let clips = &app.state.session.project.arrangements[0].clips;
            assert_eq!(clips[0].length, first);
            assert_eq!((clips[1].length, clips[1].window), (trimmed.length, trimmed.window));
        };
        check_clips(&app, 432);
        assert_eq!(app.state.session.history.done, history + 1);
        let path = script.0.with_extension("lemon");
        assert!(app.save_to_result(path.clone()));
        let mut opened = App::new(None);
        crate::project_io::open_headless(&mut opened.state.session, &path).unwrap();
        let _ = std::fs::remove_file(path);
        assert_eq!(markers(&opened.state), committed);
        assert_eq!(rows(&opened)[0].0.position, 288);
        check_clips(&opened, 432);
        app.undo_key(false);
        assert_eq!(markers(&app.state), initial);
        assert_eq!(rows(&app), before);
        check_clips(&app, 384);
    }

    #[test]
    fn invalid_or_stale_marker_changes_leave_the_score_and_undo_intact() {
        if !have_python() { return; }
        let mut app = App::new(None);
        let ch = crate::piano::channel(&app.state).unwrap();
        let initial = vec![TimeMarker::new(24, "Start")];
        let pattern = crate::piano::pattern_mut(&mut app.state.session);
        pattern.notes = vec![Note::step(ch, 10)];
        pattern.markers = initial.clone();
        crate::control_ui::settle_ids(&mut app.state);
        app.mark_saved();
        let history = app.state.session.history.done;
        let before = rows(&app);
        for (lines, expected) in [
            ("m.mode = 8\nm.tsden = 3", "unsupported time signature"),
            ("score.addMarker(m)\nscore.getMarker(1)._slot = m._slot", "unknown or repeated marker slot"),
            ("m.time = 80\nscore.getNote(0).number = 240", "key 240 is past the last"),
        ] {
            let script = Script::new(&format!("from flpianoroll import score\nm = score.getMarker(0)\nscore.getNote(0).time = 90\n{lines}"));
            script.choose(&mut app);
            finish(&mut app);
            let (title, message) = app.top_message().unwrap();
            assert_eq!(title, "Piano Roll script failed");
            assert!(message.contains(expected), "{message}");
            assert_eq!(markers(&app.state), initial);
            assert_eq!(rows(&app), before);
            assert_eq!(app.state.session.history.done, history);
            assert!(!app.unsaved());
            app.state.dialogs.clear();
        }
        let script = Script::new("from flpianoroll import score\nscore.getMarker(0).time = 100");
        script.choose(&mut app);
        crate::piano::pattern_mut(&mut app.state.session).markers[0].position = 48;
        finish(&mut app);
        assert!(app.top_message().unwrap().1.contains("changed while the script was running"));
        assert_eq!(markers(&app.state)[0].position, 48);
        assert_eq!(rows(&app), before);
        assert_eq!(app.state.session.history.done, history);
    }

    #[test]
    fn piano_script_parameters_preview_cancel_and_apply() {
        use crate::app::Action;
        use crate::keys::{Key, NamedKey};
        use crate::piano_dlg::Act;
        use os_ui::Canvas;
        if !have_python() { return; }
        let mut app = App::new(None);
        let mut canvas = Canvas::new(1920, 1080, 1.0).unwrap();
        app.state.raise(Win::PianoRoll);
        let ch = crate::piano::channel(&app.state).unwrap();
        crate::piano::pattern_mut(&mut app.state.session).notes = vec![Note { length: 48, ..Note::step(ch, 12) }];
        app.mark_saved();
        let base = rows(&app);
        let history = app.state.session.history.done;
        let script = Script::new(r#"
from flpianoroll import Marker, score, ScriptDialog

def createDialog():
    form = ScriptDialog("Move and accent", "Set timing and note details")
    form.addInputKnobInt("Delay", 12, 0, 48)
    form.AddInputKnob("Level", 0.5, 0.0, 1.0)
    form.AddInputCheckbox("Accent", False)
    form.addInputCombo("Color", ["Original", "Green"], "Original")
    return form

def apply(form):
    delay = form.getInputValue("Delay")
    assert type(delay) is int
    if delay == 48:
        raise RuntimeError("A whole step is too far")
    note = score.getNote(0)
    note.time += delay
    note.velocity = form.GetInputValue("Level")
    note.release = 0.75 if form.GetInputValue("Accent") else 0.5
    note.color = 6 if form.getInputValue("Color") == 1 else 0
    marker = Marker()
    marker.time = 96
    marker.name = "Applied marker"
    score.addMarker(marker)
    print("Moved the note")
"#);
        let click = |app: &mut App, canvas: &mut Canvas, action: Action| {
            app.paint(canvas, None);
            let r = app.hits.iter().rev().find(|hit| hit.action == action).expect("visible script control").rect;
            app.mouse_move(r.cx(), r.cy());
            app.mouse_down();
            app.mouse_up();
        };
        let value = |app: &mut App, canvas: &mut Canvas, field, value: &str| {
            click(app, canvas, Action::PianoDlg(Act::ScriptNumber(field)));
            app.key(&Key::Character(value.into()), false, false);
            app.key(&Key::Named(NamedKey::Enter), false, false);
        };
        let configure = |app: &mut App, canvas: &mut Canvas| {
            script.choose(app);
            finish(app);
            assert_eq!(rows(app), base, "discovery leaves the score untouched");
            let form = app.state.piano_dlg.script.as_ref().expect("parameters are shown");
            assert_eq!(form.parameters.title, "Move and accent");
            assert_eq!(form.parameters.fields.len(), 4);
            value(app, canvas, 0, "24");
            value(app, canvas, 1, "0.75");
            click(app, canvas, Action::PianoDlg(Act::ScriptAdjust(2, true)));
            click(app, canvas, Action::PianoDlg(Act::ScriptAdjust(3, true)));
        };
        configure(&mut app, &mut canvas);
        click(&mut app, &mut canvas, Action::PianoDlg(Act::ScriptPreview));
        finish(&mut app);
        let preview = rows(&app);
        assert_eq!(preview[0].1, base[0].1);
        assert_eq!((preview[0].0.position, preview[0].0.velocity, preview[0].0.release, preview[0].0.colour()), (36, 96, 96, 6));
        assert_eq!(app.state.session.history.done, history);
        assert!(!app.unsaved(), "preview saves only committed notes");
        assert!(markers(&app.state).is_empty(), "marker changes wait for Apply");
        let save = script.0.with_extension("lemon");
        assert!(app.save_to_result(save.clone()));
        let mut saved = App::new(None);
        crate::project_io::open_headless(&mut saved.state.session, &save).unwrap();
        let _ = std::fs::remove_file(save);
        assert_eq!(rows(&saved)[0].0.position, 12);
        assert!(markers(&saved.state).is_empty());
        value(&mut app, &mut canvas, 0, "48");
        assert_eq!(rows(&app), base, "changing a parameter drops the old preview");
        click(&mut app, &mut canvas, Action::PianoDlg(Act::ScriptPreview));
        finish(&mut app);
        assert!(app.top_message().unwrap().1.contains("A whole step is too far"));
        assert_eq!(rows(&app), base);
        app.state.dialogs.clear();
        click(&mut app, &mut canvas, Action::CloseWin(Win::PianoDlg));
        assert!(app.state.piano_dlg.script.is_none());

        configure(&mut app, &mut canvas);
        click(&mut app, &mut canvas, Action::PianoDlg(Act::ScriptPreview));
        finish(&mut app);
        assert_eq!(rows(&app), preview);
        click(&mut app, &mut canvas, Action::CloseWin(Win::PianoDlg));
        assert_eq!(rows(&app), base, "Cancel restores the audition");
        assert!(markers(&app.state).is_empty());
        assert_eq!(app.state.session.history.done, history);

        configure(&mut app, &mut canvas);
        click(&mut app, &mut canvas, Action::PianoDlg(Act::ScriptPreview));
        finish(&mut app);
        click(&mut app, &mut canvas, Action::PianoNote(0));
        assert!(app.state.piano_dlg.script.is_none(), "a background note hit closes the audition");
        assert_eq!(rows(&app), base);
        assert_eq!(app.state.session.history.done, history);

        configure(&mut app, &mut canvas);
        click(&mut app, &mut canvas, Action::PianoDlg(Act::ScriptPreview));
        finish(&mut app);
        click(&mut app, &mut canvas, Action::PianoDlg(Act::Accept));
        assert!(app.piano_script.is_none(), "Apply uses the validated preview");
        assert_eq!(markers(&app.state), [TimeMarker::new(96, "Applied marker")]);
        assert_eq!(rows(&app), preview);
        assert_eq!(app.state.session.history.done, history + 1);
        app.state.dialogs.clear();
        app.undo_key(false);
        assert_eq!(rows(&app), base);
        assert!(markers(&app.state).is_empty());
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
        assert!(report.score.unwrap().notes.is_empty());
        assert!(report.output.ends_with("[Output truncated]"));
        assert!(report.output.len() < 2200);
        assert_eq!(message_excerpt(&report.output).lines().next().unwrap().len(), 112);
    }
}
