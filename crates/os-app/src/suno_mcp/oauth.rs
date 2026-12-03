// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! Browser-based OAuth for a user-selected MCP resource. A loopback redirect keeps the code and bearer token out of the UI.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use super::client;

const CALLBACK: &str = "/suno-mcp/oauth/callback";
const CALLBACK_PORT: u16 = 53682;
const CLIENT_DOCUMENT: &str =
    "https://raw.githubusercontent.com/tomasedisonn80/LM-STUDIO/refs/heads/codex-dex/tools/package/mcp-client.json";
const MAX_METADATA: u64 = 256 * 1024;

pub(super) struct Credentials {
    pub access: String,
    renewal: Option<Renewal>,
}

struct Renewal {
    endpoint: Url,
    resource: Url,
    client_id: String,
    refresh_token: String,
    refresh_at: Option<Instant>,
}

impl Credentials {
    pub fn anonymous() -> Self {
        Self { access: String::new(), renewal: None }
    }

    #[cfg(test)]
    pub fn manual(token: &str) -> Result<Self, String> {
        let access = token.trim();
        if access.len() > 16_384 || access.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return Err("The access token must be a single line without spaces".into());
        }
        Ok(Self { access: access.to_owned(), renewal: None })
    }

    pub fn refresh_if_due(&mut self) -> Result<bool, String> {
        let due = self.renewal.as_ref().and_then(|renewal| renewal.refresh_at).is_some_and(|at| at <= Instant::now());
        if due { self.refresh() } else { Ok(false) }
    }

    pub fn refresh(&mut self) -> Result<bool, String> {
        let Some(renewal) = &mut self.renewal else { return Ok(false) };
        let form = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("grant_type", "refresh_token"),
                ("client_id", renewal.client_id.as_str()),
                ("refresh_token", renewal.refresh_token.as_str()),
                ("resource", renewal.resource.as_str()),
            ])
            .finish();
        let token = post(&renewal.endpoint, "application/x-www-form-urlencoded", form).map_err(|error| {
            format!("Could not refresh sign-in. {error}. Disconnect and sign in again if the problem persists.")
        })?;
        self.access = access_token(&token)?;
        if let Some(refresh_token) = refresh_token(&token) {
            renewal.refresh_token = refresh_token.to_owned();
        }
        renewal.refresh_at = refresh_at(&token);
        Ok(true)
    }
}

fn access_token(response: &Value) -> Result<String, String> {
    if !response["token_type"].as_str().is_some_and(|kind| kind.eq_ignore_ascii_case("bearer")) {
        return Err("The OAuth provider did not return a Bearer token".into());
    }
    response["access_token"]
        .as_str()
        .filter(|token| !token.is_empty() && token.len() <= 16_384 && token.bytes().all(|byte| byte.is_ascii_graphic()))
        .map(str::to_owned)
        .ok_or_else(|| "The OAuth provider did not return a valid access token".into())
}

fn refresh_token(response: &Value) -> Option<&str> {
    response["refresh_token"].as_str().filter(|token| !token.is_empty() && token.len() <= 16_384)
}

fn refresh_at(response: &Value) -> Option<Instant> {
    let seconds = response["expires_in"].as_u64()?;
    let early = (seconds / 5).min(30);
    Instant::now().checked_add(Duration::from_secs(seconds - early))
}

#[derive(Clone, Default)]
pub(super) struct Challenge {
    metadata: Option<String>,
    scope: Option<String>,
}

impl Challenge {
    pub fn parse(header: &str) -> Self {
        let header = header.trim_start();
        let Some((scheme, fields)) = header.split_once(char::is_whitespace) else { return Self::default() };
        if !scheme.eq_ignore_ascii_case("bearer") {
            return Self::default();
        }
        let mut challenge = Self::default();
        let mut fields = fields.trim();
        while let Some((key, rest)) = fields.split_once('=') {
            let rest = rest.trim_start();
            let (value, remaining) = if let Some(quoted) = rest.strip_prefix('"') {
                let Some(index) = closing_quote(quoted) else { break };
                (&quoted[..index], &quoted[index + 1..])
            } else {
                rest.split_once(',').unwrap_or((rest, ""))
            };
            let value = value.trim();
            if !value.contains('\\') && value.len() < 8_192 {
                match key.trim() {
                    "resource_metadata" => challenge.metadata = Some(value.to_owned()),
                    "scope" => challenge.scope = Some(value.to_owned()),
                    _ => {}
                }
            }
            fields = remaining.trim().trim_start_matches(',').trim_start();
        }
        challenge
    }
}

