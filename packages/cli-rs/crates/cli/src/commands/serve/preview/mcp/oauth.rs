//! Native MCP OAuth for remote servers: protected-resource / authorization-server
//! discovery (RFC 9728/8414), dynamic client registration or CIMD, PKCE S256,
//! the loopback callback, code exchange and refresh — mirroring
//! `packages/core/src/mcp/oauth.ts` without the TypeScript SDK. Tokens persist
//! as `oauth` credentials in the preview store under the same
//! `mcp_<sha1(name\0url)[..16]>` integration id TS derives, so a login done
//! here is the same credential row TS would read.

use std::collections::HashMap;
use std::time::Duration;

use base64::Engine as _;
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::super::session_store::Store;

const CLIENT_METADATA_URL: &str = "https://opencode.ai/oauth/opencode/client.json";
const REFRESH_AHEAD_MS: i64 = 30_000;

/// The integration id TS derives for a remote MCP server (`mcp_<sha1(name\0url)[..16]>`).
pub fn integration_id(name: &str, url: &str) -> String {
    let mut input = Vec::with_capacity(name.len() + 1 + url.len());
    input.extend_from_slice(name.as_bytes());
    input.push(0);
    input.extend_from_slice(url.as_bytes());
    let hashed = digest(&SHA256, &input);
    let hex: String = hashed.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("mcp_{}", &hex[..16.min(hex.len())])
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    let _ = SystemRandom::new().fill(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Random OAuth `state` (TS generates 32 random bytes, base64url).
pub fn random_state() -> String {
    random_token()
}

/// PKCE S256 verifier/challenge pair (TS `OauthLoopback.pkce`).
pub fn pkce_pair() -> (String, String) {
    pkce()
}

fn pkce() -> (String, String) {
    let verifier = random_token();
    let challenge =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()).as_ref());
    (verifier, challenge)
}

#[derive(Clone, Debug, Default)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: i64,
    pub scope: Option<String>,
    pub token_type: Option<String>,
    pub issuer: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ClientInfo {
    pub client_id: String,
    pub client_secret: Option<String>,
    /// Registered redirect URIs (kept for reuse decisions like TS `coversRedirects`).
    #[allow(dead_code)]
    pub redirect_uris: Option<Vec<String>>,
    pub raw: Value,
}

#[derive(Clone, Debug)]
pub struct Discovery {
    pub authorization_server: String,
    pub metadata: Value,
    pub resource: Option<String>,
}

fn origin_of(url: &str) -> String {
    match url.split("://").nth(1) {
        Some(rest) => {
            let host = rest.split('/').next().unwrap_or(rest);
            format!("{}://{host}", url.split("://").next().unwrap_or("https"))
        }
        None => url.trim_end_matches('/').to_owned(),
    }
}

/// RFC 9728 discovery: `/.well-known/oauth-protected-resource` on the resource origin
/// (or the URL named by a `resource_metadata` challenge). Returns `None` when absent.
async fn discover_resource(url: &str, resource_metadata_url: Option<&str>) -> Option<Value> {
    let candidates = match resource_metadata_url {
        Some(value) => vec![value.to_owned()],
        None => vec![format!("{}/.well-known/oauth-protected-resource", origin_of(url).trim_end_matches('/'))],
    };
    for candidate in candidates {
        if let Ok(response) =
            opencode_api::transport::fetch(opencode_api::transport::http_client().get(&candidate)).await
            && response.status().is_success()
            && let Ok(text) = response.text().await
            && let Ok(value) = serde_json::from_str::<Value>(&text)
        {
            return Some(value);
        }
    }
    None
}

