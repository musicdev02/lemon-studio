// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::app::Action;
use crate::keys::{Key, NamedKey};

#[path = "tests/provider.rs"]
mod provider;
#[path = "tests/auth.rs"]
mod auth;
#[path = "tests/legacy.rs"]
mod legacy;
#[path = "tests/stateless.rs"]
mod stateless;

fn wav() -> Vec<u8> {
    const FRAMES: u32 = 4_096;
    let bytes = FRAMES * 8;
    let mut wave = b"RIFF".to_vec();
    wave.extend((36 + bytes).to_le_bytes());
    wave.extend(b"WAVEfmt ");
    wave.extend(16u32.to_le_bytes());
    wave.extend(3u16.to_le_bytes());
    wave.extend(2u16.to_le_bytes());
    wave.extend(48_000u32.to_le_bytes());
    wave.extend(384_000u32.to_le_bytes());
    wave.extend(8u16.to_le_bytes());
    wave.extend(32u16.to_le_bytes());
    wave.extend(b"data");
    wave.extend(bytes.to_le_bytes());
    for _ in 0..FRAMES {
        wave.extend(0.25f32.to_le_bytes());
        wave.extend((-0.125f32).to_le_bytes());
    }
    wave
}

struct HttpRequest {
    line: String,
    headers: BTreeMap<String, String>,
    body: Value,
    bytes: Vec<u8>,
}

fn receive(listener: &TcpListener) -> (TcpStream, HttpRequest) {
    let deadline = Instant::now() + Duration::from_secs(12);
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5))
            }
            Err(error) => panic!("test connection: {error}"),
        }
    };
    stream.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        let count = reader.read_line(&mut header).unwrap();
        if count == 0 || header.trim().is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let size = headers.get("content-length").and_then(|size| size.parse().ok()).unwrap_or(0);
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes).unwrap();
    let body = if size != 0 && headers.get("content-type").is_some_and(|s| s.starts_with("application/json")) {
        serde_json::from_slice(&bytes).unwrap()
    } else {
        Value::Null
    };
    (stream, HttpRequest { line, headers, body, bytes })
}

