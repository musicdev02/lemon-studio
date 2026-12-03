// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! A blocking MCP client used only on the panel's network worker.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use ureq::http::{HeaderMap, Uri};
use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};

use super::oauth::Credentials;

mod headers;

const STATELESS: &str = "2026-07-28";
const PROTOCOLS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_RPC_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TOOLS: usize = 256;
const MAX_PAGES: usize = 16;

pub(super) enum Failure {
    Authorize(super::oauth::Challenge),
    Http(u16),
    Rpc { code: Option<i64>, message: String },
    Other(String),
}

impl Failure {
    fn can_try_discovery(&self) -> bool {
        matches!(self, Self::Http(400 | 404 | 405) | Self::Rpc { code: Some(-32601 | -32020 | -32022), .. })
    }

    pub fn message(self) -> String {
        match self {
            Self::Authorize(_) => "The server denied access. Check the URL and sign in again.".into(),
            Self::Http(status) => format!("MCP server returned HTTP {status}"),
            Self::Rpc { code: Some(-32021), message } => format!(
                "This server requires interactive client capabilities Lemon Studio does not support. {message}"
            ),
            Self::Rpc { message, .. } | Self::Other(message) => message,
        }
    }
}

impl From<&str> for Failure {
    fn from(value: &str) -> Self {
        Self::Other(value.to_owned())
    }
}

impl From<String> for Failure {
    fn from(value: String) -> Self {
        Self::Other(value)
    }
}

#[derive(Deserialize)]
pub(crate) struct Tool {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    #[serde(rename = "inputSchema", default)]
    pub schema: Value,
}

pub(super) struct Client {
    agent: ureq::Agent,
    uri: String,
    credentials: Credentials,
    version: Option<String>,
    session: Option<String>,
    next_id: u64,
    tool_headers: BTreeMap<String, Vec<headers::Field>>,
    legacy_stream: Option<BufReader<ureq::BodyReader<'static>>>,
}

fn loopback(uri: &Uri) -> bool {
    let host = uri.host().unwrap_or_default().trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub(super) fn uri(value: &str) -> Result<Uri, String> {
    if value.len() > 8_192 || value.contains('#') {
        return Err("Enter a valid HTTP or HTTPS URL".into());
    }
    let uri: Uri = value.parse().map_err(|_| "Enter a valid HTTP or HTTPS URL")?;
    if !matches!(uri.scheme_str(), Some("http" | "https"))
        || uri.authority().is_none_or(|host| host.as_str().contains('@'))
    {
        return Err("Enter an HTTP or HTTPS URL without embedded credentials".into());
    }
    Ok(uri)
}

pub(super) fn agent(destination: &Uri, seconds: u64, redirects: u32) -> ureq::Agent {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let certs: Vec<_> = rustls_native_certs::load_native_certs()
        .certs
        .into_iter()
        .map(|cert| Certificate::from_der(cert.as_ref()).to_owned())
        .collect();
    let tls = TlsConfig::builder().provider(TlsProvider::Rustls).root_certs(RootCerts::new_with_certs(&certs)).build();
    let mut config = ureq::Agent::config_builder()
        .tls_config(tls)
        .user_agent(concat!("Lemon Studio/", env!("CARGO_PKG_VERSION")))
        .max_redirects(redirects)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(seconds)));
    if loopback(destination) {
        config = config.proxy(None);
    }
    config.build().into()
}