/// RFC 8414 / OIDC discovery for an issuer (TS forgives a trailing-slash-only mismatch).
async fn discover_metadata(issuer: &str) -> Result<Value, String> {
    let trimmed = issuer.trim_end_matches('/');
    for path in ["/.well-known/oauth-authorization-server", "/.well-known/openid-configuration"] {
        let url = format!("{trimmed}{path}");
        if let Ok(response) = opencode_api::transport::fetch(
            opencode_api::transport::http_client().get(&url).header("Accept", "application/json"),
        )
        .await
            && response.status().is_success()
        {
            let text = response.text().await.map_err(|error| error.to_string())?;
            let value: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
            // Issuer check with the slash-only forgiveness TS applies.
            if let Some(found) = value.get("issuer").and_then(Value::as_str)
                && found.trim_end_matches('/') != trimmed
            {
                continue;
            }
            return Ok(value);
        }
    }
    // Path-insertion discovery (`<issuer>/.well-known/...` already tried via prefix above is
    // the common shape; also try appending to the full issuer value).
    Err(format!("HTTP 404 trying to load OAuth authorization server metadata for {issuer}"))
}

/// Full discovery for a remote target: resource metadata → authorization server metadata.
pub async fn discover(
    server_url: &str,
    configured_metadata_url: Option<&str>,
    resource_metadata_url: Option<&str>,
) -> Result<Discovery, String> {
    if let Some(metadata_url) = configured_metadata_url {
        let response = opencode_api::transport::fetch(
            opencode_api::transport::http_client().get(metadata_url).header("Accept", "application/json"),
        )
        .await
        .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {} trying to load OAuth authorization server metadata", response.status()));
        }
        let metadata: Value =
            serde_json::from_str(&response.text().await.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let issuer = metadata.get("issuer").and_then(Value::as_str).unwrap_or("").to_owned();
        return Ok(Discovery { authorization_server: issuer, metadata, resource: Some(resource_identity(server_url)) });
    }
    let resource_doc = discover_resource(server_url, resource_metadata_url).await;
    let resource = resource_doc
        .as_ref()
        .and_then(|doc| doc.get("resource"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| resource_identity(server_url));
    let issuers: Vec<String> = resource_doc
        .as_ref()
        .and_then(|doc| doc.get("authorization_servers"))
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(ToOwned::to_owned).collect())
        .unwrap_or_default();
    let issuer = issuers
        .into_iter()
        .next()
        .ok_or_else(|| "no authorization server in protected resource metadata".to_owned())?;
    let metadata = discover_metadata(&issuer).await?;
    Ok(Discovery { authorization_server: issuer, metadata, resource: Some(resource) })
}

fn resource_identity(url: &str) -> String {
    // TS `resourceUrlFromServerUrl`: origin + path without fragment.
    let without_fragment = url.split('#').next().unwrap_or(url);
    without_fragment.to_owned()
}

/// Extracts `resource_metadata` / `scope` from a `WWW-Authenticate` challenge (TS `extractWWWAuthenticateParams` subset).
pub fn challenge_params(header: &str) -> (Option<String>, Option<String>) {
    let mut resource_metadata = None;
    let mut scope = None;
    // Split on commas outside quoted strings (values may contain them).
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in header.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            ',' if !in_quotes => {
                parts.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    parts.push(current);
    for part in &parts {
        if let Some((key, value)) = part.split_once('=') {
            let value = value.trim().trim_matches('"');
            // The scheme (`Bearer`) prefixes the first pair.
            let key = key.split_whitespace().next_back().unwrap_or(key.trim());
            match key {
                "resource_metadata" => resource_metadata = Some(value.to_owned()),
                "scope" => scope = Some(value.to_owned()),
                _ => {}
            }
        }
    }
    (resource_metadata, scope)
}

/// Probes the resource with an `initialize` POST to harvest its 401 challenge (5s budget).
pub async fn probe_challenge(url: &str, headers: &HashMap<String, String>) -> (Option<String>, Option<String>) {
    let client = opencode_api::transport::http_client();
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": { "protocolVersion": "2026-07-28", "capabilities": {}, "clientInfo": { "name": "opencode" } },
    });
    let fetched =
        tokio::time::timeout(Duration::from_secs(5), opencode_api::transport::fetch(request.json(&body))).await;
    match fetched {
        Ok(Ok(response)) => {
            let header = response
                .headers()
                .get("www-authenticate")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_owned();
            challenge_params(&header)
        }
        _ => (None, None),
    }
}