fn respond(mut stream: TcpStream, code: &str, mime: &str, extra: &str, body: &[u8]) {
    write!(
        stream,
        "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n{extra}\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
}

fn write_value(stream: TcpStream, extra: &str, request: &HttpRequest, result: Value) {
    let response = json!({"jsonrpc":"2.0", "id":request.body["id"], "result":result}).to_string();
    respond(stream, "200 OK", "application/json", extra, response.as_bytes());
}

fn wait_for(app: &mut App, done: impl Fn(&Panel) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(13);
    while !done(&app.state.suno) && Instant::now() < deadline {
        app.suno_tick();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(done(&app.state.suno), "{}", app.state.suno.status);
}

fn enter(app: &mut App, field: Field, value: &str) {
    app.act(Action::Suno(Act::Edit(field)));
    app.key(&Key::Character(value.into()), false, false);
    app.key(&Key::Named(NamedKey::Enter), false, false);
}

#[test]
fn suno_panel_discovers_runs_downloads_and_writes_an_undoable_native_clip() {
    let directory = tempfile::tempdir().unwrap();
    crate::user_dir::THEME_DIR.with(|slot| *slot.borrow_mut() = Some(directory.path().to_owned()));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::user_dir::THEME_DIR.with(|slot| slot.borrow_mut().take());
        }
    }
    let _reset = Reset;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let endpoint = format!("{origin}/mcp");
    let server = thread::spawn(move || {
        let (stream, req) = receive(&listener);
        assert!(req.line.starts_with("POST /mcp "));
        assert_eq!(req.headers["authorization"], "Bearer test-token");
        assert_eq!(req.body["method"], "initialize");
        assert_eq!(req.body["params"]["clientInfo"]["name"], "Lemon Studio");
        write_value(
            stream,
            "Mcp-Session-Id: abc123\r\n",
            &req,
            json!({"protocolVersion":"2025-06-18", "capabilities":{"tools":{}}, "serverInfo":{"name":"Test Suno", "version":"1"}}),
        );

        let (stream, req) = receive(&listener);
        assert_eq!(req.headers["mcp-protocol-version"], "2025-06-18");
        assert_eq!(req.headers["mcp-session-id"], "abc123");
        assert_eq!(req.body["method"], "notifications/initialized");
        assert!(req.body.get("id").is_none());
        respond(stream, "202 Accepted", "application/json", "", b"");

        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "tools/list");
        assert_eq!(req.headers["mcp-session-id"], "abc123");
        let page = json!({"jsonrpc":"2.0", "id":req.body["id"], "result":{"nextCursor":"continue", "tools":[{"name":"generate_music", "title":"Generate music", "inputSchema":{"type":"object","properties":{"prompt":{"type":"string"}},"required":["prompt"]}}]}});
        let events = format!(
            ": heartbeat\r\n\r\nevent: message\r\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}}\r\n\r\nevent: message\r\ndata: {page}\r\n\r\n"
        );
        respond(stream, "200 OK", "text/event-stream; charset=utf-8", "", events.as_bytes());

        let (stream, req) = receive(&listener);
        assert_eq!(req.body["params"]["cursor"], "continue");
        write_value(stream, "", &req, json!({"tools":[{"name":"generation_status", "inputSchema":{"type":"object"}}]}));

        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "tools/call");
        assert_eq!(req.body["params"]["name"], "generate_music");
        assert_eq!(req.body["params"]["arguments"]["prompt"], "Stereo acoustic sketch");
        write_value(
            stream,
            "",
            &req,
            json!({"content":[{"type":"text","text":"Generation finished"}],"structuredContent":{"tracks":[{"title":"Test song", "audioUrl":format!("{origin}/audio.wav?signature=fixture")}]}}),
        );

        let (stream, req) = receive(&listener);
        assert!(req.line.starts_with("GET /audio.wav?signature=fixture "));
        assert!(!req.headers.contains_key("authorization"));
        assert!(!req.headers.contains_key("mcp-session-id"));
        respond(stream, "200 OK", "audio/wav", "", &wav());
    });

    let mut app = App::new(None);
    app.act(Action::ToggleWin(Win::Suno));
    assert!(app.state.shown(Win::Suno));
    enter(&mut app, Field::Url, &endpoint);
    enter(&mut app, Field::Token, "test-token");
    app.act(Action::Suno(Act::Connect));
    wait_for(&mut app, |panel| panel.connected && panel.tools.len() == 2);
    assert_eq!(app.state.suno.prompt_field(), Some("prompt"));
    enter(&mut app, Field::Prompt, "Stereo acoustic sketch");
    app.act(Action::Suno(Act::Call));
    wait_for(&mut app, |panel| !panel.busy && panel.result.as_ref().is_some_and(|result| result.audio.len() == 1));
    assert!(playlist::clips(&app.state.session).is_empty());
    app.act(Action::Suno(Act::Download));
    wait_for(&mut app, |panel| panel.downloaded.first().is_some_and(Option::is_some));
    assert!(playlist::clips(&app.state.session).is_empty());
    let audio = app.state.suno.downloaded[0].as_ref().unwrap();
    let sample = os_engine::sample::load(&audio.path).unwrap();
    assert_eq!((sample.left[0], sample.right[0]), (0.25, -0.125));
    assert_eq!(audio.seconds, 4096.0 / 48_000.0);
    assert_eq!(audio.path.parent().unwrap(), directory.path().join("Generated/Suno"));
    let media_path = audio.path.clone();
    enter(&mut app, Field::Arguments, "{invalid JSON");
    app.act(Action::Suno(Act::Call));
    assert!(app.state.suno.status.starts_with("Arguments must be a JSON object"));
    assert_eq!(app.state.suno.downloaded[0].as_ref().unwrap().path, media_path);
    let old_steps = app.state.session.history.done();
    app.state.session.song_pos = 480;
    app.act(Action::Suno(Act::Insert));
    assert_eq!(app.state.session.history.done(), old_steps + 1);
    assert_eq!(playlist::clips(&app.state.session)[0].position, 480);
    assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Import Suno audio"));
    assert!(playlist::clips(&app.state.session).is_empty());
    assert!(media_path.is_file());
    assert_eq!(crate::history_ui::redo(&mut app.state).as_deref(), Some("Import Suno audio"));
    let project_path = directory.path().join("Suno session.lemon");
    app.save_to(project_path.clone());
    let (_, project, _) = crate::project_io::read(&project_path).unwrap();
    assert_eq!(project.arrangement().unwrap().clips[0].position, 480);
    assert!(project.channels.iter().any(|channel| {
        channel
            .sample_path
            .as_deref()
            .is_some_and(|sample| sample.ends_with(media_path.file_name().unwrap().to_str().unwrap()))
    }));
    let document = std::fs::read(project_path).unwrap();
    assert!(!document.windows(b"test-token".len()).any(|window| window == b"test-token"));
    server.join().unwrap();

    app.act(Action::Suno(Act::Disconnect));
    assert!(app.state.suno.has_token());
    enter(&mut app, Field::Url, "http://127.0.0.1:1/alternate/mcp");
    assert!(!app.state.suno.has_token());
    assert!(!app.state.suno.connected);
}

