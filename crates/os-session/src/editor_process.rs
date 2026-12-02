// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Supervision for a separate native plugin editor process. Like the scanner, the child runs the same executable,
//! identifies itself on stdout with one tagged reply, and is timed out if loading never finishes. Closing its stdin
//! requests shutdown and tells the child its parent has gone if Lemon Studio itself exits.

use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::{Duration, Instant};

pub const ARG: &str = "--isolated-plugin-editor";
pub const MIRROR_ARG: &str = "--mirror";
const TAG: &str = "OSEDITOR ";
const PARAMS: &str = "OSEDITPARAMS ";
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const FINAL_REPLY: Duration = Duration::from_millis(100);
const REPLY_LIMIT: u64 = 8192;
const MAX_STATE: usize = 32 * 1024 * 1024;
const BATCH: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Edit {
    Begin(u32),
    Value(u32, f64),
    End(u32),
}

impl From<os_host::ParamEvent> for Edit {
    fn from(event: os_host::ParamEvent) -> Self {
        match event {
            os_host::ParamEvent::Begin(id) => Self::Begin(id),
            os_host::ParamEvent::Value(id, value) => Self::Value(id, value),
            os_host::ParamEvent::End(id) => Self::End(id),
        }
    }
}

impl From<Edit> for os_host::ParamEvent {
    fn from(edit: Edit) -> Self {
        match edit {
            Edit::Begin(id) => Self::Begin(id),
            Edit::Value(id, value) => Self::Value(id, value),
            Edit::End(id) => Self::End(id),
        }
    }
}

pub struct Initial {
    pub rate: u32,
    pub state: Vec<u8>,
}

pub type Values = Vec<(u32, f64)>;

enum Input {
    Lifetime { _pipe: ChildStdin },
    Values(SyncSender<Values>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Opening,
    Open,
    Closed,
    Failed(String),
}

/// One editor window's helper. Owns only the child and its pipes. Poll it from the UI thread, and start a fresh
/// helper for the same descriptor after a failure. The instance used for audio stays with its existing owner.
pub struct EditorProcess {
    child: Child,
    input: Option<Input>,
    startup: Receiver<Result<(), String>>,
    edits: Receiver<Vec<Edit>>,
    edits_done: Arc<AtomicBool>,
    status: Status,
    deadline: Instant,
    exit_reply: Option<Instant>,
    label: String,
    forced_close: bool,
}

impl EditorProcess {
    pub fn spawn(executable: &Path, plugin: &os_host::Descriptor) -> Result<Self, String> {
        Self::spawn_with(executable, plugin, None)
    }

    pub fn spawn_mirrored(executable: &Path, plugin: &os_host::Descriptor, initial: Initial) -> Result<Self, String> {
        if initial.state.len() > MAX_STATE || initial.rate == 0 {
            return Err(format!("The editor cannot transfer {}'s state at this size or sample rate", plugin.name));
        }
        Self::spawn_with(executable, plugin, Some(initial))
    }

    fn spawn_with(executable: &Path, plugin: &os_host::Descriptor, initial: Option<Initial>) -> Result<Self, String> {
        let format = plugin.format.as_str();
        let label = format!("{} ({format}: {}, {})", plugin.name, plugin.id, plugin.path.display());
        let mut cmd = Command::new(executable);
        cmd.arg(ARG).arg(format).arg(&plugin.path).arg(&plugin.id);
        if initial.is_some() {
            cmd.arg(MIRROR_ARG);
        }
        Self::start(&mut cmd, label, OPEN_TIMEOUT, initial)
    }

