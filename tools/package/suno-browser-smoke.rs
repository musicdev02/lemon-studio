// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

#[path = "../../crates/os-app/src/suno_mcp/browser.rs"]
mod browser;

fn run() -> Result<(), String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|err| err.to_string())?;
    listener.set_nonblocking(true).map_err(|err| err.to_string())?;
    let addr = listener.local_addr().map_err(|err| err.to_string())?;
    let target = "/authorize?response_type=code&state=test-only&redirect_uri=http%3A%2F%2F127.0.0.1%3A53682%2Fsuno-mcp%2Foauth%2Fcallback&scope=music+read";
    browser::open(&format!("http://{addr}{target}"))?;

    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_read_timeout(Some(Duration::from_secs(2))).map_err(|err| err.to_string())?;
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_ok()
                    && line.split_ascii_whitespace().nth(1) == Some(target)
                {
                    let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
                    println!("The system browser received the complete Suno sign-in URL, including its OAuth query.");
                    return Ok(());
                }
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(err) => return Err(err.to_string()),
        }
    }
    Err("The default browser did not request the loopback sign-in URL within 45 seconds.".into())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("::error title=Suno browser smoke check::{err}");
        std::process::exit(1);
    }
}