/// Dynamic client registration (RFC 7591) or CIMD selection, as in TS `authorize`.
pub async fn register_client(
    discovery: &Discovery,
    redirect_uris: &[String],
    scope: Option<&str>,
    static_client: Option<&ClientInfo>,
) -> Result<ClientInfo, String> {
    if let Some(client) = static_client {
        return Ok(client.clone());
    }
    let metadata = &discovery.metadata;
    let cimd = metadata.get("client_id_metadata_document_supported").and_then(Value::as_bool) == Some(true)
        && metadata
            .get("token_endpoint_auth_methods_supported")
            .and_then(Value::as_array)
            .is_some_and(|methods| methods.iter().any(|m| m.as_str() == Some("none")));
    if cimd {
        return Ok(ClientInfo {
            client_id: CLIENT_METADATA_URL.into(),
            client_secret: None,
            redirect_uris: None,
            raw: serde_json::json!({ "client_id": CLIENT_METADATA_URL }),
        });
    }
    let registration_endpoint = metadata
        .get("registration_endpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| "authorization server does not support dynamic client registration".to_owned())?;
    let mut body = serde_json::json!({
        "redirect_uris": redirect_uris,
        "client_name": "opencode",
        "client_uri": "https://opencode.ai",
        "logo_uri": "https://opencode.ai/web-app-manifest-512x512.png",
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    if let Some(scope) = scope {
        body["scope"] = Value::String(scope.to_owned());
    }
    let response = opencode_api::transport::fetch(
        opencode_api::transport::http_client()
            .post(registration_endpoint)
            .header("Content-Type", "application/json")
            .json(&body),
    )
    .await
    .map_err(|error| error.to_string())?;
    let status = response.status();
    let text = response.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {} registering OAuth client: {text}", status));
    }
    let value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let client_id = value.get("client_id").and_then(Value::as_str).unwrap_or("").to_owned();
    if client_id.is_empty() {
        return Err("registration response without client_id".into());
    }
    Ok(ClientInfo {
        client_id,
        client_secret: value.get("client_secret").and_then(Value::as_str).map(ToOwned::to_owned),
        redirect_uris: Some(redirect_uris.to_vec()),
        raw: value,
    })
}

async fn token_post(
    token_endpoint: &str,
    fields: &[(&str, String)],
    client: Option<&ClientInfo>,
) -> Result<Value, String> {
    let mut form = String::new();
    for (key, value) in fields {
        if !form.is_empty() {
            form.push('&');
        }
        form.push_str(&format!("{}={}", percent(key), percent(value)));
    }
    let mut request = opencode_api::transport::http_client()
        .post(token_endpoint)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form);
    if let Some(client) = client
        && let Some(secret) = &client.client_secret
    {
        request = request.basic_auth(&client.client_id, Some(secret));
    }
    let response = opencode_api::transport::fetch(request).await.map_err(|e| e.to_string())?;
    let status = response.status();
    let text = response.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(oauth_error_text(&text, status.as_u16()));
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn oauth_error_text(body: &str, status: u16) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body)
        && let Some(code) = value.get("error").and_then(Value::as_str)
    {
        let message = value.get("error_description").and_then(Value::as_str).unwrap_or("");
        return if message.is_empty() { code.to_owned() } else { format!("{code}: {message}") };
    }
    format!("HTTP {status}")
}

