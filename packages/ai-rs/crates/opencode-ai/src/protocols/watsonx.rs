//! IBM watsonx.ai dialect: IAM token exchange (API key grant) followed by
//! the `text/chat` / `text/chat_stream` endpoints.
//!
//! Port of the wire behavior of `watsonx-ai-provider` v2 (the package TS
//! loads for `aisdk:watsonx-ai-provider`), verified against the real
//! package over a local mock: IAM `POST` form
//! `grant_type=urn:ibm:params:oauth:grant-type:apikey&apikey=…` (token
//! cached until 5 minutes before expiry, 15s timeout, single-flight),
//! then `POST {base}/ml/v1/text/chat[_stream]?version=2026-04-20` with
//! Bearer auth and an OpenAI-shaped body (`model_id`, `project_id`,
//! `messages`, …). A 401 invalidates the cached token and retries once,
//! like the package.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::api::{Api, CompiledRequest, LanguageProtocol};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::openai_chat;
use crate::schema::events::EventStream;
use crate::schema::options::TimeoutConfig;
use crate::schema::request::Request;
use crate::transport::{BoxFuture, ExecutedResponse, HttpRequest, RequestExecutor, Transport};

/// watsonx.ai API version pinned by the package (`WATSONX_API_VERSION`).
pub const WATSONX_API_VERSION: &str = "2026-04-20";
/// IAM token endpoint the package posts to (hardcoded upstream).
pub const IAM_TOKEN_URL: &str = "https://iam.cloud.ibm.com/identity/token";

struct TokenCache {
    token: Option<(String, Instant)>,
}

/// watsonx protocol: IAM token resolution per call, then the
/// `text/chat_stream` wire shape (OpenAI chat body/decode with the
/// watsonx field renames).
pub struct WatsonxProtocol {
    api_key: String,
    project_id: String,
    base_url: String,
    iam_url: String,
    transport: Option<Arc<dyn Transport>>,
    token_cache: std::sync::Mutex<TokenCache>,
}

impl WatsonxProtocol {
    pub fn new(api_key: impl Into<String>, project_id: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            project_id: project_id.into(),
            base_url: "https://us-south.ml.cloud.ibm.com".into(),
            iam_url: iam_token_url(),
            transport: None,
            token_cache: std::sync::Mutex::new(TokenCache { token: None }),
        }
    }

    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Override the IAM token endpoint (probe seam; defaults to the
    /// package's hardcoded `https://iam.cloud.ibm.com/identity/token`).
    pub fn iam_url(mut self, iam_url: impl Into<String>) -> Self {
        self.iam_url = iam_url.into();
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
                    provider: "watsonx".into(),
                },
                "No HTTP transport configured for watsonx.ai",
            ))
        }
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
        let body = format!(
            "grant_type={}&apikey={}",
            url::form_urlencoded::byte_serialize(b"urn:ibm:params:oauth:grant-type:apikey")
                .collect::<String>(),
            url::form_urlencoded::byte_serialize(self.api_key.as_bytes()).collect::<String>()
        );
        let response = transport
            .send(HttpRequest {
                method: "POST".into(),
                url: self.iam_url.clone(),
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
            .map_err(|error| network_error(&self.iam_url, error.message.clone()))?;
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
                    provider: "watsonx".into(),
                },
                format!("Failed to get IBM IAM token: {status} - {text}"),
            ));
        }
        // The package caches until 5 minutes before `expires_in` elapses.
        let expires_in = value
            .get("expires_in")
            .and_then(Value::as_i64)
            .unwrap_or(3600);
        let deadline = Instant::now()
            + Duration::from_millis(
                ((expires_in.saturating_sub(300)).max(0) as u64).saturating_mul(1_000),
            );
        let mut guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.token = Some((token.clone(), deadline));
        Ok(token)
    }

    fn invalidate_token(&self) {
        let mut guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.token = None;
    }
}

fn iam_token_url() -> String {
    std::env::var("OPENCODE_WATSONX_IAM_URL")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| IAM_TOKEN_URL.to_owned())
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