fn closing_quote(s: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            return Some(index);
        }
    }
    None
}

fn loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    })
}

fn auth_url(value: &str, allow_loopback: bool) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| "The server advertised an invalid OAuth URL")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || allow_loopback && url.scheme() == "http" && loopback(&url))
    {
        return Err("The OAuth provider must use HTTPS".into());
    }
    Ok(url)
}

fn response(response: ureq::http::Response<ureq::Body>) -> Result<Value, String> {
    if !response.status().is_success() {
        return Err(format!("OAuth server returned HTTP {}", response.status().as_u16()));
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_METADATA + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read the OAuth response")?;
    if bytes.len() as u64 > MAX_METADATA {
        return Err("The OAuth response was too large".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "The OAuth server returned invalid JSON".into())
}

fn get(url: &Url) -> Result<Value, String> {
    let uri = client::uri(url.as_str())?;
    let reply = client::agent(&uri, 20, 0)
        .get(url.as_str())
        .header("Accept", "application/json")
        .call()
        .map_err(client::network_error)?;
    response(reply)
}

fn post(url: &Url, mime: &str, data: String) -> Result<Value, String> {
    let uri = client::uri(url.as_str())?;
    let reply = client::agent(&uri, 25, 0)
        .post(url.as_str())
        .header("Accept", "application/json")
        .header("Content-Type", mime)
        .send(data)
        .map_err(client::network_error)?;
    response(reply)
}

fn normalized_path(url: &Url) -> &str {
    url.path().trim_end_matches('/')
}

fn metadata_url(url: &Url, path: &str) -> Url {
    let mut endpoint = url.clone();
    endpoint.set_path(path);
    endpoint.set_query(None);
    endpoint
}

fn resource_metadata(resource: &Url, challenge: &Challenge, local: bool) -> Result<Value, String> {
    if let Some(url) = &challenge.metadata {
        return get(&auth_url(url, local)?);
    }
    let path = format!("/.well-known/oauth-protected-resource{}", normalized_path(resource));
    get(&metadata_url(resource, &path))
        .or_else(|_| get(&metadata_url(resource, "/.well-known/oauth-protected-resource")))
        .map_err(|_| "The MCP server did not provide OAuth resource metadata".into())
}

fn issuer_metadata(
    issuer: &Url,
    require_registration: bool,
    mut fetch: impl FnMut(&Url) -> Result<Value, String>,
) -> Result<Value, String> {
    let path = normalized_path(issuer);
    let standard = [
        format!("/.well-known/oauth-authorization-server{path}"),
        format!("/.well-known/openid-configuration{path}"),
        format!("{path}/.well-known/openid-configuration"),
    ];
    // Suno publishes its registration metadata beneath the issuer's OAuth path.
    let suno_discovery = (require_registration && !path.is_empty())
        .then(|| format!("{path}/.well-known/oauth-authorization-server"));
    let endpoints = suno_discovery.into_iter().chain(standard);
    let mut found_issuer = false;
    for endpoint in endpoints {
        if let Ok(value) = fetch(&metadata_url(issuer, &endpoint)) {
            if value["issuer"].as_str().and_then(|s| Url::parse(s).ok()).is_some_and(|id| &id == issuer) {
                found_issuer = true;
                if !require_registration || value["registration_endpoint"].as_str().is_some_and(|url| !url.is_empty()) {
                    return Ok(value);
                }
            }
        }
    }
    if found_issuer && require_registration {
        return Err("Suno did not provide a client registration endpoint. Try signing in again later.".into());
    }
    Err("The OAuth provider did not publish matching authorization metadata".into())
}

fn random_value() -> Result<String, String> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| "Could not create an OAuth verification code")?;
    Ok(URL_SAFE_NO_PAD.encode(random))
}

fn list(value: &Value) -> Vec<&str> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

fn is_hosted_suno(resource: &Url) -> bool {
    resource.host_str() == Some("api.suno.com") && normalized_path(resource) == "/mcp"
}

