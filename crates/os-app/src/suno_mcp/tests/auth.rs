// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use url::Url;

use super::*;

fn callback(target: &Url, state: &str, code: &str, issuer: Option<&str>) -> String {
    let mut url = target.clone();
    url.query_pairs_mut().append_pair("state", state).append_pair("code", code);
    if let Some(issuer) = issuer {
        url.query_pairs_mut().append_pair("iss", issuer);
    }
    let mut stream = TcpStream::connect(("127.0.0.1", url.port().unwrap())).unwrap();
    let to = format!("{}?{}", url.path(), url.query().unwrap());
    write!(stream, "GET {to} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", url.port().unwrap())
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn suno_panel_signs_in_by_url_with_oauth_pkce_and_bound_callback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let endpoint = format!("{base}/mcp");
    let issuer = base.clone();
    let (send_parameters, parameters) = mpsc::channel();
    let server = thread::spawn(move || {
        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "initialize");
        assert!(!req.headers.contains_key("authorization"));
        respond(
            stream,
            "401 Unauthorized",
            "application/json",
            &format!(
                "WWW-Authenticate: Bearer realm=\"Test, OAuth\", resource_metadata=\"{base}/resource\", scope=\"music read\"\r\n"
            ),
            b"{}",
        );

        let (stream, req) = receive(&listener);
        assert!(req.line.starts_with("GET /resource "));
        let resource = json!({"resource": format!("{base}/mcp"), "authorization_servers":[base], "scopes_supported":["wrong_scope"]});
        respond(stream, "200 OK", "application/json", "", resource.to_string().as_bytes());

        let (stream, req) = receive(&listener);
        assert!(req.line.starts_with("GET /.well-known/oauth-authorization-server "));
        let auth_server = json!({"issuer":base, "authorization_endpoint":format!("{base}/authorize"),
            "token_endpoint":format!("{base}/token"), "registration_endpoint":format!("{base}/register"), "code_challenge_methods_supported":["S256"]});
        respond(stream, "200 OK", "application/json", "", auth_server.to_string().as_bytes());

        let (stream, req) = receive(&listener);
        assert!(req.line.starts_with("POST /register "));
        assert_eq!(req.body["token_endpoint_auth_method"], "none");
        assert_eq!(req.body["client_name"], "Lemon Studio");
        assert_eq!(req.body["application_type"], "native");
        assert_eq!(req.body["grant_types"], json!(["authorization_code", "refresh_token"]));
        assert_eq!(req.body["scope"], "music read");
        let registered_redirect = req.body["redirect_uris"][0].as_str().unwrap().to_owned();
        respond(stream, "201 Created", "application/json", "", br#"{"client_id":"test-client"}"#);

        let (challenge, state): (String, String) = parameters.recv_timeout(Duration::from_secs(12)).unwrap();
        let (stream, req) = receive(&listener);
        assert!(req.line.starts_with("POST /token "));
        let form: BTreeMap<_, _> = url::form_urlencoded::parse(&req.bytes).into_owned().collect();
        assert_eq!(form["client_id"], "test-client");
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(form["code"], "accepted-authorization-code");
        assert_eq!(form["redirect_uri"], registered_redirect);
        assert_eq!(form["resource"], format!("{base}/mcp"));
        assert_eq!(URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())), challenge);
        assert_ne!(form["code_verifier"], state);
        respond(
            stream,
            "200 OK",
            "application/json",
            "",
            br#"{"access_token":"fixture-oauth-token","token_type":"Bearer","expires_in":900,"refresh_token":"fixture-refresh-token"}"#,
        );

        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "initialize");
        assert_eq!(req.headers["authorization"], "Bearer fixture-oauth-token");
        write_value(
            stream,
            "Mcp-Session-Id: authorized\r\n",
            &req,
            json!({"protocolVersion":"2025-11-25", "capabilities":{"tools":{}}, "serverInfo":{"name":"Test Suno OAuth","version":"1"}}),
        );
        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "notifications/initialized");
        respond(stream, "202 Accepted", "application/json", "", b"");

        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "tools/list");
        assert_eq!(req.headers["mcp-session-id"], "authorized");
        write_value(stream, "", &req, json!({"tools":[{"name":"generate_music"}]}));

        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], "tools/call");
        assert_eq!(req.headers["authorization"], "Bearer fixture-oauth-token");
        respond(stream, "401 Unauthorized", "application/json", "", b"{}");
        let original_call = req.body;

        let (stream, req) = receive(&listener);
        assert!(req.line.starts_with("POST /token "));
        assert!(!req.headers.contains_key("authorization"));
        let form: BTreeMap<_, _> = url::form_urlencoded::parse(&req.bytes).into_owned().collect();
        assert_eq!(form["grant_type"], "refresh_token");
        assert_eq!(form["refresh_token"], "fixture-refresh-token");
        assert_eq!(form["client_id"], "test-client");
        assert_eq!(form["resource"], format!("{base}/mcp"));
        respond(
            stream,
            "200 OK",
            "application/json",
            "",
            br#"{"access_token":"renewed-oauth-token","token_type":"Bearer","expires_in":900}"#,
        );

        let (stream, req) = receive(&listener);
        assert_eq!(req.body["method"], original_call["method"]);
        assert_eq!(req.body["params"], original_call["params"]);
        assert_ne!(req.body["id"], original_call["id"]);
        assert_eq!(req.headers["authorization"], "Bearer renewed-oauth-token");
        assert_eq!(req.headers["mcp-session-id"], "authorized");
        write_value(stream, "", &req, json!({"content":[{"type":"text","text":"Renewed generation"}]}));
    });
    let mut app = App::new(None);
    app.act(Action::ToggleWin(Win::Suno));
    let start_dirty = app.state.session.dirty;
    enter(&mut app, Field::Url, &endpoint);
    assert_eq!(app.state.session.dirty, start_dirty);
    app.act(Action::Suno(Act::Connect));
    wait_for(&mut app, Panel::needs_sign_in);
    app.act(Action::Suno(Act::SignIn));
    let deadline = Instant::now() + Duration::from_secs(12);
    while app.state.suno.browser.is_none() && Instant::now() < deadline {
        app.state.suno.poll();
        thread::sleep(Duration::from_millis(5));
    }
    let url = Url::parse(app.state.suno.browser.as_deref().expect(&app.state.suno.status)).unwrap();
    assert!(app.state.suno.busy && !app.state.suno.connected);
    assert_eq!(url.path(), "/authorize");
    let parameters: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(parameters["response_type"], "code");
    assert_eq!(parameters["client_id"], "test-client");
    assert_eq!(parameters["scope"], "music read");
    assert_eq!(parameters["code_challenge_method"], "S256");
    send_parameters.send((parameters["code_challenge"].clone(), parameters["state"].clone())).unwrap();
    let redirect = Url::parse(&parameters["redirect_uri"]).unwrap();
    assert!(callback(&redirect, "forged-state", "forged-code", None).starts_with("HTTP/1.1 400"));
    assert!(
        callback(&redirect, &parameters["state"], "forged-code", Some("https://other.invalid"))
            .starts_with("HTTP/1.1 400")
    );
    assert!(
        callback(&redirect, &parameters["state"], "accepted-authorization-code", Some(&issuer))
            .starts_with("HTTP/1.1 200")
    );
    wait_for(&mut app, |panel| panel.connected && panel.tools.len() == 1);
    assert_eq!(app.state.suno.status, "Signed in. One tool available.");
    assert!(!app.state.suno.can_copy_sign_in_link());
    app.act(Action::Suno(Act::Call));
    wait_for(&mut app, |panel| !panel.busy && panel.status.starts_with("Sign-in renewed"));
    assert!(app.state.suno.result.is_none());
    app.act(Action::Suno(Act::Call));
    wait_for(&mut app, |panel| panel.result.as_ref().is_some_and(|r| r.text == "Renewed generation"));
    server.join().unwrap();
}

#[test]
fn suno_keeps_the_sign_in_link_on_browser_failure_and_can_retry_oauth() {
    let (send, _commands) = mpsc::channel();
    let (events, recv) = mpsc::channel();
    let mut panel = Panel {
        worker: Some(Worker { send, recv }),
        challenge: Some(oauth::Challenge::default()),
        ..Panel::default()
    };
    events.send(Event::Browser("https://example.invalid/authorize".into())).unwrap();
    assert!(panel.poll());
    events.send(Event::BrowserFailed("Browser could not open.".into())).unwrap();
    assert!(panel.poll());
    assert_eq!(panel.status, "Browser could not open.");
    assert!(panel.can_copy_sign_in_link() && panel.busy && !panel.connected);

    events.send(Event::VerifyingSignIn).unwrap();
    assert!(panel.poll());
    assert!(!panel.can_copy_sign_in_link() && panel.busy && !panel.connected);
    events.send(Event::Connected(Err("MCP denied this account.".into()))).unwrap();
    assert!(panel.poll());
    assert_eq!(panel.status, "MCP denied this account.");
    assert!(panel.needs_sign_in() && !panel.busy && !panel.connected);
}
