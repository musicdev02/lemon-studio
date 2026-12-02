// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Supervision for a separate native plugin editor process. Like the scanner, the child runs the same executable,
//! identifies itself on stdout with one tagged reply, and is timed out if loading never finishes. Closing its stdin
//! requests shutdown and tells the child its parent has gone if Lemon Studio itself exits.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

pub const ARG: &str = "--isolated-plugin-editor";
const TAG: &str = "OSEDITOR ";
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const FINAL_REPLY: Duration = Duration::from_millis(100);
const REPLY_LIMIT: u64 = 8192;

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
    input: Option<ChildStdin>,
    startup: Receiver<Result<(), String>>,
    status: Status,
    deadline: Instant,
    label: String,
    forced_close: bool,
}

impl EditorProcess {
    pub fn spawn(executable: &Path, plugin: &os_host::Descriptor) -> Result<Self, String> {
        let format = plugin.format.as_str();
        let label = format!("{} ({format}: {}, {})", plugin.name, plugin.id, plugin.path.display());
        let mut cmd = Command::new(executable);
        cmd.arg(ARG).arg(format).arg(&plugin.path).arg(&plugin.id);
        Self::start(&mut cmd, label, OPEN_TIMEOUT)
    }

    fn start(cmd: &mut Command, label: String, timeout: Duration) -> Result<Self, String> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()
            .map_err(|e| format!("Could not start the editor for {label}: {e}"))?;
        let input = child.stdin.take();
        let output = child.stdout.take().expect("piped plugin editor output");
        let (send, startup) = mpsc::sync_channel(1);
        if let Err(e) = std::thread::Builder::new().name("plugin-editor-output".into()).spawn(move || {
            let mut output = BufReader::new(output);
            if let Some(reply) = read_reply(&mut output) {
                let _ = send.send(reply);
                // A plugin can still log while its editor is open. Keep the pipe from filling up.
                let _ = io::copy(&mut output, &mut io::sink());
            }
        }) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Could not monitor the editor for {label}: {e}"));
        }
        Ok(Self { child, input, startup, status: Status::Opening, deadline: Instant::now() + timeout, label, forced_close: false })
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
            Ok(Some(_)) if reply_pending && now < self.deadline => {
                // The child can end before the pipe reader sees its final startup reply.
                self.deadline = self.deadline.min(now + FINAL_REPLY);
            }
            Ok(Some(exit)) => {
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
    let mut output = io::stdout().lock();
    let line = format!("\n{TAG}{}\n", serde_json::to_string(&result)?);
    output.write_all(line.as_bytes())?;
    output.flush()
}

fn read_reply(output: &mut impl BufRead) -> Option<Result<(), String>> {
    let mut line = Vec::new();
    let mut at_start = true;
    loop {
        line.clear();
        if (&mut *output).take(REPLY_LIMIT).read_until(b'\n', &mut line).ok()? == 0 {
            return None;
        }
        let end = line.ends_with(b"\n");
        if at_start && end && let Some(reply) = line.strip_prefix(TAG.as_bytes()) {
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
        EditorProcess::start(Command::new("sh").args(["-c", script]), "Test effect (clap: test, Test.clap)".into(), timeout).unwrap()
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
}
