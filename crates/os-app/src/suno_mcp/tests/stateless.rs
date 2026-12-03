// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use super::*;

fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    (listener, url)
}

fn request(listener: &TcpListener, method: &str) -> (TcpStream, HttpRequest) {
    let (stream, request) = receive(listener);
    assert!(request.line.starts_with("POST /mcp "));
    assert_eq!(request.body["method"], method);
    assert_eq!(request.headers["mcp-method"], method);
    assert_eq!(request.headers["mcp-protocol-version"], "2026-07-28");
    assert!(!request.headers.contains_key("mcp-session-id"));
    let meta = &request.body["params"]["_meta"];
    assert_eq!(meta["io.modelcontextprotocol/protocolVersion"], "2026-07-28");
    assert_eq!(meta["io.modelcontextprotocol/clientInfo"]["name"], "Lemon Studio");
    assert_eq!(meta["io.modelcontextprotocol/clientCapabilities"], json!({}));
    (stream, request)
}

fn error(stream: TcpStream, status: &str, request: &HttpRequest, code: i64, message: &str) {
    let json = json!({"jsonrpc":"2.0", "id":request.body["id"], "error":{"code":code,"message":message}});
    respond(stream, status, "application/json", "", json.to_string().as_bytes());
}

#[test]
fn stateless_discovery_mirrors_safe_fields_and_does_not_replay_interactive_calls() {
    let (listener, url) = listener();
    let server = thread::spawn(move || {
        let (stream, legacy) = receive(&listener);
        assert_eq!(legacy.body["method"], "initialize");
        assert_eq!(legacy.body["params"]["protocolVersion"], "2025-11-25");
        assert!(!legacy.headers.contains_key("mcp-method"));
        error(stream, "400 Bad Request", &legacy, -32020, "Missing protocol headers");

        let (stream, discover) = request(&listener, "server/discover");
        assert_eq!(discover.headers["authorization"], "Bearer test-token");
        write_value(
            stream,
            "Mcp-Session-Id: ignore-stateless-session\r\n",
            &discover,
            json!({
                "resultType":"complete", "supportedVersions":["2026-07-28"],"capabilities":{"tools":{}, "resources":{}}
            }),
        );
        let (stream, list) = request(&listener, "tools/list");
        write_value(
            stream,
            "",
            &list,
            json!({"resultType":"complete","tools":[
                {"name":"音楽", "inputSchema":{"type":"object","properties":{
                    "track":{"type":"object","properties":{
                        "prompt":{"type":"string","x-mcp-header":"Prompt"},
                        "count":{"type":"integer","x-mcp-header":"Count"},
                        "instrumental":{"type":"boolean","x-mcp-header":"Instrumental"}
                    }},
                    "optional":{"type":"string","x-mcp-header":"Optional"}
                }, "examples":[{"x-mcp-header":"ordinary instance data"}]}},
                {"name":"invalid-duplicate", "inputSchema":{"properties":{
                    "a":{"type":"boolean","x-mcp-header":"Flag"},
                    "b":{"type":"boolean","x-mcp-header":"fLaG"}
                }}},
                {"name":"invalid-branch", "inputSchema":{"properties":{
                    "a":{"oneOf":[{"type":"string","x-mcp-header":"Flag"}]}
                }}},
                {"name":"invalid-name", "inputSchema":{"properties":{
                    "a":{"type":"boolean","x-mcp-header":"Authorization\r\nSpoof"}
                }}},
                {"name":"pause"}
            ]}),
        );

        let (stream, call) = request(&listener, "tools/call");
        assert_eq!(call.body["params"]["name"], "音楽");
        assert_eq!(call.headers["mcp-name"], "=?base64?6Z+z5qW9?=");
        assert_eq!(call.headers["mcp-param-prompt"], "=?base64?IGhpbmRcCm1lIA==?=");
        assert_eq!(call.headers["mcp-param-count"], "7");
        assert_eq!(call.headers["mcp-param-instrumental"], "false");
        assert!(!call.headers.contains_key("mcp-param-optional"));
        assert_eq!(call.body["params"]["arguments"]["track"]["prompt"], " hind\\\nme ");
        write_value(stream, "", &call, json!({"resultType":"complete","structuredContent":{"status":"ready"}}));

        let (stream, pause) = request(&listener, "tools/call");
        assert_eq!(pause.headers["mcp-name"], "pause");
        write_value(stream, "", &pause, json!({"resultType":"input_required","requestState":"opaque"}));

        // A replay would arrive here instead of the user's next explicitly requested operation.
        let (stream, read) = request(&listener, "resources/read");
        assert_eq!(read.headers["mcp-name"], "suno://audio/id");
        error(stream, "400 Bad Request", &read, -32021, "elicitation is required");
    });

    let (mut client, tools) = client::Client::connect(&url, oauth::Credentials::manual("test-token").unwrap())
        .unwrap_or_else(|error| panic!("{}", error.message()));
    assert_eq!(tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(), ["音楽", "pause"]);
    assert!(client.call("invalid-name", json!({})).unwrap_err().contains("unavailable"));
    assert!(
        client.call("音楽", json!({"track":{"count":9_007_199_254_740_992u64}})).unwrap_err().contains("header type")
    );
    let args = json!({"track":{"prompt":" hind\\\nme ", "count":7, "instrumental":false}, "optional":null});
    assert_eq!(client.call("音楽", args).unwrap()["structuredContent"]["status"], "ready");
    assert!(client.call("pause", json!({})).unwrap_err().contains("interactive input"));
    assert!(client.resource("suno://audio/id").unwrap_err().contains("interactive client capabilities"));
    server.join().unwrap();
}