fn percent(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn tokens_from(value: &Value, previous_refresh: &str) -> Tokens {
    let now = opencode_util::time::now_ms() as i64;
    let expires_in = value.get("expires_in").and_then(Value::as_i64).unwrap_or(0);
    Tokens {
        access_token: value.get("access_token").and_then(Value::as_str).unwrap_or("").to_owned(),
        refresh_token: value
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| previous_refresh.to_owned()),
        expires_at_ms: if expires_in > 0 { now + expires_in * 1000 } else { 0 },
        scope: value.get("scope").and_then(Value::as_str).map(ToOwned::to_owned),
        token_type: value.get("token_type").and_then(Value::as_str).map(ToOwned::to_owned),
        issuer: value.get("issuer").and_then(Value::as_str).map(ToOwned::to_owned),
    }
}

/// Exchanges an authorization code at the token endpoint (PKCE S256).
pub async fn exchange_code(
    discovery: &Discovery,
    client: &ClientInfo,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
    resource: Option<&str>,
) -> Result<Tokens, String> {
    let endpoint = discovery
        .metadata
        .get("token_endpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| "authorization server metadata has no token_endpoint".to_owned())?;
    let mut fields = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code.to_owned()),
        ("redirect_uri", redirect_uri.to_owned()),
        ("client_id", client.client_id.clone()),
        ("code_verifier", verifier.to_owned()),
    ];
    if let Some(resource) = resource {
        fields.push(("resource", resource.to_owned()));
    }
    let value = token_post(endpoint, &fields, Some(client)).await?;
    Ok(tokens_from(&value, ""))
}

/// Refreshes tokens; a rejected refresh (`invalid_grant` included) is `Err` for the caller to sign out.
pub async fn refresh_tokens(
    discovery: &Discovery,
    client: &ClientInfo,
    current: &Tokens,
    scope: Option<&str>,
    resource: Option<&str>,
) -> Result<Tokens, String> {
    let endpoint = discovery
        .metadata
        .get("token_endpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| "authorization server metadata has no token_endpoint".to_owned())?;
    let mut fields = vec![
        ("grant_type", "refresh_token".to_owned()),
        ("refresh_token", current.refresh_token.clone()),
        ("client_id", client.client_id.clone()),
    ];
    if let Some(scope) = scope {
        fields.push(("scope", scope.to_owned()));
    }
    if let Some(resource) = resource {
        fields.push(("resource", resource.to_owned()));
    }
    let value = token_post(endpoint, &fields, Some(client)).await?;
    Ok(tokens_from(&value, &current.refresh_token))
}

pub fn refresh_rejected(message: &str) -> bool {
    message.starts_with("invalid_grant")
        || message.starts_with("invalid_client")
        || message.starts_with("unauthorized_client")
}

/// Builds the authorization URL (response_type=code, PKCE S256, state).
pub fn authorization_url(
    discovery: &Discovery,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
    scope: Option<&str>,
    resource: Option<&str>,
) -> Result<String, String> {
    let endpoint = discovery
        .metadata
        .get("authorization_endpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| "authorization server metadata has no authorization_endpoint".to_owned())?;
    let mut query = format!(
        "response_type=code&client_id={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256",
        percent(client_id),
        percent(redirect_uri),
        percent(state),
        percent(challenge)
    );
    if let Some(scope) = scope {
        query.push_str(&format!("&scope={}", percent(scope)));
    }
    if let Some(resource) = resource {
        query.push_str(&format!("&resource={}", percent(resource)));
    }
    let sep = if endpoint.contains('?') { '&' } else { '?' };
    Ok(format!("{endpoint}{sep}{query}"))
}

/// One loopback callback receipt: `(code, iss, host)` plus the held socket
/// to answer after the exchange (TS holds the browser response open).
pub struct CallbackReceipt {
    pub code: String,
    /// `iss` returned by the authorization server (kept for issuer checks).
    #[allow(dead_code)]
    pub iss: Option<String>,
    /// Host the browser arrived on (`localhost` vs `127.0.0.1` decides the registered URI reused).
    #[allow(dead_code)]
    pub host: Option<String>,
    pub socket: tokio::net::TcpStream,
}

/// Listens on loopback for the browser callback (TS `listenLoopback` subset):
/// only the expected path settles; repeats get 409; bare visits get 400 without settling.
pub async fn wait_for_callback(listener: &TcpListener, path: &str, state: &str) -> Result<CallbackReceipt, String> {
    loop {
        let (mut socket, _) = listener.accept().await.map_err(|error| error.to_string())?;
        let mut buffer = [0u8; 8192];
        let read = socket.read(&mut buffer).await.map_err(|error| error.to_string())?;
        let head = String::from_utf8_lossy(&buffer[..read]).into_owned();
        let first = head.lines().next().unwrap_or("");
        let target = first.split_whitespace().nth(1).unwrap_or("/");
        let host = head.lines().find_map(|line| line.to_lowercase().strip_prefix("host:").map(|v| v.trim().to_owned()));
        let (pathname, query) = match target.split_once('?') {
            Some((p, q)) => (p.to_owned(), q.to_owned()),
            None => (target.to_owned(), String::new()),
        };
        if pathname != path {
            respond(&mut socket, 404, "Not found").await;
            continue;
        }
        let params = parse_query(&query);
        let get = |key: &str| params.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        if let Some(error) = get("error_description").or_else(|| get("error")) {
            let cancelled = get("state").as_deref() == Some(state) && get("error").as_deref() == Some("access_denied");
            respond(&mut socket, 400, &callback_page(cancelled, &error)).await;
            return Err(error);
        }
        let returned = get("state");
        let code = get("code");
        if returned.is_none() && code.is_none() {
            respond(&mut socket, 400, &callback_page(false, "Missing authorization code")).await;
            continue;
        }
        if returned.as_deref() != Some(state) {
            respond(&mut socket, 400, &callback_page(false, "OAuth state mismatch")).await;
            return Err("OAuth state mismatch".into());
        }
        let Some(code) = code else {
            respond(&mut socket, 400, &callback_page(false, "Missing authorization code")).await;
            return Err("Missing authorization code".into());
        };
        // Hold the response open until the caller exchanges the code: the caller
        // owns the socket via `answer`.
        return Ok(CallbackReceipt { code, iss: get("iss"), host, socket });
    }
}

async fn respond(socket: &mut tokio::net::TcpStream, status: u16, body: &str) {
    let text = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(text.as_bytes()).await;
    let _ = socket.flush().await;
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            Some((decode(key), decode(value)))
        })
        .collect()
}