    fn start(cmd: &mut Command, label: String, timeout: Duration, initial: Option<Initial>) -> Result<Self, String> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()
            .map_err(|e| format!("Could not start the editor for {label}: {e}"))?;
        let pipe = child.stdin.take().expect("piped plugin editor input");
        let output = child.stdout.take().expect("piped plugin editor output");
        let (send, startup) = mpsc::sync_channel(1);
        let (send_edits, edits) = mpsc::sync_channel(16);
        let mirrored = initial.is_some();
        let edits_done = Arc::new(AtomicBool::new(!mirrored));
        let reader_done = Arc::clone(&edits_done);
        if let Err(e) = std::thread::Builder::new().name("plugin-editor-output".into()).spawn(move || {
            let mut output = BufReader::new(output);
            if let Some(reply) = read_record::<Result<(), String>>(&mut output, TAG) {
                let ready = reply.is_ok();
                let _ = send.send(reply);
                if mirrored && ready {
                    while let Some(batch) = read_record(&mut output, PARAMS) {
                        if send_edits.send(batch).is_err() { break; }
                    }
                } else {
                    // A plugin can still log while its editor is open. Keep the pipe from filling up.
                    let _ = io::copy(&mut output, &mut io::sink());
                }
            }
            reader_done.store(true, Ordering::Release);
        }) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Could not monitor the editor for {label}: {e}"));
        }
        let input = if let Some(initial) = initial {
            let (send, values) = mpsc::sync_channel::<Values>(2);
            let start = std::thread::Builder::new().name("plugin-editor-input".into()).spawn(move || {
                let mut pipe = BufWriter::new(pipe);
                let _ = write_initial(&mut pipe, &initial).and_then(|()| {
                    for batch in values {
                        write_batches(&mut pipe, &batch)?;
                    }
                    Ok(())
                });
            });
            if let Err(e) = start {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Could not initialize the editor for {label}: {e}"));
            }
            Input::Values(send)
        } else {
            Input::Lifetime { _pipe: pipe }
        };
        Ok(Self {
            child, input: Some(input), startup, edits, edits_done, status: Status::Opening, deadline: Instant::now() + timeout,
            exit_reply: None, label, forced_close: false,
        })
    }

    /// Enqueues host values without waiting on the child. Retry a full queue on the next UI tick.
    pub fn send_values(&self, values: Values) -> bool {
        matches!(&self.input, Some(Input::Values(send)) if send.try_send(values).is_ok())
    }

    pub fn take_edits(&self) -> Vec<Edit> {
        self.edits.try_iter().take(16).flatten().collect()
    }

    /// Requests a graceful close. Poll until the process exits or the close timeout terminates it.
    pub fn close(&mut self) {
        if self.input.take().is_some() {
            self.deadline = Instant::now() + CLOSE_TIMEOUT;
        }
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Reads progress and reaps an exited child without waiting on its editor thread.
    pub fn poll(&mut self) -> &Status {
        let now = Instant::now();
        let reply_pending = if self.status == Status::Opening {
            match self.startup.try_recv() {
                Ok(Ok(())) => { self.status = Status::Open; false }
                Ok(Err(e)) => {
                    self.fail(e);
                    let _ = self.child.kill();
                    false
                }
                Err(TryRecvError::Empty) => true,
                Err(TryRecvError::Disconnected) => false,
            }
        } else {
            false
        };
        match self.child.try_wait() {
            Ok(Some(exit)) => {
                // The child can end before its last reply or parameter edits reach the reader.
                if (reply_pending || !self.edits_done.load(Ordering::Acquire))
                    && now < *self.exit_reply.get_or_insert(now + FINAL_REPLY)
                {
                    return &self.status;
                }
                let closing = self.input.take().is_none();
                if matches!(self.status, Status::Opening | Status::Open) {
                    if self.forced_close || exit.success() && (closing || self.status == Status::Open) {
                        self.status = Status::Closed;
                    } else if exit.success() {
                        self.fail("process exited before opening a window".into());
                    } else {
                        self.fail(format!("process exited with {exit}"));
                    }
                }
            }
            Ok(None) if now >= self.deadline && self.input.is_none() => {
                if !self.forced_close {
                    self.forced_close = self.child.kill().is_ok();
                }
            }
            Ok(None) if now >= self.deadline && self.status == Status::Opening => {
                self.input.take();
                let _ = self.child.kill();
                self.fail("startup timed out".into());
            }
            Ok(None) => {}
            Err(e) => self.fail(format!("could not check process status: {e}")),
        }
        &self.status
    }

    fn fail(&mut self, error: String) {
        self.status = Status::Failed(format!("Editor for {}: {error}", self.label));
    }
}

impl Drop for EditorProcess {
    fn drop(&mut self) {
        self.input.take();
        if self.child.kill().is_ok() {
            let _ = self.child.wait();
        }
    }
}

/// Emits the child's one startup reply. The rest of its output belongs to the plugin.
pub fn reply(result: Result<(), String>) -> io::Result<()> {
    write_record(&mut io::stdout().lock(), TAG, &result)
}

pub fn send_edits(edits: &[Edit]) -> io::Result<()> {
    write_batches(&mut io::stdout().lock(), edits)
}

pub fn read_values(input: &mut impl BufRead) -> Option<Values> {
    read_record(input, PARAMS)
}

pub fn read_initial(input: &mut impl Read) -> io::Result<Initial> {
    let mut header = [0; 8];
    input.read_exact(&mut header)?;
    let rate = u32::from_le_bytes(header[..4].try_into().unwrap());
    let length = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
    if rate == 0 || length > MAX_STATE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid editor state size or sample rate"));
    }
    let mut state = vec![0; length];
    input.read_exact(&mut state)?;
    Ok(Initial { rate, state })
}

fn write_initial(output: &mut impl Write, initial: &Initial) -> io::Result<()> {
    output.write_all(&initial.rate.to_le_bytes())?;
    output.write_all(&(initial.state.len() as u32).to_le_bytes())?;
    output.write_all(&initial.state)?;
    output.flush()
}