#[test]
fn a_structured_discovery_error_never_opens_a_legacy_stream() {
    let (listener, url) = listener();
    let server = thread::spawn(move || {
        let (stream, init) = receive(&listener);
        assert_eq!(init.body["method"], "initialize");
        respond(stream, "404 Not Found", "text/plain", "", b"not found");
        let (stream, discover) = request(&listener, "server/discover");
        error(stream, "400 Bad Request", &discover, -32022, "No compatible MCP version");
    });
    let result = client::Client::connect(&url, oauth::Credentials::manual("").unwrap());
    assert!(matches!(result, Err(ref error) if matches!(error, client::Failure::Rpc { code: Some(-32022), .. })));
    server.join().unwrap();
}

#[test]
fn ordinary_invalid_initialize_parameters_are_reported_without_probing() {
    let (listener, url) = listener();
    let server = thread::spawn(move || {
        let (stream, init) = receive(&listener);
        assert_eq!(init.body["method"], "initialize");
        error(stream, "400 Bad Request", &init, -32602, "Client is not available for this workspace");
    });
    let result = client::Client::connect(&url, oauth::Credentials::manual("").unwrap());
    assert_eq!(
        result.err().map(client::Failure::message).as_deref(),
        Some("Client is not available for this workspace")
    );
    server.join().unwrap();
}

#[test]
fn successful_initialize_keeps_the_2025_session_and_plain_request_format() {
    let (listener, url) = listener();
    let server = thread::spawn(move || {
        let (stream, init) = receive(&listener);
        assert_eq!(init.body["method"], "initialize");
        write_value(stream, "Mcp-Session-Id: session-2025\r\n", &init, json!({"protocolVersion":"2025-03-26"}));

        for method in ["notifications/initialized", "tools/list", "tools/call"] {
            let (stream, req) = receive(&listener);
            assert_eq!(req.body["method"], method);
            assert_eq!(req.headers["mcp-session-id"], "session-2025");
            assert_eq!(req.headers["mcp-protocol-version"], "2025-03-26");
            assert!(!req.headers.contains_key("mcp-method"));
            assert!(req.body["params"].get("_meta").is_none());
            match method {
                "notifications/initialized" => respond(stream, "202 Accepted", "text/plain", "", b""),
                "tools/list" => write_value(stream, "", &req, json!({"tools":[{"name":"status"}]})),
                _ => write_value(stream, "", &req, json!({"status":"ready"})),
            }
        }
    });
    let (mut client, _) = client::Client::connect(&url, oauth::Credentials::manual("").unwrap())
        .unwrap_or_else(|error| panic!("{}", error.message()));
    assert_eq!(client.call("status", json!({})).unwrap()["status"], "ready");
    server.join().unwrap();
}
