//! SAP AI Core dialect: OAuth2 client-credentials against the service
//! binding's UAA, deployment resolution via the AI Core APIs, then one
//! of three wire APIs (`orchestration` by default,
//! `foundation-models`, `responses`).
//!
//! Port of the wire behavior of `@jerome-benoit/sap-ai-provider-v2`
//! (the package TS loads for `aisdk:@jerome-benoit/sap-ai-provider*` via
//! the `sap-ai-core` builtin plugin), verified against the real package
//! over a local mock.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::api::{Api, CompiledRequest, LanguageProtocol};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::{open_responses, openai_chat};
use crate::schema::events::EventStream;
use crate::schema::options::TimeoutConfig;
use crate::schema::request::Request;
use crate::transport::{BoxFuture, ExecutedResponse, HttpRequest, RequestExecutor, Transport};

/// SAP AI Core API flavor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SapApi {
    /// Orchestration API (`POST /v2/inference/deployments/{id}/v2/completion`).
    Orchestration,
    /// Foundation Models API (OpenAI Chat Completions shape).
    FoundationModels,
    /// OpenAI Responses API through AI Core.
    Responses,
}

impl SapApi {
    fn scenario(self) -> &'static str {
        match self {
            Self::Orchestration => "orchestration",
            Self::FoundationModels | Self::Responses => "foundation-models",
        }
    }

    fn executable(self) -> Option<&'static str> {
        match self {
            Self::FoundationModels | Self::Responses => Some("azure-openai"),
            Self::Orchestration => None,
        }
    }

    fn completion_suffix(self) -> &'static str {
        match self {
            Self::Orchestration => "/v2/completion",
            Self::FoundationModels => "/chat/completions?api-version=2024-10-21",
            Self::Responses => "/responses?api-version=2024-10-21",
        }
    }
}

/// Parsed SAP AI Core service key (`AICORE_SERVICE_KEY` JSON).
#[derive(Debug, Clone)]
pub struct SapServiceKey {
    pub client_id: String,
    pub client_secret: String,
    /// UAA base URL for OAuth2 client credentials.
    pub uaa_url: String,
    /// AI API base URL (deployments + inference).
    pub api_url: String,
}

impl SapServiceKey {
    /// Parse the service key JSON TS reads from `AICORE_SERVICE_KEY`.
    pub fn parse(raw: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(raw).map_err(|error| {
            AiError::invalid_request(format!("Invalid SAP service key: {error}"))
        })?;
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        let nested = |outer: &str, key: &str| {
            value
                .get(outer)
                .and_then(|o| o.as_object())
                .and_then(|o| o.get(key))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        let client_id = text("clientid")
            .or_else(|| nested("uaa", "clientid"))
            .unwrap_or_default();
        let client_secret = text("clientsecret")
            .or_else(|| nested("uaa", "clientsecret"))
            .unwrap_or_default();
        let uaa_url = nested("uaa", "url")
            .or_else(|| text("url"))
            .unwrap_or_default();
        let api_url = nested("serviceurls", "AI_API_URL")
            .or_else(|| text("url"))
            .unwrap_or_default();
        Ok(Self {
            client_id,
            client_secret,
            uaa_url,
            api_url,
        })
    }

    /// Resolve from `AICORE_SERVICE_KEY` when set.
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var("AICORE_SERVICE_KEY").ok()?;
        Self::parse(&raw).ok()
    }
}

struct SapTokenCache {
    token: Option<(String, Instant)>,
}

struct SapDeploymentCache {
    entry: Option<String>,
}

/// SAP AI Core protocol: token + deployment resolution per call, then the
/// selected API's wire shape.
pub struct SapAiProtocol {
    api_kind: SapApi,
    service_key: SapServiceKey,
    deployment_id: Option<String>,
    resource_group: String,
    transport: Option<Arc<dyn Transport>>,
    token_cache: std::sync::Mutex<SapTokenCache>,
    deployment_cache: std::sync::Mutex<SapDeploymentCache>,
}

