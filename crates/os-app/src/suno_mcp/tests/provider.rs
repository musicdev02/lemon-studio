// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

use super::*;

#[test]
fn provider_clip_ids_flow_through_status_confirmed_export_and_local_audio() {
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
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let server = thread::spawn(move || {
        let (stream, request) = receive(&listener);
        assert_eq!(request.body["method"], "initialize");
        write_value(stream, "", &request, json!({"protocolVersion":"2025-06-18", "capabilities":{"tools":{}}}));
        let (stream, request) = receive(&listener);
        assert_eq!(request.body["method"], "notifications/initialized");
        respond(stream, "202 Accepted", "application/json", "", b"");
        let (stream, request) = receive(&listener);
        assert_eq!(request.body["method"], "tools/list");
        write_value(stream, "", &request, json!({"tools":[
            {"name":"audio-create","inputSchema":{"type":"object","properties":{"prompt":{"type":"string"}},"required":["prompt"]}},
            {"name":"audio-wait","inputSchema":{"type":"object","properties":{"ids":{"type":"array","items":{"type":"string"}}},"required":["ids"]}},
            {"name":"audio-download","inputSchema":{"type":"object","additionalProperties":false,"properties":{
                "id":{"type":"string"}, "confirm":{"type":"boolean","default":true}, "format":{"type":"string","enum":["wav","mp3"]}
            },"required":["id","confirm"]}}
        ]}));

        let (stream, request) = receive(&listener);
        observed.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request.body["method"], "tools/call");
        assert_eq!(request.body["params"], json!({"name":"audio-create","arguments":{"prompt":"Slow bass and a brushed snare"}}));
        write_value(stream, "", &request, json!({
            "content":[{"type":"text","text":json!({"clip_ids":["take-a","take-b"]}).to_string()}]
        }));

        let (stream, request) = receive(&listener);
        observed.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request.body["params"], json!({"name":"audio-wait","arguments":{"ids":["take-a","take-b"]}}));
        // A provider can return clips in a different order from the generation response.
        write_value(stream, "", &request, json!({"structuredContent":{"clips":[
            {"id":"take-b","title":"Brushes, version B","status":"complete"},
            {"id":"take-a","title":"Brushes, version A","status":"complete"}
        ]}}));

        let (stream, request) = receive(&listener);
        observed.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request.headers["authorization"], "Bearer provider-fixture-token");
        assert_eq!(request.body["params"], json!({"name":"audio-download","arguments":{"id":"take-b","confirm":true,"format":"wav"}}));
        write_value(stream, "", &request, json!({"structuredContent":{
            "data":{"url":format!("{origin}/signed/object?token=audio-fixture")}
        }}));

        let (stream, request) = receive(&listener);
        observed.fetch_add(1, Ordering::Relaxed);
        assert!(request.line.starts_with("GET /signed/object?token=audio-fixture "));
        assert!(!request.headers.contains_key("authorization"));
        assert!(!request.headers.contains_key("mcp-session-id"));
        respond(stream, "200 OK", "application/octet-stream", "", &wav());
    });

    let mut app = App::new(None);
    app.act(Action::ToggleWin(Win::Suno));
    enter(&mut app, Field::Url, &endpoint);
    enter(&mut app, Field::Token, "provider-fixture-token");
    app.act(Action::Suno(Act::Connect));
    wait_for(&mut app, |panel| panel.connected && panel.tools.len() == 3);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(app.state.suno.call_label(), "Generate");
    enter(&mut app, Field::Prompt, "Slow bass and a brushed snare");
    app.act(Action::Suno(Act::Call));
    wait_for(&mut app, |panel| !panel.busy && panel.clips.len() == 2);
    assert!(app.state.suno.job_id.is_none());
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    app.act(Action::Suno(Act::Tool(1)));
    assert_eq!(app.state.suno.call_label(), "Check status");
    let args = |app: &App| serde_json::from_str::<Value>(&app.state.suno.arguments).unwrap();
    assert_eq!(args(&app), json!({"ids":["take-a","take-b"]}));
    app.act(Action::Suno(Act::Call));
    wait_for(&mut app, |panel| !panel.busy && panel.clips[0].status.as_deref() == Some("complete"));
    assert_eq!(app.state.suno.clips[0].title.as_deref(), Some("Brushes, version A"));
    assert_eq!(app.state.suno.clips[1].title.as_deref(), Some("Brushes, version B"));
    assert_eq!(calls.load(Ordering::Relaxed), 2);

    app.act(Action::Suno(Act::Tool(2)));
    assert_eq!(args(&app), json!({"id":"take-a","confirm":false}));
    app.act(Action::Suno(Act::Clip(1)));
    assert_eq!(app.state.suno.call_label(), "Review export");
    assert_eq!(args(&app)["id"], "take-b");
    // Even hand-written confirmation in the argument editor cannot send a provider export by itself.
    enter(&mut app, Field::Arguments, r#"{"id":"take-b","confirm":true,"format":"wav"}"#);
    app.act(Action::Suno(Act::ConfirmExport));
    assert!(app.state.suno.export_id().is_none());
    app.act(Action::Suno(Act::Call));
    assert_eq!(app.state.suno.export_id(), Some("take-b"));
    assert!(!app.state.suno.busy);
    app.act(Action::Suno(Act::CancelExport));
    app.act(Action::Suno(Act::ConfirmExport));
    assert!(app.state.suno.export_id().is_none());
    app.act(Action::Suno(Act::Call));
    enter(&mut app, Field::Arguments, r#"{"id":"take-b","confirm":false,"format":"wav"}"#);
    app.act(Action::Suno(Act::ConfirmExport));
    assert!(app.state.suno.export_id().is_none());
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    app.act(Action::Suno(Act::Call));
    app.act(Action::Suno(Act::ConfirmExport));
    wait_for(&mut app, |panel| !panel.busy && panel.result.as_ref().is_some_and(|result| result.audio.len() == 1));
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    assert_eq!(app.state.suno.result.as_ref().unwrap().audio[0].title, "Brushes, version B");
    assert!(app.state.suno.downloaded.iter().all(Option::is_none));

    app.act(Action::Suno(Act::Download));
    wait_for(&mut app, |panel| panel.downloaded.first().is_some_and(Option::is_some));
    let downloaded = app.state.suno.downloaded[0].as_ref().unwrap();
    assert_eq!(downloaded.path.extension().unwrap(), "wav");
    let sample = os_engine::sample::load(&downloaded.path).unwrap();
    assert_eq!((sample.frames(), sample.rate, sample.left[0], sample.right[0]), (4096, 48_000, 0.25, -0.125));
    app.state.session.song_pos = 384;
    app.act(Action::Suno(Act::Insert));
    assert_eq!(playlist::clips(&app.state.session)[0].position, 384);
    assert_eq!(crate::history_ui::undo(&mut app.state).as_deref(), Some("Import Suno audio"));
    assert!(playlist::clips(&app.state.session).is_empty());
    server.join().unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 4);
}

#[test]
fn only_a_recognized_export_can_supply_an_untyped_extensionless_url() {
    let url = "https://media.invalid/signed/path?fixture=1";
    for body in [json!({"url":url}), json!({"data":{"url":url}})] {
        assert!(media::ResultInfo::new(body.clone()).audio.is_empty());
        let exported = media::ResultInfo::for_tool(ProviderTool::Export, body, Some("Chosen"));
        assert_eq!(exported.audio.len(), 1);
        assert_eq!(exported.audio[0].title, "Chosen");
    }
    let error = media::ResultInfo::for_tool(ProviderTool::Export, json!({"isError":true,"url":url}), None);
    assert!(error.audio.is_empty());
}