impl LanguageProtocol for WatsonxProtocol {
    fn id(&self) -> &'static str {
        "watsonx-chat"
    }

    fn path(&self) -> &'static str {
        "/ml/v1/text/chat_stream"
    }

    fn native_keys(&self) -> &'static [&'static str] {
        // `reasoningEffort` reaches the wire as `reasoning_effort` via the
        // shared OpenAI lowering; keep watsonx-specific keys out of the
        // typed-options gate like other dialect protocols.
        &[]
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let chat = openai_chat::encode_request_with_hooks(request, &Default::default())?;
        Ok(to_watsonx_body(chat, &self.project_id))
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        openai_chat::decode_chat_stream(request, watsonx_to_openai_response(response))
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
            let url = format!(
                "{}/ml/v1/text/chat_stream?version={WATSONX_API_VERSION}",
                self.base_url.trim_end_matches('/')
            );
            let mut compiled = compiled;
            compiled.http_request.url = url;
            let token = self.access_token().await?;
            compiled
                .http_request
                .headers
                .insert("authorization".into(), format!("Bearer {token}"));
            let first = executor
                .execute(
                    compiled.http_request.clone(),
                    timeouts,
                    &options.middlewares,
                )
                .await;
            let response = match first {
                Ok(response) if response.status == 401 => {
                    // The package invalidates the cached IAM token on 401
                    // and retries the call once with a fresh one.
                    self.invalidate_token();
                    let token = self.access_token().await?;
                    compiled
                        .http_request
                        .headers
                        .insert("authorization".into(), format!("Bearer {token}"));
                    executor
                        .execute(compiled.http_request, timeouts, &options.middlewares)
                        .await?
                }
                Ok(response) => response,
                Err(error) => return Err(error),
            };
            Ok(self.decode_stream(request, response))
        })
    }
}

/// Rename the shared OpenAI chat body to the watsonx wire shape
/// (verified against the real package): `model`→`model_id`,
/// `stop`→`stop_sequences`, string `tool_choice`→`tool_choice_option`,
/// object `tool_choice`→`tool_choice`, and drop `stream`/`stream_options`
/// (the streaming endpoint implies them server-side).
fn to_watsonx_body(chat: Map<String, Value>, project_id: &str) -> Map<String, Value> {
    let mut body = Map::new();
    if let Some(model) = chat.get("model") {
        body.insert("model_id".into(), model.clone());
    }
    body.insert("project_id".into(), Value::String(project_id.to_owned()));
    for (key, value) in chat {
        match key.as_str() {
            "model" | "stream" | "stream_options" => {}
            "stop" => {
                body.insert("stop_sequences".into(), value);
            }
            "tool_choice" => match &value {
                Value::String(choice) => {
                    body.insert("tool_choice_option".into(), Value::String(choice.clone()));
                }
                _ => {
                    body.insert("tool_choice".into(), value);
                }
            },
            _ => {
                body.insert(key, value);
            }
        }
    }
    body
}

/// Remap watsonx SSE payloads to the OpenAI chunk shape the shared
/// decoder consumes (`model_id`→`model`; choices/delta/usage already
/// match, including `reasoning_content`).
fn watsonx_to_openai_response(response: ExecutedResponse) -> ExecutedResponse {
    use futures_util::StreamExt as _;
    let url = response.url.clone();
    let status = response.status;
    let headers = response.headers.clone();
    let body = response.body;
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
    if let Some(payload) = trimmed.strip_prefix("data: ")
        && payload != "[DONE]"
        && let Ok(mut value) = serde_json::from_str::<Value>(payload)
        && let Some(obj) = value.as_object_mut()
        && let Some(model_id) = obj.remove("model_id")
    {
        obj.insert("model".into(), model_id);
        return bytes::Bytes::from(format!("data: {value}\n"));
    }
    bytes::Bytes::copy_from_slice(line)
}

pub fn chat_api(protocol: WatsonxProtocol) -> Api {
    Api::language("watsonx-chat", Arc::new(protocol))
}