impl SapAiProtocol {
    pub fn new(api_kind: SapApi, service_key: SapServiceKey) -> Self {
        Self {
            api_kind,
            service_key,
            deployment_id: None,
            resource_group: "default".into(),
            transport: None,
            token_cache: std::sync::Mutex::new(SapTokenCache { token: None }),
            deployment_cache: std::sync::Mutex::new(SapDeploymentCache { entry: None }),
        }
    }

    pub fn deployment_id(mut self, deployment_id: impl Into<String>) -> Self {
        self.deployment_id = Some(deployment_id.into());
        self
    }

    pub fn resource_group(mut self, resource_group: impl Into<String>) -> Self {
        self.resource_group = resource_group.into();
        self
    }

    pub fn with_transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    fn resolve_transport(&self) -> Result<Arc<dyn Transport>> {
        if let Some(transport) = &self.transport {
            return Ok(transport.clone());
        }
        #[cfg(feature = "reqwest-transport")]
        {
            static SHARED_TRANSPORT: std::sync::LazyLock<Arc<dyn Transport>> =
                std::sync::LazyLock::new(|| {
                    Arc::new(crate::transport::reqwest_transport::ReqwestTransport::default())
                });
            Ok(SHARED_TRANSPORT.clone())
        }
        #[cfg(not(feature = "reqwest-transport"))]
        {
            Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: "sap-ai".into(),
                },
                "No HTTP transport configured for SAP AI Core",
            ))
        }
    }

    fn token_deadline(token: &str) -> Option<Instant> {
        // SAP tokens are JWTs; the `exp` claim bounds their life
        // (60s skew like the ADC resolver).
        let payload = token.split('.').nth(1)?;
        let bytes = {
            use base64::Engine as _;
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload)
                .ok()?
        };
        let claims: Value = serde_json::from_slice(&bytes).ok()?;
        let exp = claims.get("exp")?.as_i64()?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as i64;
        let remaining_ms = exp.saturating_mul(1_000).saturating_sub(now_ms);
        if remaining_ms <= 60_000 {
            return None;
        }
        Some(Instant::now() + Duration::from_millis((remaining_ms - 60_000) as u64))
    }

    async fn access_token(&self) -> Result<String> {
        {
            let guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((token, deadline)) = &guard.token
                && Instant::now() < *deadline
            {
                return Ok(token.clone());
            }
        }
        let transport = self.resolve_transport()?;
        let url = format!(
            "{}/oauth/token",
            self.service_key.uaa_url.trim_end_matches('/')
        );
        let body = format!(
            "grant_type=client_credentials&client_id={}&client_secret={}",
            url::form_urlencoded::byte_serialize(self.service_key.client_id.as_bytes())
                .collect::<String>(),
            url::form_urlencoded::byte_serialize(self.service_key.client_secret.as_bytes())
                .collect::<String>()
        );
        let response = transport
            .send(HttpRequest {
                method: "POST".into(),
                url: url.clone(),
                headers: BTreeMap::from([
                    ("accept".into(), "application/json".into()),
                    (
                        "content-type".into(),
                        "application/x-www-form-urlencoded".into(),
                    ),
                ]),
                body: Some(bytes::Bytes::from(body)),
            })
            .await
            .map_err(|error| network_error(&url, error.message.clone()))?;
        let status = response.status;
        let text = response.text().await.unwrap_or_default();
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let token = value
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if token.is_empty() {
            return Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: "sap-ai".into(),
                },
                format!("SAP AI Core token request failed ({status})"),
            ));
        }
        let deadline = Self::token_deadline(&token)
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(300));
        let mut guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.token = Some((token.clone(), deadline));
        Ok(token)
    }

    async fn resolve_deployment_id(&self, token: &str, model_name: &str) -> Result<String> {
        if let Some(deployment_id) = &self.deployment_id {
            return Ok(deployment_id.clone());
        }
        {
            let guard = self
                .deployment_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(id) = &guard.entry {
                return Ok(id.clone());
            }
        }
        let transport = self.resolve_transport()?;
        let api = self.service_key.api_url.trim_end_matches('/').to_owned();
        let mut url = format!(
            "{api}/v2/lm/deployments?scenarioId={}&status=RUNNING",
            self.api_kind.scenario()
        );
        if let Some(executable) = self.api_kind.executable() {
            url.push_str(&format!("&executableIds={executable}"));
        }
        let response = transport
            .send(HttpRequest {
                method: "GET".into(),
                url: url.clone(),
                headers: BTreeMap::from([
                    ("accept".into(), "application/json".into()),
                    ("authorization".into(), format!("Bearer {token}")),
                    ("ai-resource-group".into(), self.resource_group.clone()),
                    ("ai-client-type".into(), "AI SDK JavaScript".into()),
                ]),
                body: None,
            })
            .await
            .map_err(|error| network_error(&url, error.message.clone()))?;
        let status = response.status;
        let text = response.text().await.unwrap_or_default();
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        // Model match mirrors the SDK: filter by backendDetails model name.
        let resolved = value
            .get("resources")
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .find(|deployment| {
                        deployment
                            .pointer("/details/resources/backendDetails/model/name")
                            .and_then(Value::as_str)
                            == Some(model_name)
                    })
                    .and_then(|deployment| deployment.get("id"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            });
        let Some(resolved) = resolved.filter(|u| !u.is_empty()) else {
            return Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: "sap-ai".into(),
                },
                format!(
                    "SAP AI Core has no running deployment matching the requested model '{model_name}' ({status})"
                ),
            ));
        };
        let mut guard = self
            .deployment_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.entry = Some(resolved.clone());
        Ok(resolved)
    }
}

