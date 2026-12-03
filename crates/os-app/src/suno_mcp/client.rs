// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! A blocking MCP client used only on the panel's network worker.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use ureq::http::{HeaderMap, Uri};
use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};

const PROTOCOLS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_RPC_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TOOLS: usize = 256;
const MAX_PAGES: usize = 16;

pub(super) enum Failure {
    Authorize(super::oauth::Challenge),
    Other(String),
}

impl Failure {
    pub fn message(self) -> String {
        match self {
            Self::Authorize(_) => "The server denied access. Check the token or sign in again.".into(),
            Self::Other(error) => error,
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
    token: String,
    version: Option<String>,
    session: Option<String>,
    next_id: u64,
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
    pub fn connect(url: &str, token: &str) -> Result<(Self, Vec<Tool>), Failure> {
        let url = url.trim();
        let token = token.trim();
        let destination = uri(url)?;
        if !token.is_empty() && destination.scheme_str() != Some("https") && !loopback(&destination) {
            return Err("Use HTTPS for a server that requires an access token".into());
        }
        if token.len() > 16_384 || token.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return Err("The access token must be a single line without spaces".into());
        }
        let mut client = Self {
            agent: agent(&destination, 120, 0),
            uri: url.to_owned(),
            token: token.to_owned(),
            version: None,
            session: None,
            next_id: 1,
        };
        let (result, headers) = client.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOLS[0], "capabilities": {},
                "clientInfo": {"name": "Lemon Studio", "version": env!("CARGO_PKG_VERSION")}
            }),
        )?;
        let version = result["protocolVersion"]
            .as_str()
            .filter(|version| PROTOCOLS.contains(version))
            .ok_or("The server returned an unsupported MCP version")?;
        client.version = Some(version.to_owned());
        client.session = headers.get("mcp-session-id").and_then(|s| s.to_str().ok()).map(str::to_owned);
        client.send(&json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))?;
        let tools = client.list_tools()?;
        Ok((client, tools))
    }

    fn list_tools(&mut self) -> Result<Vec<Tool>, Failure> {
        let mut tools = Vec::new();
        let mut cursor = None::<String>;
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_PAGES {
            let params = cursor.take().map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
            let (result, _) = self.request("tools/list", params)?;
            let page: Vec<Tool> = serde_json::from_value(result["tools"].clone())
                .map_err(|_| "The server returned an invalid tool list")?;
            tools.extend(page.into_iter().filter(|tool| !tool.name.is_empty() && tool.name.len() <= 256));
            if tools.len() > MAX_TOOLS {
                return Err("The server offers too many tools".into());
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
        self.request("tools/call", json!({"name": tool, "arguments": arguments}))
            .map(|(result, _)| result)
            .map_err(Failure::message)
    }

    fn send(&self, data: &Value) -> Result<ureq::http::Response<ureq::Body>, Failure> {
        let mut request = self
            .agent
            .post(&self.uri)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(version) = &self.version {
            request = request.header("MCP-Protocol-Version", version.as_str());
        }
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session.as_str());
        }
        if !self.token.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", self.token));
        }
        let response =
            request.config().http_status_as_error(false).build().send(data.to_string()).map_err(network_error)?;
        if response.status().as_u16() == 401 {
            let header =
                response.headers().get("www-authenticate").and_then(|value| value.to_str().ok()).unwrap_or_default();
            return Err(Failure::Authorize(super::oauth::Challenge::parse(header)));
        }
        if !response.status().is_success() {
            return Err(format!("MCP server returned HTTP {}", response.status().as_u16()).into());
        }
        Ok(response)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<(Value, HeaderMap), Failure> {
        let id = self.next_id;
        self.next_id += 1;
        let response = self.send(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))?;
        let (parts, body) = response.into_parts();
        let sse =
            parts.headers.get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|v| {
                v.split(';').next().is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"))
            });
        let input = body.into_reader().take(MAX_RPC_BYTES + 1);
        let value = if sse {
            sse_response(BufReader::new(input), id)?
        } else {
            let mut bytes = Vec::new();
            input.take(MAX_RPC_BYTES + 1).read_to_end(&mut bytes).map_err(|_| "Could not read the MCP response")?;
            if bytes.len() as u64 > MAX_RPC_BYTES {
                return Err("The MCP response was too large".into());
            }
            serde_json::from_slice(&bytes).map_err(|_| "The server did not return a JSON-RPC response")?
        };
        if value["jsonrpc"] != "2.0" || value["id"].as_u64() != Some(id) {
            return Err("The server returned a response for a different request".into());
        }
        if let Some(error) = value.get("error") {
            let error = error["message"].as_str().unwrap_or("The server rejected the request");
            return Err(Failure::Other(error.chars().filter(|c| !c.is_control()).take(500).collect()));
        }
        let Value::Object(mut object) = value else { return Err("The server returned an invalid response".into()) };
        let value = object.remove("result").ok_or("The server did not return an MCP result")?;
        Ok((value, parts.headers))
    }
}

pub(super) fn network_error(error: ureq::Error) -> String {
    match error {
        ureq::Error::StatusCode(401 | 403) => "The server denied access. Check the URL and access token.".into(),
        ureq::Error::StatusCode(code) => format!("Server returned HTTP {code}"),
        ureq::Error::Timeout(_) => "The server took too long to respond".into(),
        _ => "Could not connect. Check the URL, network connection, and TLS certificate.".into(),
    }
}

fn sse_response(mut input: impl BufRead, id: u64) -> Result<Value, String> {
    let mut data = String::new();
    let mut line = String::new();
    let mut total = 0;
    loop {
        line.clear();
        let read = input.read_line(&mut line).map_err(|_| "Could not read the MCP event stream")?;
        total += read as u64;
        if total > MAX_RPC_BYTES {
            return Err("The MCP event stream was too large".into());
        }
        let field = line.trim_end_matches(['\r', '\n']);
        if field.is_empty() && !data.is_empty() {
            if let Ok(value) = serde_json::from_str::<Value>(&data) {
                if value["id"].as_u64() == Some(id) {
                    return Ok(value);
                }
            }
            data.clear();
        } else if let Some(chunk) = field.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(chunk.strip_prefix(' ').unwrap_or(chunk));
        }
        if read == 0 {
            return Err("The MCP event stream ended before the result".into());
        }
    }
}
