// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use super::*;

fn events(mut stream: TcpStream, endpoint: &str) -> TcpStream {
    write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\nevent: endpoint\ndata: {endpoint}\n\n").unwrap();
    stream
}

fn event(stream: &mut TcpStream, request: &HttpRequest, result: Value) {
    let message = json!({"jsonrpc":"2.0","id":request.body["id"],"result":result});
    write!(stream, "event: message\ndata: {message}\n\n").unwrap();
}

fn expect_old_server(listener: &TcpListener, endpoint: &str) -> TcpStream {
    let (stream, request) = receive(listener);
    assert!(request.line.starts_with("POST /sse "));
    assert_eq!(request.body["method"], "initialize");
    respond(stream, "405 Method Not Allowed", "application/json", "", b"{}");

    let (stream, request) = receive(listener);
    assert!(request.line.starts_with("POST /sse "));
    assert_eq!(request.body["method"], "server/discover");
    respond(stream, "405 Method Not Allowed", "application/json", "", b"{}");

    let (stream, request) = receive(listener);
    assert!(request.line.starts_with("GET /sse "));
    assert_eq!(request.headers["authorization"], "Bearer legacy-token");
    events(stream, endpoint)
}

#[test]
fn accepts_legacy_event_transport_and_keeps_authorization_on_origin() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/sse", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut stream = expect_old_server(&listener, "/messages?session=fixture");
        let (post, request) = receive(&listener);
        assert!(request.line.starts_with("POST /messages?session=fixture "));
        assert_eq!(request.headers["authorization"], "Bearer legacy-token");
        assert_eq!(request.body["params"]["protocolVersion"], "2024-11-05");
        respond(post, "202 Accepted", "text/plain", "", b"");
        event(&mut stream, &request, json!({"protocolVersion":"2024-11-05", "capabilities":{"tools":{}}}));

        let (post, request) = receive(&listener);
        assert_eq!(request.body["method"], "notifications/initialized");
        respond(post, "202 Accepted", "text/plain", "", b"");
        let (post, request) = receive(&listener);
        assert_eq!(request.body["method"], "tools/list");
        respond(post, "202 Accepted", "text/plain", "", b"");
        event(&mut stream, &request, json!({"tools":[{"name":"status"}]}));

        let (post, request) = receive(&listener);
        assert_eq!(request.body["params"]["name"], "status");
        assert_eq!(request.body["params"]["arguments"]["task"], "test");
        respond(post, "202 Accepted", "text/plain", "", b"");
        event(&mut stream, &request, json!({"status":"complete"}));
    });
    let credentials = oauth::Credentials::manual("legacy-token").unwrap();
    let (mut client, tools) =
        client::Client::connect(&endpoint, credentials).unwrap_or_else(|error| panic!("{}", error.message()));
    assert_eq!(tools[0].name, "status");
    assert_eq!(client.call("status", json!({"task":"test"})).unwrap()["status"], "complete");
    server.join().unwrap();
}

#[test]
fn refuses_a_cross_origin_legacy_post_endpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/sse", listener.local_addr().unwrap());
    let server = thread::spawn(move || expect_old_server(&listener, "https://other.invalid/messages"));
    match client::Client::connect(&endpoint, oauth::Credentials::manual("legacy-token").unwrap()) {
        Err(error) => assert!(error.message().contains("another origin")),
        Ok(_) => panic!("cross-origin legacy endpoint was accepted"),
    }
    server.join().unwrap();
}