fn network_error(url: &str, message: String) -> AiError {
    AiError::new(
        AiErrorReason::Network {
            transport: crate::TransportType::Http,
            operation: crate::TransportOperation::Request,
            url: Some(url.to_owned()),
            phase: None,
            delivery: None,
            recovery: None,
        },
        message,
    )
}

impl LanguageProtocol for SapAiProtocol {
    fn id(&self) -> &'static str {
        match self.api_kind {
            SapApi::Orchestration => "sap-ai-orchestration",
            SapApi::FoundationModels => "sap-ai-foundation-models",
            SapApi::Responses => "sap-ai-responses",
        }
    }

    fn path(&self) -> &'static str {
        "/v2/completion"
    }

    fn native_keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        match self.api_kind {
            SapApi::FoundationModels => {
                openai_chat::encode_request_with_hooks(request, &Default::default())
            }
            SapApi::Responses => {
                let protocol = open_responses::OpenResponsesProtocol;
                protocol.encode_request(request)
            }
            SapApi::Orchestration => {
                // The orchestration wire wraps the chat messages in
                // prompt_templating (verified against the real package).
                let chat = openai_chat::encode_request_with_hooks(request, &Default::default())?;
                let template: Vec<Value> = chat
                    .get("messages")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|message| {
                        let role = message
                            .get("role")
                            .and_then(Value::as_str)
                            .unwrap_or("user")
                            .to_owned();
                        let content = message.get("content").cloned().unwrap_or(Value::Null);
                        serde_json::json!({ "role": role, "content": content })
                    })
                    .collect();
                let mut params = Map::new();
                params.insert(
                    "stream_options".into(),
                    serde_json::json!({ "include_usage": true }),
                );
                let mut body = Map::new();
                body.insert(
                    "config".into(),
                    serde_json::json!({
                        "stream": { "enabled": true },
                        "modules": {
                            "prompt_templating": {
                                "model": {
                                    "name": request.model.id().as_str(),
                                    "params": Value::Object(params),
                                },
                                "prompt": { "template": template },
                            }
                        },
                    }),
                );
                Ok(body)
            }
        }
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        match self.api_kind {
            SapApi::FoundationModels => openai_chat::decode_chat_stream(request, response),
            SapApi::Responses => {
                let protocol = open_responses::OpenResponsesProtocol;
                protocol.decode_stream(request, response)
            }
            SapApi::Orchestration => sap_orchestration_decode(request, response),
        }
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a Request,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutConfig,
        options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        Box::pin(async move {
            let token = self.access_token().await?;
            let deployment_id = self
                .resolve_deployment_id(&token, request.model.id().as_str())
                .await?;
            let mut compiled = compiled;
            compiled.http_request.url = format!(
                "{}/v2/inference/deployments/{}{}",
                self.service_key.api_url.trim_end_matches('/'),
                deployment_id,
                self.api_kind.completion_suffix()
            );
            let headers = &mut compiled.http_request.headers;
            headers.insert("authorization".into(), format!("Bearer {token}"));
            headers.insert("ai-resource-group".into(), self.resource_group.clone());
            headers.insert("ai-client-type".into(), "AI SDK JavaScript".into());
            let response = executor
                .execute(compiled.http_request, timeouts, &options.middlewares)
                .await?;
            Ok(self.decode_stream(request, response))
        })
    }
}