#[test]
fn handles_inline_audio_and_rejects_unrecognized_downloads() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let body = json!({"content":[{"type":"audio","mimeType":"audio/wav","data":STANDARD.encode(wav())},{"type":"audio","mimeType":"audio/wav","data":STANDARD.encode(b"<html>Invalid</html>")}]});
    let mut result = media::ResultInfo::new(body);
    let folder = tempfile::tempdir().unwrap();
    let good = result.audio.remove(0).download(folder.path()).unwrap();
    let sample = os_engine::sample::load(&good.path).unwrap();
    assert_eq!((sample.frames(), sample.rate), (4096, 48_000));
    assert_eq!((sample.left[0], sample.right[0]), (0.25, -0.125));
    assert!(result.audio.remove(0).download(folder.path()).is_err());
    assert_eq!(folder.path().read_dir().unwrap().count(), 1);
    assert!(client::uri("file:///home/user/audio.wav").is_err());
    assert!(client::uri("https://user:secret@host.example/mcp").is_err());
}

#[test]
fn a_generation_task_fills_the_status_tool_and_reads_linked_audio() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let directory = tempfile::tempdir().unwrap();
    crate::user_dir::THEME_DIR.with(|slot| *slot.borrow_mut() = Some(directory.path().to_owned()));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::user_dir::THEME_DIR.with(|slot| slot.borrow_mut().take());
        }
    }
    let _reset = Reset;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "initialize");
        write_value(
            stream,
            "",
            &req,
            json!({"protocolVersion": "2025-11-25", "capabilities": {"tools":{}, "resources":{}}}),
        );
        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "notifications/initialized");
        respond(stream, "202 Accepted", "application/json", "", b"");
        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "tools/list");
        write_value(
            stream,
            "",
            &req,
            json!({"tools":[
                {"name":"generate_music", "inputSchema":{"type":"object"}},
                {"name":"generation_status", "inputSchema":{"type":"object", "properties":{"task_id":{"type":"string"}}}}
            ]}),
        );
        let (stream, req) = receive(&listener);
        assert_eq!(req.body["params"]["name"], "generate_music");
        write_value(stream, "", &req, json!({"structuredContent":{"taskId":"job-fixture-07","status":"started"}}));
        let (stream, req) = receive(&listener);
        assert_eq!(req.body["params"]["name"], "generation_status");
        assert_eq!(req.body["params"]["arguments"]["task_id"], "job-fixture-07");
        write_value(
            stream,
            "",
            &req,
            json!({"content":[{
                "type":"resource_link", "name":"Linked audio", "uri":"suno://audio/job-fixture-07", "mimeType":"audio/wav"
            }]}),
        );
        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "resources/read");
        assert_eq!(req.body["params"]["uri"], "suno://audio/job-fixture-07");
        write_value(
            stream,
            "",
            &req,
            json!({"contents":[{
                "uri":"suno://audio/job-fixture-07", "mimeType":"audio/wav", "blob":STANDARD.encode(wav())
            }]}),
        );
    });
    let mut app = App::new(None);
    app.act(Action::ToggleWin(Win::Suno));
    enter(&mut app, Field::Url, &endpoint);
    app.act(Action::Suno(Act::Connect));
    wait_for(&mut app, |panel| panel.connected && panel.tools.len() == 2);
    app.act(Action::Suno(Act::Call));
    wait_for(&mut app, |panel| panel.job_id.is_some());
    app.act(Action::Suno(Act::Tool(1)));
    assert_eq!(app.state.suno.arguments, r#"{"task_id":"job-fixture-07"}"#);
    app.act(Action::Suno(Act::Call));
    wait_for(&mut app, |panel| panel.result.as_ref().is_some_and(|result| result.audio.len() == 1));
    assert!(playlist::clips(&app.state.session).is_empty());
    app.act(Action::Suno(Act::Download));
    wait_for(&mut app, |panel| panel.downloaded.first().is_some_and(Option::is_some));
    let audio = app.state.suno.downloaded[0].as_ref().unwrap();
    let sample = os_engine::sample::load(&audio.path).unwrap();
    assert_eq!((sample.left[0], sample.right[0]), (0.25, -0.125));
    server.join().unwrap();
}