impl Client {
    pub fn connect(url: &str, credentials: Credentials) -> Result<(Self, Vec<Tool>), Failure> {
        let url = url.trim();
        let destination = uri(url)?;
        if !credentials.access.is_empty() && destination.scheme_str() != Some("https") && !loopback(&destination) {
            return Err("Use HTTPS for a server that requires sign-in".into());
        }
        let mut client = Self {
            agent: agent(&destination, 120, 0),
            uri: url.to_owned(),
            credentials,
            version: None,
            session: None,
            next_id: 1,
            tool_headers: BTreeMap::new(),
            legacy_stream: None,
        };
        let initialize = |protocol| {
            json!({
                "protocolVersion": protocol, "capabilities": {},
                "clientInfo": {"name": "Lemon Studio", "version": env!("CARGO_PKG_VERSION")}
            })
        };
        let (result, headers) = match client.request("initialize", initialize(PROTOCOLS[0])) {
            Err(initial) if initial.can_try_discovery() => {
                client.version = Some(STATELESS.into());
                match client.discover() {
                    Ok(tools) => {
                        let tools = if tools { client.list_tools()? } else { Vec::new() };
                        return Ok((client, tools));
                    }
                    Err(Failure::Http(400 | 404 | 405)) if matches!(initial, Failure::Http(400 | 404 | 405)) => {
                        client.version = None;
                        client.open_legacy_stream()?;
                        client.request("initialize", initialize(PROTOCOLS[3]))?
                    }
                    Err(error) => return Err(error),
                }
            }
            other => other?,
        };
        let version = result["protocolVersion"]
            .as_str()
            .filter(|version| PROTOCOLS.contains(version))
            .ok_or("The server returned an unsupported MCP version")?;
        client.version = Some(version.to_owned());
        client.session = headers.get("mcp-session-id").and_then(|s| s.to_str().ok()).map(str::to_owned);
        check_http(&client.send(&json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))?)?;
        let tools = client.list_tools()?;
        Ok((client, tools))
    }

    fn discover(&mut self) -> Result<bool, Failure> {
        let (result, _) = self.request("server/discover", json!({}))?;
        if !result["supportedVersions"].as_array().is_some_and(|versions| versions.iter().any(|v| v == STATELESS)) {
            return Err("The server returned an unsupported MCP version".into());
        }
        let capabilities = result["capabilities"].as_object().ok_or("The server returned invalid MCP capabilities")?;
        Ok(capabilities.contains_key("tools"))
    }

    fn stateless(&self) -> bool {
        self.version.as_deref() == Some(STATELESS)
    }

    fn open_legacy_stream(&mut self) -> Result<(), Failure> {
        let mut request = self.agent.get(&self.uri).header("Accept", "text/event-stream");
        if !self.credentials.access.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", self.credentials.access));
        }
        let response = request
            .config()
            .http_status_as_error(false)
            .timeout_global(None)
            .timeout_recv_response(Some(Duration::from_secs(15)))
            .timeout_per_read(Some(Duration::from_secs(35)))
            .build()
            .call()
            .map_err(network_error)?;
        check_http(&response)?;
        if !is_sse(response.headers()) {
            return Err("The server does not support either MCP HTTP transport at this URL".into());
        }
        let mut stream = BufReader::new(response.into_body().into_reader());
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut total = 0;
        loop {
            let (kind, data) = next_event(&mut stream, &mut total, deadline)?;
            if kind != "endpoint" {
                continue;
            }
            let server = url::Url::parse(&self.uri).map_err(|_| "The MCP server URL is invalid")?;
            let post = server.join(data.trim()).map_err(|_| "The MCP server sent an invalid event endpoint")?;
            if post.origin() != server.origin()
                || !post.username().is_empty()
                || post.password().is_some()
                || post.fragment().is_some()
            {
                return Err("The MCP server advertised an event endpoint on another origin".into());
            }
            self.uri = post.to_string();
            self.legacy_stream = Some(stream);
            return Ok(());
        }
    }

    fn list_tools(&mut self) -> Result<Vec<Tool>, Failure> {
        let mut tools = Vec::new();
        let mut cursor = None::<String>;
        let mut seen = BTreeSet::new();
        let mut count = 0;
        for _ in 0..MAX_PAGES {
            let params = cursor.take().map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
            let (result, _) = self.request("tools/list", params)?;
            let page: Vec<Tool> = serde_json::from_value(result["tools"].clone())
                .map_err(|_| "The server returned an invalid tool list")?;
            count += page.len();
            if count > MAX_TOOLS {
                return Err("The server offers too many tools".into());
            }
            for tool in page.into_iter().filter(|tool| !tool.name.is_empty() && tool.name.len() <= 256) {
                if self.stateless() {
                    if self.tool_headers.contains_key(&tool.name) {
                        continue;
                    }
                    let Ok(fields) = headers::fields(&tool.schema) else {
                        // A malformed annotation invalidates this definition, not the other tools on the page.
                        eprintln!("MCP tool {:?} has invalid x-mcp-header annotations", tool.name);
                        continue;
                    };
                    self.tool_headers.insert(tool.name.clone(), fields);
                }
                tools.push(tool);
            }
            let Some(next) = result["nextCursor"].as_str().filter(|next| !next.is_empty()) else { return Ok(tools) };
            if next.len() > 4_096 || !seen.insert(next.to_owned()) {
                return Err("The server returned an invalid tool-list cursor".into());
            }
            cursor = Some(next.to_owned());
        }
        Err("The server returned too many tool-list pages".into())
    }

    pub fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        if self.stateless() && !self.tool_headers.contains_key(tool) {
            return Err("This tool is unavailable from the server's current list".into());
        }
        self.request("tools/call", json!({"name": tool, "arguments": arguments}))
            .map(|(result, _)| result)
            .map_err(Failure::message)
    }

    pub fn resource(&mut self, uri: &str) -> Result<Value, String> {
        self.request("resources/read", json!({"uri": uri})).map(|(result, _)| result).map_err(Failure::message)
    }

    fn send(&mut self, data: &Value) -> Result<ureq::http::Response<ureq::Body>, Failure> {
        let refreshed = self.credentials.refresh_if_due()?;
        match self.send_once(data) {
            Err(error @ Failure::Authorize(_)) if !refreshed => {
                if !self.credentials.refresh()? {
                    return Err(error);
                }
                if data["method"] == "tools/call" {
                    return Err("Sign-in renewed. Run the tool again when ready.".into());
                }
                self.send_once(data)
            }
            result => result,
        }
    }

    fn send_once(&self, data: &Value) -> Result<ureq::http::Response<ureq::Body>, Failure> {
        let mut request = self
            .agent
            .post(&self.uri)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(version) = &self.version {
            request = request.header("MCP-Protocol-Version", version.as_str());
        }
        if self.stateless() {
            let method = data["method"].as_str().ok_or("The MCP request is missing its method")?;
            let params = &data["params"];
            request = request.header("Mcp-Method", method);
            let name = match method {
                "tools/call" | "prompts/get" => params["name"].as_str(),
                "resources/read" => params["uri"].as_str(),
                _ => None,
            };
            if let Some(name) = name {
                request = request.header("Mcp-Name", headers::encode(name));
                if method == "tools/call" && let Some(fields) = self.tool_headers.get(name) {
                    for field in fields {
                        if let Some(value) = field.value(&params["arguments"])? {
                            request = request.header(field.name.clone(), value);
                        }
                    }
                }
            }
        }
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session.as_str());
        }
        if !self.credentials.access.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", self.credentials.access));
        }
        let response =
            request.config().http_status_as_error(false).build().send(data.to_string()).map_err(network_error)?;
        check_authorization(&response)?;
        Ok(response)
    }

    fn request(&mut self, method: &str, mut params: Value) -> Result<(Value, HeaderMap), Failure> {
        let id = self.next_id;
        self.next_id += 1;
        if self.stateless() {
            params["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion": STATELESS,
                "io.modelcontextprotocol/clientInfo": {"name": "Lemon Studio", "version": env!("CARGO_PKG_VERSION")},
                "io.modelcontextprotocol/clientCapabilities": {}
            });
        }
        let response = self.send(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))?;
        let (parts, body) = response.into_parts();
        if !parts.status.is_success() {
            let status = parts.status.as_u16();
            if matches!(status, 400 | 404 | 405) {
                // Modern HTTP compatibility errors may carry a JSON-RPC error in a non-2xx response.
                if let Ok(value) = read_json(body) && let Some(error) = rpc_error(&value, id) {
                    return Err(error);
                }
            }
            return Err(Failure::Http(status));
        }
        let value = if let Some(stream) = &mut self.legacy_stream {
            sse_response(stream, id)?
        } else if is_sse(&parts.headers) {
            sse_response(&mut BufReader::new(body.into_reader()), id)?
        } else {
            read_json(body)?
        };
        if value["jsonrpc"] != "2.0" || value["id"].as_u64() != Some(id) {
            return Err("The server returned a response for a different request".into());
        }
        if let Some(error) = rpc_error(&value, id) {
            return Err(error);
        }
        let Value::Object(mut object) = value else { return Err("The server returned an invalid response".into()) };
        let value = object.remove("result").ok_or("The server did not return an MCP result")?;
        if self.stateless() {
            let result = value.as_object().ok_or("The server returned an invalid MCP result")?;
            match result.get("resultType") {
                Some(kind) if kind == "input_required" => return Err(
                    "The server requested additional interactive input. Lemon Studio cannot continue this request.".into()
                ),
                Some(kind) if kind != "complete" => return Err("The server returned an unsupported MCP result type".into()),
                _ => {}
            }
        }
        Ok((value, parts.headers))
    }
}

