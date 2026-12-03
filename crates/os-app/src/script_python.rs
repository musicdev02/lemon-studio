// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! A bounded subprocess for local Python with detached JSON input and result.

use std::{
    fs::File, io::{Read, Write}, path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver}},
    time::{Duration, Instant},
};

use serde::de::DeserializeOwned;

const SCRIPT_LIMIT: u64 = 1024 * 1024;

pub(crate) fn load(path: &Path) -> Result<Arc<str>, String> {
    if !std::fs::metadata(path).map_err(|e| e.to_string())?.is_file() {
        return Err("Choose a regular script file".into());
    }
    let source = read_limited(File::open(path).map_err(|e| e.to_string())?, SCRIPT_LIMIT, "Script file")?;
    let source = String::from_utf8(source).map_err(|_| "Save the Python script as UTF-8")?;
    Ok(Arc::from(source.trim_start_matches('\u{feff}')))
}

pub(crate) fn run<T: DeserializeOwned>(
    adapter: &str,
    input: &serde_json::Value,
    result_limit: u64,
    timeout: Duration,
    cancelled: &AtomicBool,
    label: &str,
) -> Result<T, String> {
    let input = serde_json::to_vec(input).map_err(|error| error.to_string())?;
    let mut child = python(adapter)?;
    let mut stdin = child.stdin.take().expect("piped");
    let _ = std::thread::spawn(move || stdin.write_all(&input));
    let stdout = read_pipe(child.stdout.take().expect("piped"), result_limit, "Script result");
    let stderr = read_pipe(child.stderr.take().expect("piped"), 4096, "Python diagnostics");
    let deadline = Instant::now() + timeout;
    let expired = || format!("{label} timed out");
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

pub(crate) fn python(adapter: &str) -> Result<Child, String> {
    let name = if cfg!(windows) { "python.exe" } else { "python3" };
    let program = format!("{}\n{adapter}", include_str!("script_console.py"));
    let mut cmd = Command::new(name);
    cmd.args(["-I", "-S", "-c", &program])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("Install Python 3 and make {name} available on PATH to run local Python scripts")
        } else {
            format!("Could not start Python 3: {error}")
        }
    })
}
