//! The OpenTunnel hosted API: tunnel creation, certificate binding/reading,
//! and removal, with the SDK's retry policy. Endpoints and payloads mirror
//! `@opentunnel/protocol` 0.6.2 (`/api/tunnel`, `POST|GET
//! /api/tunnel/:id/certificate`, `DELETE /api/tunnel/:id`).

use std::time::Duration;

use serde::Deserialize;

/// How the SDK identifies itself (`opentunnel-sdk/<version>`).
pub const USER_AGENT: &str = "opentunnel-sdk/0.6.2";

/// The certificate state reported by the API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CertState {
    Challenge { token: String, key: String },
    Issuing,
    Ready { certificate: String, chain: String, expiry: String },
    Failed { reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{message}: {detail}")]
    Api { message: String, detail: String },
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl Error {
    pub fn message(text: impl Into<String>) -> Self {
        Error::Message(text.into())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn retryable_status(status: u16, idempotent: bool) -> bool {
    if idempotent {
        status == 429 || (500..=599).contains(&status)
    } else {
        matches!(status, 429 | 503 | 521 | 522 | 523 | 525)
    }
}

fn retry_delay(attempt: u32, retry_after: Option<&str>) -> Duration {
    if let Some(seconds) = retry_after.and_then(|value| value.trim().parse::<u64>().ok()) {
        return Duration::from_millis((seconds * 1000).min(8_000));
    }
    let delay = 250u64.saturating_mul(1u64 << attempt.min(16)).min(8_000);
    let half = delay / 2;
    let jitter = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0))
        % half.max(1);
    Duration::from_millis(half + jitter)
}

fn cloudflare_reason(status: u16) -> Option<&'static str> {
    Some(match status {
        520 => "the server returned an unknown error",
        521 => "the server refused the connection",
        522 => "the connection to the server timed out",
        523 => "the server is unreachable",
        524 => "the server did not answer in time",
        525 => "the SSL handshake with the server failed",
        526 => "the server's certificate is invalid",
        527 => "the connection to the server failed",
        _ => return None,
    })
}

fn status_message(status: u16, body: &str) -> String {
    if let Some(reason) = cloudflare_reason(status) {
        return format!("Cloudflare {status}: {reason}");
    }
    let trimmed = body.trim();
    if trimmed.is_empty() { format!("HTTP {status}") } else { trimmed.chars().take(200).collect() }
}

async fn send(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
    idempotent: bool,
) -> Result<(u16, String, Option<String>)> {
    let client = opencode_api::transport::http_client();
    let mut last: Option<Error> = None;
    for attempt in 0..=6u32 {
        let mut request = match method {
            "GET" => client.get(url),
            "POST" => client.post(url),
            "DELETE" => client.delete(url),
            _ => client.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET), url),
        };
        request = request.header(reqwest::header::USER_AGENT, USER_AGENT);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        if let Some(body) = &body {
            request = request.json(body);
        }
        match opencode_api::transport::fetch(request).await {
            Ok(response) => {
                let status = response.status().as_u16();
                let retry_after = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .map(ToOwned::to_owned);
                let text = response.text().await.unwrap_or_default();
                if attempt < 6 && retryable_status(status, idempotent) {
                    tokio::time::sleep(retry_delay(attempt, retry_after.as_deref())).await;
                    continue;
                }
                return Ok((status, text, retry_after));
            }
            Err(error) => {
                // Transport failures are retryable for idempotent requests, and for
                // one-shot requests only when the request cannot have reached the API
                // (connection errors); reqwest does not distinguish, so retry both but
                // keep the last error.
                last = Some(Error::Message(error.to_string()));
                if attempt < 6 {
                    tokio::time::sleep(retry_delay(attempt, None)).await;
                    continue;
                }
                return Err(last.unwrap());
            }
        }
    }
    Err(last.unwrap_or_else(|| Error::message("request failed")))
}