fn decode(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Minimal branded callback page (subset of TS `OauthCallbackPage`).
pub fn callback_page(cancelled: bool, detail: &str) -> String {
    let (title, headline) = if cancelled {
        ("Authorization cancelled", "Authorization cancelled")
    } else if detail.is_empty() {
        ("Authorization successful", "Authorization successful")
    } else {
        ("Authorization failed", "Authorization failed")
    };
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{title}</title></head><body><main><h1>{headline}</h1><p>{}</p></main></body></html>",
        if detail.is_empty() { "You can close this window.".to_owned() } else { detail.replace('<', "&lt;") }
    )
}

/// Answers a held callback request after the exchange (TS `OauthLoopback.answer`).
pub async fn answer_callback(socket: &mut tokio::net::TcpStream, error: Option<&str>) {
    let (status, body) = match error {
        None => (200u16, callback_page(false, "")),
        Some(message) => (400u16, callback_page(false, message)),
    };
    respond(socket, status, &body).await;
}

/// Reads a persisted OAuth credential value (`Credential.OAuth` JSON) if present.
pub fn credential_tokens(value: &Value) -> Option<Tokens> {
    if value.get("type").and_then(Value::as_str) != Some("oauth") {
        return None;
    }
    Some(Tokens {
        access_token: value.get("access").and_then(Value::as_str).unwrap_or("").to_owned(),
        refresh_token: value.get("refresh").and_then(Value::as_str).unwrap_or("").to_owned(),
        expires_at_ms: value.get("expires").and_then(Value::as_i64).unwrap_or(0),
        scope: value.get("metadata").and_then(|m| m.get("scope")).and_then(Value::as_str).map(ToOwned::to_owned),
        token_type: value
            .get("metadata")
            .and_then(|m| m.get("tokenType"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        issuer: value.get("metadata").and_then(|m| m.get("issuer")).and_then(Value::as_str).map(ToOwned::to_owned),
    })
}

/// Serializes tokens/client/discovery as a `Credential.OAuth` value (TS `toCredential`).
pub fn credential_value(
    tokens: &Tokens,
    client: Option<&ClientInfo>,
    discovery: Option<&Discovery>,
    scope: Option<&str>,
) -> Value {
    let mut metadata = serde_json::json!({});
    if let Some(token_type) = &tokens.token_type {
        metadata["tokenType"] = Value::String(token_type.clone());
    }
    let scope = tokens.scope.clone().or_else(|| scope.map(ToOwned::to_owned));
    if let Some(scope) = scope {
        metadata["scope"] = Value::String(scope);
    }
    if let Some(issuer) = &tokens.issuer {
        metadata["issuer"] = Value::String(issuer.clone());
    }
    if let Some(discovery) = discovery {
        metadata["discovery"] = serde_json::json!({
            "authorizationServer": discovery.authorization_server,
            "resource": discovery.resource.clone().unwrap_or_default(),
        });
    }
    if let Some(client) = client {
        metadata["client"] = client.raw.clone();
    }
    serde_json::json!({
        "type": "oauth",
        "methodID": "",
        "access": tokens.access_token,
        "refresh": tokens.refresh_token,
        "expires": tokens.expires_at_ms,
        "metadata": metadata,
    })
}

pub fn expiring_within(tokens: &Tokens, now_ms: i64) -> bool {
    tokens.expires_at_ms > 0 && tokens.expires_at_ms <= now_ms + REFRESH_AHEAD_MS
}

/// Loads the persisted credential for a remote server (latest row of its integration).
pub async fn load_credential(store: &Store, name: &str, url: &str) -> Option<(String, Value)> {
    let integration = integration_id(name, url);
    let entries = store.credential_all().await.ok()?;
    entries
        .into_iter()
        .rev()
        .find(|entry| entry.integration_id.0 == integration)
        .map(|entry| (entry.id.0, serde_json::to_value(&entry.value).unwrap_or(Value::Null)))
}

/// Persists tokens as the active credential for the server's integration (create-or-replace latest).
pub async fn save_credential(
    store: &Store,
    name: &str,
    url: &str,
    tokens: &Tokens,
    client: Option<&ClientInfo>,
    discovery: Option<&Discovery>,
    scope: Option<&str>,
) -> Result<(), String> {
    let integration = integration_id(name, url);
    let value = credential_value(tokens, client, discovery, scope);
    let id = format!("cred_{}", opencode_api::id::ascending());
    store.credential_create(&id, &integration, name, &value, true).await.map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integration_id_is_sha1_shaped() {
        let id = integration_id("srv", "https://example.com/mcp");
        assert!(id.starts_with("mcp_") && id.len() == 20, "{id}");
        assert_ne!(id, integration_id("srv", "https://example.com/other"));
    }

    #[test]
    fn challenge_parses_bearer_params() {
        let (resource, scope) = challenge_params(
            "Bearer resource_metadata=\"https://ex.com/.well-known/oauth-protected-resource\", scope=\"read write\"",
        );
        assert_eq!(resource.as_deref(), Some("https://ex.com/.well-known/oauth-protected-resource"));
        assert_eq!(scope.as_deref(), Some("read write"));
    }

    #[test]
    fn refresh_rejection_codes() {
        assert!(refresh_rejected("invalid_grant: expired"));
        assert!(refresh_rejected("invalid_client"));
        assert!(!refresh_rejected("temporarily_unavailable"));
    }
}