pub(super) fn sign_in(
    endpoint: &str,
    challenge: Challenge,
    open_browser: impl FnOnce(String) -> bool,
    mut cancelled: impl FnMut() -> bool,
) -> Result<Credentials, String> {
    let resource = auth_url(endpoint, true)?;
    let local = loopback(&resource);
    let discovery = resource_metadata(&resource, &challenge, local)?;
    let resource_id = auth_url(discovery["resource"].as_str().ok_or("The OAuth resource has no identifier")?, local)?;
    let path = normalized_path(&resource_id);
    if resource_id.origin() != resource.origin()
        || path != normalized_path(&resource) && !resource.path().starts_with(&format!("{path}/"))
        || resource_id.query().is_some() && resource_id.query() != resource.query()
    {
        return Err("The OAuth metadata describes a different MCP resource".into());
    }
    let issuer = list(&discovery["authorization_servers"])
        .into_iter()
        .next()
        .ok_or("The MCP server did not name an OAuth provider")?;
    let issuer = auth_url(issuer, local)?;
    // The hosted Suno service rejected URL-based client IDs. Obtain a public client ID from its registration endpoint.
    let require_registration = is_hosted_suno(&resource);
    let oauth = issuer_metadata(&issuer, require_registration, get)?;
    if !list(&oauth["code_challenge_methods_supported"]).contains(&"S256") {
        return Err("The OAuth provider does not advertise PKCE with S256".into());
    }
    let mut authorize =
        auth_url(oauth["authorization_endpoint"].as_str().ok_or("The OAuth provider has no sign-in endpoint")?, local)?;
    let exchange =
        auth_url(oauth["token_endpoint"].as_str().ok_or("The OAuth provider has no token endpoint")?, local)?;
    let register = oauth["registration_endpoint"].as_str().map(|url| auth_url(url, local)).transpose()?;
    let metadata_client = !require_registration && oauth["client_id_metadata_document_supported"] == true;
    if register.is_none() && !metadata_client {
        return Err("This provider does not support browser sign-in for Lemon Studio.".into());
    }
    let port = if metadata_client { CALLBACK_PORT } else { 0 };
    let listener =
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|_| "Could not open the local sign-in callback")?;
    listener.set_nonblocking(true).map_err(|_| "Could not configure the local sign-in callback")?;
    let port = listener.local_addr().map_err(|_| "Could not read the local sign-in port")?.port();
    let redirect = format!("http://127.0.0.1:{port}{CALLBACK}");
    let offered = list(&discovery["scopes_supported"]);
    let scope = challenge.scope.or_else(|| (!offered.is_empty()).then(|| offered.join(" ")));
    let client_id = if metadata_client {
        CLIENT_DOCUMENT.to_owned()
    } else if let Some(register) = register {
        let supported_grants = list(&oauth["grant_types_supported"]);
        let mut grant_types = vec!["authorization_code"];
        if supported_grants.is_empty() || supported_grants.contains(&"refresh_token") {
            grant_types.push("refresh_token");
        }
        let mut request = json!({
            "client_name":"Lemon Studio", "redirect_uris":[redirect], "application_type":"native",
            "grant_types":grant_types, "response_types":["code"], "token_endpoint_auth_method":"none"
        });
        if let Some(scope) = &scope {
            request["scope"] = scope.as_str().into();
        }
        let registration = post(&register, "application/json", request.to_string())
            .map_err(|error| format!("OAuth client registration failed. {error}"))?;
        registration["client_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("The OAuth provider did not register the client")?
            .to_owned()
    } else {
        return Err("The OAuth provider does not support registering this client".into());
    };
    let verifier = random_value()?;
    let state = random_value()?;
    let code_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    {
        let mut query = authorize.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("state", &state)
            .append_pair("code_challenge", &code_challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", resource_id.as_str());
        if let Some(scope) = &scope {
            query.append_pair("scope", scope);
        }
    }
    if cancelled() || !open_browser(authorize.into()) {
        return Err("Sign-in was cancelled".into());
    }
    let code = receive_code(listener, port, &state, &issuer, &mut cancelled)?;
    let form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "authorization_code"),
            ("client_id", client_id.as_str()),
            ("code", code.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("code_verifier", verifier.as_str()),
            ("resource", resource_id.as_str()),
        ])
        .finish();
    let token = post(&exchange, "application/x-www-form-urlencoded", form)?;
    let access = access_token(&token)?;
    let renewal = refresh_token(&token).map(|refresh_token| Renewal {
        endpoint: exchange,
        resource: resource_id,
        client_id,
        refresh_token: refresh_token.to_owned(),
        refresh_at: refresh_at(&token),
    });
    Ok(Credentials { access, renewal })
}