fn api_error(status: u16, body: &str) -> Error {
    // Effect's HttpApi error bodies carry `_tag` and `message`; prefer those.
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body)
        && let (Some(tag), Some(message)) = (
            value.get("_tag").and_then(serde_json::Value::as_str),
            value.get("message").and_then(serde_json::Value::as_str),
        )
    {
        return Error::Api { message: tag.to_owned(), detail: message.to_owned() };
    }
    Error::Message(status_message(status, body))
}

#[derive(Deserialize)]
struct Created {
    tunnel: CreatedTunnel,
    token: String,
}

#[derive(Deserialize)]
struct CreatedTunnel {
    id: String,
    hostname: String,
}

/// `POST /api/tunnel` → `{ tunnel: { id, hostname }, token }`.
pub async fn create_tunnel(api_base: &str) -> Result<(String, String, String)> {
    let url = format!("{}/api/tunnel", api_base.trim_end_matches('/'));
    let (status, text, _) = send("POST", &url, None, Some(serde_json::json!({})), false).await?;
    if !(200..300).contains(&status) {
        return Err(api_error(status, &text));
    }
    let created: Created = serde_json::from_str(&text).map_err(|error| Error::message(error.to_string()))?;
    Ok((created.tunnel.id, created.tunnel.hostname, created.token))
}