fn read_json(body: ureq::Body) -> Result<Value, Failure> {
    let mut bytes = Vec::new();
    body.into_reader()
        .take(MAX_RPC_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read the MCP response")?;
    if bytes.len() as u64 > MAX_RPC_BYTES {
        return Err("The MCP response was too large".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "The server did not return a JSON-RPC response".into())
}

fn rpc_error(value: &Value, id: u64) -> Option<Failure> {
    if value["jsonrpc"] != "2.0" || value["id"].as_u64() != Some(id) {
        return None;
    }
    let error = value.get("error")?;
    let message = error["message"].as_str().unwrap_or("The server rejected the request");
    Some(Failure::Rpc { code: error["code"].as_i64(), message: message.chars().filter(|c| !c.is_control()).take(500).collect() })
}

fn check_authorization(response: &ureq::http::Response<ureq::Body>) -> Result<(), Failure> {
    if response.status().as_u16() == 401 {
        let header = response
            .headers()
            .get_all("www-authenticate")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find(|header| header.split_whitespace().next().is_some_and(|scheme| scheme.eq_ignore_ascii_case("Bearer")))
            .unwrap_or_default();
        return Err(Failure::Authorize(super::oauth::Challenge::parse(header)));
    }
    Ok(())
}

fn check_http(response: &ureq::http::Response<ureq::Body>) -> Result<(), Failure> {
    check_authorization(response)?;
    if !response.status().is_success() {
        return Err(Failure::Http(response.status().as_u16()));
    }
    Ok(())
}

fn is_sse(headers: &HeaderMap) -> bool {
    headers.get("content-type").and_then(|value| value.to_str().ok()).is_some_and(|value| {
        value.split(';').next().is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
    })
}

pub(super) fn network_error(error: ureq::Error) -> String {
    match error {
        ureq::Error::StatusCode(401 | 403) => "The server denied access. Check the URL and your account permissions.".into(),
        ureq::Error::StatusCode(code) => format!("Server returned HTTP {code}"),
        ureq::Error::Timeout(_) => "The server took too long to respond".into(),
        _ => "Could not connect. Check the URL, network connection, and TLS certificate.".into(),
    }
}

fn sse_response(input: &mut impl BufRead, id: u64) -> Result<Value, String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut total = 0;
    loop {
        let (_, data) = next_event(input, &mut total, deadline)?;
        if let Ok(value) = serde_json::from_str::<Value>(&data) {
            if value["id"].as_u64() == Some(id) {
                return Ok(value);
            }
        }
    }
}

fn next_event(input: &mut impl BufRead, total: &mut u64, deadline: Instant) -> Result<(String, String), String> {
    let mut kind = String::new();
    let mut data = String::new();
    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        let read = (&mut *input)
            .take(MAX_RPC_BYTES - *total + 1)
            .read_line(&mut line)
            .map_err(|_| "Could not read the MCP event stream")?;
        *total += read as u64;
        if *total > MAX_RPC_BYTES {
            return Err("The MCP event stream was too large".into());
        }
        if read == 0 {
            return Err("The MCP event stream ended before the result".into());
        }
        let field = line.trim_end_matches(['\r', '\n']);
        if field.is_empty() && !data.is_empty() {
            return Ok((kind, data));
        } else if field.is_empty() {
            kind.clear();
        } else if let Some(event) = field.strip_prefix("event:") {
            kind = event.trim().to_owned();
        } else if let Some(chunk) = field.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(chunk.strip_prefix(' ').unwrap_or(chunk));
        }
    }
    Err("The MCP event stream took too long to respond".into())
}