fn receive_code(
    listener: TcpListener,
    port: u16,
    state: &str,
    issuer: &Url,
    cancelled: &mut impl FnMut() -> bool,
) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(240);
    let origin = format!("http://127.0.0.1:{port}");
    while !cancelled() && Instant::now() < deadline {
        let (mut stream, _) = match listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(_) => return Err("The local sign-in callback stopped accepting connections".into()),
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let Some(target) = callback_request(&mut stream, port) else {
            callback_response(&mut stream, false);
            continue;
        };
        let Ok(callback) = Url::parse(&format!("{origin}{target}")) else {
            callback_response(&mut stream, false);
            continue;
        };
        let states: Vec<_> =
            callback.query_pairs().filter_map(|(key, value)| (key == "state").then_some(value)).collect();
        if callback.path() != CALLBACK || states.len() != 1 || states[0] != state {
            callback_response(&mut stream, false);
            continue;
        }
        let mut issuers = callback.query_pairs().filter_map(|(key, value)| (key == "iss").then_some(value));
        if let Some(advertised) = issuers.next() {
            if issuers.next().is_some() || Url::parse(&advertised).ok().as_ref() != Some(issuer) {
                callback_response(&mut stream, false);
                continue;
            }
        }
        if callback.query_pairs().any(|(key, _)| key == "error") {
            callback_response(&mut stream, false);
            return Err("The provider cancelled or denied sign-in".into());
        }
        let mut codes =
            callback.query_pairs().filter_map(|(key, value)| (key == "code" && !value.is_empty()).then_some(value));
        if let Some(code) = codes.next().filter(|_| codes.next().is_none()) {
            callback_response(&mut stream, true);
            return Ok(code.into_owned());
        }
        callback_response(&mut stream, false);
    }
    Err("Sign-in ended before the browser returned an authorization code".into())
}

fn callback_request(stream: &mut TcpStream, port: u16) -> Option<String> {
    let mut reader = BufReader::new(stream.take(8_193));
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let target = line.strip_prefix("GET ")?.split_whitespace().next()?.to_owned();
    if !target.starts_with(CALLBACK) {
        return None;
    }
    let expected = format!("127.0.0.1:{port}");
    let mut valid_host = false;
    for _ in 0..40 {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line.trim().is_empty() {
            return valid_host.then_some(target);
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("host") {
                valid_host = value.trim() == expected;
            }
        }
    }
    None
}

fn callback_response(stream: &mut TcpStream, ok: bool) {
    let (code, body) = if ok {
        ("200 OK", "Authorization received. Return to Lemon Studio to verify the connection.")
    } else {
        ("400 Bad Request", "Sign-in did not complete. Check Lemon Studio for details.")
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suno_requires_registration_from_its_matching_issuer_document() {
        let resource = Url::parse("https://api.suno.com/mcp").unwrap();
        let issuer = Url::parse("https://studio-api-prod.suno.com/api/v2/external/oauth").unwrap();
        let register = format!("{issuer}/register/");
        assert!(is_hosted_suno(&resource));
        assert!(!is_hosted_suno(&Url::parse("https://api.suno.com.example/mcp").unwrap()));

        let mut paths = Vec::new();
        let result = issuer_metadata(&issuer, true, |url| {
            paths.push(url.path().to_owned());
            Ok(match url.path() {
                "/api/v2/external/oauth/.well-known/oauth-authorization-server" => {
                    json!({"issuer": "https://different.example", "registration_endpoint": "https://different.example/register"})
                }
                "/.well-known/oauth-authorization-server/api/v2/external/oauth" => {
                    json!({"issuer": issuer.as_str(), "client_id_metadata_document_supported": true})
                }
                "/.well-known/openid-configuration/api/v2/external/oauth" => {
                    json!({"issuer": issuer.as_str(), "registration_endpoint": register,
                        "client_id_metadata_document_supported": true})
                }
                unexpected => panic!("unexpected discovery request {unexpected}"),
            })
        })
        .unwrap();
        assert_eq!(paths.len(), 3);
        assert_eq!(result["registration_endpoint"], register);
    }

    #[test]
    fn suno_explains_missing_registration_instead_of_sending_a_client_url() {
        let issuer = Url::parse("https://studio-api-prod.suno.com/api/v2/external/oauth").unwrap();
        let only_document = |_: &Url| {
            Ok(json!({"issuer": issuer.as_str(), "client_id_metadata_document_supported": true}))
        };
        assert!(issuer_metadata(&issuer, true, only_document).unwrap_err().contains("client registration endpoint"));
        assert_eq!(issuer_metadata(&issuer, false, only_document).unwrap()["client_id_metadata_document_supported"], true);
    }
}