#[derive(Deserialize)]
struct CertInfo {
    state: CertStateWire,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum CertStateWire {
    Challenge { token: String, key: String },
    Issuing,
    Ready { certificate: String, chain: String, expiry: String },
    Failed { reason: String },
}

fn into_state(wire: CertStateWire) -> CertState {
    match wire {
        CertStateWire::Challenge { token, key } => CertState::Challenge { token, key },
        CertStateWire::Issuing => CertState::Issuing,
        CertStateWire::Ready { certificate, chain, expiry } => CertState::Ready { certificate, chain, expiry },
        CertStateWire::Failed { reason } => CertState::Failed { reason },
    }
}

/// `POST /api/tunnel/:id/certificate` binds a CSR and starts (or reads) issuance.
pub async fn bind_certificate(api_base: &str, token: &str, id: &str, csr: &str) -> Result<CertState> {
    let url = format!("{}/api/tunnel/{}/certificate", api_base.trim_end_matches('/'), super::percent_encode(id));
    let (status, text, _) = send("POST", &url, Some(token), Some(serde_json::json!({ "csr": csr })), true).await?;
    if !(200..300).contains(&status) {
        // `CertificateInProgressError` means a resumed provision already has an
        // issuance in flight; the SDK treats it as success and polls.
        let value: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
        if value.get("_tag").and_then(serde_json::Value::as_str) == Some("CertificateInProgressError") {
            return Ok(CertState::Issuing);
        }
        return Err(api_error(status, &text));
    }
    let info: CertInfo = serde_json::from_str(&text).map_err(|error| Error::message(error.to_string()))?;
    Ok(into_state(info.state))
}

/// `GET /api/tunnel/:id/certificate` reads the current issuance state.
pub async fn get_certificate(api_base: &str, token: &str, id: &str) -> Result<CertState> {
    let url = format!("{}/api/tunnel/{}/certificate", api_base.trim_end_matches('/'), super::percent_encode(id));
    let (status, text, _) = send("GET", &url, Some(token), None, true).await?;
    if !(200..300).contains(&status) {
        return Err(api_error(status, &text));
    }
    let info: CertInfo = serde_json::from_str(&text).map_err(|error| Error::message(error.to_string()))?;
    Ok(into_state(info.state))
}

/// `DELETE /api/tunnel/:id`.
pub async fn remove_tunnel(api_base: &str, token: &str, id: &str) -> Result<()> {
    let url = format!("{}/api/tunnel/{}", api_base.trim_end_matches('/'), super::percent_encode(id));
    let (status, text, _) = send("DELETE", &url, Some(token), None, false).await?;
    if !(200..300).contains(&status) {
        return Err(api_error(status, &text));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CSR generation (P-256 key + PKCS#10, as the SDK's csr.js)
// ---------------------------------------------------------------------------

fn der(tag: u8, contents: &[&[u8]]) -> Vec<u8> {
    let body_len: usize = contents.iter().map(|part| part.len()).sum();
    let mut out = vec![tag];
    if body_len < 0x80 {
        out.push(body_len as u8);
    } else {
        let mut len_bytes = Vec::new();
        let mut n = body_len;
        while n > 0 {
            len_bytes.push((n & 0xff) as u8);
            n >>= 8;
        }
        len_bytes.reverse();
        out.push(0x80 | len_bytes.len() as u8);
        out.extend_from_slice(&len_bytes);
    }
    for part in contents {
        out.extend_from_slice(part);
    }
    out
}

fn seq(contents: &[&[u8]]) -> Vec<u8> {
    der(0x30, contents)
}

fn set(contents: &[&[u8]]) -> Vec<u8> {
    der(0x31, contents)
}

fn oid(dotted: &str) -> Vec<u8> {
    let parts: Vec<u32> = dotted.split('.').map(|part| part.parse().unwrap_or(0)).collect();
    let mut body = vec![(parts[0] * 40 + parts[1]) as u8];
    for &value in &parts[2..] {
        let mut stack = vec![(value & 0x7f) as u8];
        let mut rest = value >> 7;
        while rest > 0 {
            stack.push(((rest & 0x7f) as u8) | 0x80);
            rest >>= 7;
        }
        stack.reverse();
        body.extend_from_slice(&stack);
    }
    der(0x06, &[&body])
}

/// Generates a P-256 key pair and a PKCS#10 CSR for `hostname` (CN + SANs for
/// the host and its wildcard), returning `(private_key_pem, csr_pem)`.
/// The private key is PKCS#8 PEM, as the SDK stores it.
pub fn generate_key_and_csr(hostname: &str) -> Result<(String, String)> {
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _};

    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| Error::message("Failed to generate certificate key"))?;
    let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|_| Error::message("Failed to generate certificate key"))?;
    let private_pem = pem_block("PRIVATE KEY", pkcs8.as_ref());
    let spki = spki_subject_public_key_info(key_pair.public_key().as_ref());
    let cn = der(0x0c, &[hostname.as_bytes()]);
    let name = seq(&[&set(&[&seq(&[&oid("2.5.4.3"), &cn])])]);
    let san = seq(&[
        &oid("2.5.29.17"),
        &der(0x04, &[&seq(&[&der(0x82, &[hostname.as_bytes()]), &der(0x82, &[format!("*.{hostname}").as_bytes()])])]),
    ]);
    let ext_req = seq(&[&oid("1.2.840.113549.1.9.14"), &set(&[&seq(&[&san])])]);
    let info = seq(&[&der(0x02, &[&[0]]), &name, &spki, &der(0xa0, &[&ext_req])]);
    let signature = key_pair
        .sign(&ring::rand::SystemRandom::new(), &info)
        .map_err(|_| Error::message("Failed to generate certificate request"))?;
    let mut bits = vec![0u8];
    bits.extend_from_slice(signature.as_ref());
    let request = seq(&[&info, &oid("1.2.840.10045.4.3.2"), &der(0x03, &[&bits])]);
    let csr = pem_block("CERTIFICATE REQUEST", &request);
    Ok((private_pem, csr))
}

fn spki_subject_public_key_info(public_key: &[u8]) -> Vec<u8> {
    // P-256 SPKI: SEQUENCE { SEQUENCE { OID ecPublicKey (1.2.840.10045.2.1),
    // OID P-256 (1.2.840.10045.3.1.7) }, BIT STRING publicKey }.
    let alg = seq(&[&oid("1.2.840.10045.2.1"), &oid("1.2.840.10045.3.1.7")]);
    let mut prefixed = vec![0u8];
    prefixed.extend_from_slice(public_key);
    let bits = der(0x03, &[&prefixed]);
    seq(&[&alg, &bits])
}

fn pem_block(kind: &str, der_bytes: &[u8]) -> String {
    use base64::Engine as _;
    let body = base64::engine::general_purpose::STANDARD.encode(der_bytes);
    let mut lines = String::new();
    for chunk in body.as_bytes().chunks(64) {
        lines.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        lines.push('\n');
    }
    format!("-----BEGIN {kind}-----\n{lines}-----END {kind}-----\n")
}