fn write_batches<T: serde::Serialize>(output: &mut impl Write, values: &[T]) -> io::Result<()> {
    for group in values.chunks(BATCH) {
        write_record(output, PARAMS, group)?;
    }
    Ok(())
}

fn write_record(output: &mut impl Write, tag: &str, value: &(impl serde::Serialize + ?Sized)) -> io::Result<()> {
    let line = format!("\n{tag}{}\n", serde_json::to_string(value)?);
    output.write_all(line.as_bytes())?;
    output.flush()
}

fn read_record<T: serde::de::DeserializeOwned>(output: &mut impl BufRead, tag: &str) -> Option<T> {
    let mut line = Vec::new();
    let mut at_start = true;
    loop {
        line.clear();
        if (&mut *output).take(REPLY_LIMIT).read_until(b'\n', &mut line).ok()? == 0 {
            return None;
        }
        let end = line.ends_with(b"\n");
        if at_start && end && let Some(reply) = line.strip_prefix(tag.as_bytes()) {
            if let Ok(result) = serde_json::from_slice(reply) {
                return Some(result);
            }
        }
        at_start = end;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn start(script: &str, timeout: Duration) -> EditorProcess {
        EditorProcess::start(Command::new("sh").args(["-c", script]), "Test effect (clap: test, Test.clap)".into(), timeout, None).unwrap()
    }

    fn reach(process: &mut EditorProcess, until: impl Fn(&Status) -> bool) -> Status {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let state = process.poll();
            if until(state) || Instant::now() >= end {
                return state.clone();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn reports_a_terminated_editor_and_reopens_it_in_a_new_process() {
        let window = r#"printf '%s\n' 'plugin log' 'OSEDITOR {"Ok":null}'; read -r request || exit 0"#;
        let mut process = start(window, OPEN_TIMEOUT);
        assert_eq!(reach(&mut process, |s| *s == Status::Open), Status::Open);
        process.child.kill().unwrap();
        let failed = reach(&mut process, |s| matches!(s, Status::Failed(_)));
        assert!(matches!(failed, Status::Failed(message) if message.contains("Test effect (clap: test, Test.clap)") && message.contains("signal")));
        let mut next = start(window, OPEN_TIMEOUT);
        assert_eq!(reach(&mut next, |s| *s == Status::Open), Status::Open);
        next.close();
        assert_eq!(reach(&mut next, |s| *s == Status::Closed), Status::Closed);
    }

    #[test]
    fn bounds_startup_and_keeps_the_child_error() {
        let mut hung = start("read -r request", Duration::from_millis(100));
        assert!(matches!(reach(&mut hung, |s| matches!(s, Status::Failed(_))), Status::Failed(message) if message.contains("startup timed out")));
        let rejected = r#"printf '%s\n' 'OSEDITOR {"Err":"No editor"}'; exit 1"#;
        let mut failed = start(rejected, OPEN_TIMEOUT);
        assert!(matches!(reach(&mut failed, |s| matches!(s, Status::Failed(_))), Status::Failed(message) if message.contains("No editor")));
        let mut no_reply = start("exit 0", OPEN_TIMEOUT);
        assert!(matches!(reach(&mut no_reply, |s| matches!(s, Status::Failed(_))), Status::Failed(message) if message.contains("before opening")));
    }

    #[test]
    fn reaps_an_editor_that_ignores_shutdown() {
        let unresponsive = r#"printf '%s\n' 'OSEDITOR {"Ok":null}'; exec sleep 30"#;
        let mut process = start(unresponsive, OPEN_TIMEOUT);
        assert_eq!(reach(&mut process, |s| *s == Status::Open), Status::Open);
        process.close();
        process.deadline = Instant::now();
        assert_eq!(reach(&mut process, |s| *s == Status::Closed), Status::Closed);
        assert!(process.child.try_wait().unwrap().is_some());
    }

    #[test]
    fn transfers_opaque_initial_state_and_ordered_parameter_batches() {
        let initial = Initial { rate: 44_100, state: vec![0, 255, b'\n', 0] };
        let updates: Values = (0..333).map(|id| (id, 0.3)).collect();
        let mut input = Vec::new();
        write_initial(&mut input, &initial).unwrap();
        write_batches(&mut input, &updates).unwrap();
        let mut pipe = io::Cursor::new(input);
        let got = read_initial(&mut pipe).unwrap();
        assert_eq!((got.rate, got.state), (initial.rate, initial.state));
        let got: Values = std::iter::from_fn(|| read_values(&mut pipe)).flatten().collect();
        assert_eq!(got, updates);

        let mut output = Vec::new();
        let edits = [Edit::Begin(10), Edit::Value(10, 0.75), Edit::End(10)];
        write_batches(&mut output, &edits).unwrap();
        assert_eq!(read_record::<Vec<Edit>>(&mut io::Cursor::new(output), PARAMS).unwrap(), edits);
    }
}