/// Decode an orchestration SSE stream: chunks carry
/// `final_result.choices[].delta` + `final_result.usage`, which the
/// shared chat decoder consumes after remapping each event payload to
/// the plain chat-completion chunk shape.
fn sap_orchestration_decode(request: &Request, response: ExecutedResponse) -> EventStream {
    let remapped = map_orchestration_chunks(response);
    openai_chat::decode_chat_stream(request, remapped)
}

fn map_orchestration_chunks(response: ExecutedResponse) -> ExecutedResponse {
    use futures_util::StreamExt as _;
    let url = response.url.clone();
    let status = response.status;
    let headers = response.headers.clone();
    let body = response.body;
    // Buffer bytes until a full SSE line is available so remapping
    // never splits an event payload across chunks.
    let mapped = futures_util::stream::unfold(
        (body, Vec::<u8>::new()),
        |(mut stream, mut pending)| async move {
            match stream.next().await {
                Some(Ok(chunk)) => {
                    pending.extend_from_slice(&chunk);
                    let mut out = Vec::new();
                    let mut rest = pending.clone();
                    while let Some(pos) = rest.iter().position(|b| *b == b'\n') {
                        let line = rest.drain(..=pos).collect::<Vec<u8>>();
                        out.extend_from_slice(&remap_sse_line(&line));
                    }
                    pending = rest;
                    Some((Ok(bytes::Bytes::from(out)), (stream, pending)))
                }
                Some(Err(error)) => Some((Err(error), (stream, pending))),
                None => {
                    if pending.is_empty() {
                        None
                    } else {
                        let tail = std::mem::take(&mut pending);
                        Some((Ok(remap_sse_line(&tail)), (stream, pending)))
                    }
                }
            }
        },
    );
    ExecutedResponse {
        url,
        status,
        headers,
        body: Box::pin(mapped),
    }
}

fn remap_sse_line(line: &[u8]) -> bytes::Bytes {
    let text = String::from_utf8_lossy(line);
    let trimmed = text.trim_end();
    if let Some(payload) = trimmed.strip_prefix("data: ") {
        if payload == "[DONE]" {
            return bytes::Bytes::copy_from_slice(line);
        }
        if let Ok(value) = serde_json::from_str::<Value>(payload)
            && let Some(final_result) = value.get("final_result")
        {
            return bytes::Bytes::from(format!("data: {final_result}\n"));
        }
    }
    bytes::Bytes::copy_from_slice(line)
}

pub fn orchestration_api(protocol: SapAiProtocol) -> Api {
    Api::language("sap-ai-orchestration", Arc::new(protocol))
}

pub fn foundation_models_api(protocol: SapAiProtocol) -> Api {
    Api::language("sap-ai-foundation-models", Arc::new(protocol))
}

pub fn responses_api(protocol: SapAiProtocol) -> Api {
    Api::language("sap-ai-responses", Arc::new(protocol))
}
