//! GitLab Duo dialect: `direct_access` token exchange against the
//! instance, then the AI Gateway proxies (Anthropic Messages / OpenAI
//! Chat / OpenAI Responses shapes).
//!
//! Port of the wire behavior of `gitlab-ai-provider` v6
//! (`agenticChat`, the path TS's builtin `gitlab` plugin selects for
//! non-workflow models), verified against the real package over a
//! local mock: `POST {instance}/api/v4/ai/third_party_agents/direct_access`
//! with `Authorization: Bearer <apiKey>` and `{feature_flags}` returns
//! `{token, headers}` (cached 25 minutes; `x-api-key` is dropped, the
//! rest merges under the configured `aiGatewayHeaders`); calls then go
//! to `{gateway}/ai/v1/proxy/anthropic/v1/messages`,
//! `{gateway}/ai/v1/proxy/openai/v1/chat/completions` or
//! `…/v1/responses` depending on the `duo-chat-*` mapping, with
//! `Authorization: Bearer <token>`. A 401 token error invalidates the
//! cached token and retries once, like the package.
//!
//! Workflow models (`duo-workflow*`) run over the DWS WebSocket in
//! the sibling `gitlab_workflow` protocol.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::api::{Api, CompiledRequest, LanguageProtocol};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::{anthropic_messages, open_responses, openai_chat};
use crate::schema::events::EventStream;
use crate::schema::options::TimeoutConfig;
use crate::schema::request::Request;
use crate::transport::{BoxFuture, ExecutedResponse, HttpRequest, RequestExecutor, Transport};

/// Wire flavor behind a `duo-chat-*` model id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitlabFlavor {
    AnthropicMessages,
    OpenAiChat,
    OpenAiResponses,
}

/// `MODEL_MAPPINGS` subset for the agentic-chat models (ported from
/// `gitlab-ai-provider`; workflow entries excluded — see module docs).
pub fn agentic_mapping(model_id: &str) -> Option<(&'static str, GitlabFlavor)> {
    Some(match model_id {
        "duo-chat-fable-5-2" => ("claude-fable-5-2", GitlabFlavor::AnthropicMessages),
        "duo-chat-fable-5-1" => ("claude-fable-5-1", GitlabFlavor::AnthropicMessages),
        "duo-chat-fable-5" => ("claude-fable-5", GitlabFlavor::AnthropicMessages),
        "duo-chat-opus-5-5" => ("claude-opus-5-5", GitlabFlavor::AnthropicMessages),
        "duo-chat-opus-5" => ("claude-opus-5", GitlabFlavor::AnthropicMessages),
        "duo-chat-opus-4-8" => ("claude-opus-4-8", GitlabFlavor::AnthropicMessages),
        "duo-chat-opus-4-7" => ("claude-opus-4-7", GitlabFlavor::AnthropicMessages),
        "duo-chat-opus-4-6" => ("claude-opus-4-6", GitlabFlavor::AnthropicMessages),
        "duo-chat-sonnet-5-5" => ("claude-sonnet-5-5", GitlabFlavor::AnthropicMessages),
        "duo-chat-sonnet-5" => ("claude-sonnet-5", GitlabFlavor::AnthropicMessages),
        "duo-chat-sonnet-4-6" => ("claude-sonnet-4-6", GitlabFlavor::AnthropicMessages),
        "duo-chat-opus-4-5" => ("claude-opus-4-5-20251101", GitlabFlavor::AnthropicMessages),
        "duo-chat-sonnet-4-5" => (
            "claude-sonnet-4-5-20250929",
            GitlabFlavor::AnthropicMessages,
        ),
        "duo-chat-haiku-5-5" => ("claude-haiku-5-5", GitlabFlavor::AnthropicMessages),
        "duo-chat-haiku-4-5" => ("claude-haiku-4-5-20251001", GitlabFlavor::AnthropicMessages),
        "duo-chat-gpt-6-2-astra" => ("gpt-6.2-astra", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-6-2-sol" => ("gpt-6.2-sol", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-6-astra" => ("gpt-6-astra", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-6-1-sol" => ("gpt-6.1-sol", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-6-sol" => ("gpt-6-sol", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-6-luna" => ("gpt-6-luna", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-5-1" => ("gpt-5.1-2025-11-13", GitlabFlavor::OpenAiChat),
        "duo-chat-gpt-5-2" => ("gpt-5.2-2025-12-11", GitlabFlavor::OpenAiChat),
        "duo-chat-gpt-5-4" => ("gpt-5.4-2026-03-05", GitlabFlavor::OpenAiChat),
        "duo-chat-gpt-5-5" => ("gpt-5.5-2026-04-23", GitlabFlavor::OpenAiChat),
        "duo-chat-gpt-5-mini" => ("gpt-5-mini-2025-08-07", GitlabFlavor::OpenAiChat),
        "duo-chat-gpt-5-4-mini" => ("gpt-5.4-mini", GitlabFlavor::OpenAiChat),
        "duo-chat-gpt-5-4-nano" => ("gpt-5.4-nano", GitlabFlavor::OpenAiChat),
        "duo-chat-gpt-5-6-sol" => ("gpt-5.6-sol", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-5-6-terra" => ("gpt-5.6-terra", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-5-6-luna" => ("gpt-5.6-luna", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-5-codex" => ("gpt-5-codex", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-5-2-codex" => ("gpt-5.2-codex", GitlabFlavor::OpenAiResponses),
        "duo-chat-gpt-5-3-codex" => ("gpt-5.3-codex", GitlabFlavor::OpenAiResponses),
        _ => return None,
    })
}

/// `MODEL_MAPPINGS` workflow entries: `duo-workflow*` id → DWS model
/// ref (`"default"` resolves through GraphQL discovery at call time).
pub fn workflow_mapping(model_id: &str) -> Option<(&'static str, ())> {
    Some(match model_id {
        "duo-workflow" | "duo-workflow-default" => ("default", ()),
        "duo-workflow-sonnet-4-5" => ("claude_sonnet_4_5_20250929", ()),
        "duo-workflow-sonnet-5-5" => ("claude_sonnet_5_5", ()),
        "duo-workflow-sonnet-5" => ("claude_sonnet_5", ()),
        "duo-workflow-opus-5-5" => ("claude_opus_5_5", ()),
        "duo-workflow-opus-5" => ("claude_opus_5", ()),
        "duo-workflow-sonnet-4-6" => ("claude_sonnet_4_6", ()),
        "duo-workflow-opus-4-5" => ("claude_opus_4_5_20251101", ()),
        "duo-workflow-haiku-4-5" => ("claude_haiku_4_5_20251001", ()),
        "duo-workflow-haiku-5-5" => ("claude_haiku_5_5", ()),
        "duo-workflow-opus-4-6" => ("claude_opus_4_6_20260205", ()),
        "duo-workflow-gemini-4-argon" => ("gemini_4_argon_vertex", ()),
        _ => return None,
    })
}

struct TokenCache {
    entry: Option<(String, BTreeMap<String, String>, Instant)>,
}

/// GitLab protocol: direct-access token resolution per call, then the
/// mapped upstream wire shape through the AI Gateway proxy.
pub struct GitlabProtocol {
    flavor: GitlabFlavor,
    instance_url: String,
    api_key: String,
    gateway_url: String,
    feature_flags: Map<String, Value>,
    gateway_headers: BTreeMap<String, String>,
    transport: Option<Arc<dyn Transport>>,
    token_cache: std::sync::Mutex<TokenCache>,
}

impl GitlabProtocol {
    pub fn new(
        flavor: GitlabFlavor,
        instance_url: impl Into<String>,
        api_key: impl Into<String>,
        gateway_url: impl Into<String>,
    ) -> Self {
        Self {
            flavor,
            instance_url: instance_url.into(),
            api_key: api_key.into(),
            gateway_url: gateway_url.into(),
            feature_flags: Map::new(),
            gateway_headers: BTreeMap::new(),
            transport: None,
            token_cache: std::sync::Mutex::new(TokenCache { entry: None }),
        }
    }

    pub fn feature_flags(mut self, flags: Map<String, Value>) -> Self {
        self.feature_flags = flags;
        self
    }

    pub fn gateway_headers(mut self, headers: BTreeMap<String, String>) -> Self {
        self.gateway_headers = headers;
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
                    provider: "gitlab".into(),
                },
                "No HTTP transport configured for GitLab",
            ))
        }
    }

    fn proxy_path(&self) -> String {
        let base = self.gateway_url.trim_end_matches('/');
        match self.flavor {
            GitlabFlavor::AnthropicMessages => format!("{base}/ai/v1/proxy/anthropic/v1/messages"),
            GitlabFlavor::OpenAiChat => format!("{base}/ai/v1/proxy/openai/v1/chat/completions"),
            GitlabFlavor::OpenAiResponses => format!("{base}/ai/v1/proxy/openai/v1/responses"),
        }
    }

    async fn direct_access_token(&self) -> Result<(String, BTreeMap<String, String>)> {
        {
            let guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((token, headers, deadline)) = &guard.entry
                && Instant::now() < *deadline
            {
                return Ok((token.clone(), headers.clone()));
            }
        }
        let transport = self.resolve_transport()?;
        let url = format!(
            "{}/api/v4/ai/third_party_agents/direct_access",
            self.instance_url.trim_end_matches('/')
        );
        let mut flags = Map::new();
        flags.insert("DuoAgentPlatformNext".into(), Value::Bool(true));
        for (key, value) in &self.feature_flags {
            flags.insert(key.clone(), value.clone());
        }
        let body = serde_json::json!({ "feature_flags": flags });
        let response = transport
            .send(HttpRequest {
                method: "POST".into(),
                url: url.clone(),
                headers: BTreeMap::from([
                    ("authorization".into(), format!("Bearer {}", self.api_key)),
                    ("content-type".into(), "application/json".into()),
                    ("user-agent".into(), "ai-sdk-gitlab/6.25.1".into()),
                ]),
                body: Some(bytes::Bytes::from(body.to_string())),
            })
            .await
            .map_err(|error| network_error(&url, error.message.clone()))?;
        let status = response.status;
        let text = response.text().await.unwrap_or_default();
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let token = value
            .get("token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if token.is_empty() {
            return Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: "gitlab".into(),
                },
                format!("Failed to get direct access token: {status} - {text}"),
            ));
        }
        // The package drops `x-api-key` from the token headers and
        // merges the rest under the configured gateway headers.
        let mut headers = BTreeMap::new();
        if let Some(token_headers) = value.get("headers").and_then(Value::as_object) {
            for (key, header_value) in token_headers {
                if key.eq_ignore_ascii_case("x-api-key") {
                    continue;
                }
                if let Some(text) = header_value.as_str() {
                    headers.insert(key.to_ascii_lowercase(), text.to_owned());
                }
            }
        }
        for (key, header_value) in &self.gateway_headers {
            headers.insert(key.to_ascii_lowercase(), header_value.clone());
        }
        // direct-access tokens live 25 minutes (expire after 30).
        let deadline = Instant::now() + Duration::from_secs(25 * 60);
        let mut guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry = Some((token.clone(), headers.clone(), deadline));
        Ok((token, headers))
    }

    fn invalidate_token(&self) {
        let mut guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry = None;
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

impl LanguageProtocol for GitlabProtocol {
    fn id(&self) -> &'static str {
        match self.flavor {
            GitlabFlavor::AnthropicMessages => "gitlab-agentic-anthropic",
            GitlabFlavor::OpenAiChat => "gitlab-agentic-openai-chat",
            GitlabFlavor::OpenAiResponses => "gitlab-agentic-openai-responses",
        }
    }

    fn path(&self) -> &'static str {
        match self.flavor {
            GitlabFlavor::AnthropicMessages => "/v1/messages",
            GitlabFlavor::OpenAiChat => "/v1/chat/completions",
            GitlabFlavor::OpenAiResponses => "/v1/responses",
        }
    }

    fn native_keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let mut body = match self.flavor {
            GitlabFlavor::AnthropicMessages => anthropic_messages::encode_request(request)?,
            GitlabFlavor::OpenAiChat => {
                openai_chat::encode_request_with_hooks(request, &Default::default())?
            }
            GitlabFlavor::OpenAiResponses => {
                let protocol = open_responses::OpenResponsesProtocol;
                protocol.encode_request(request)?
            }
        };
        // The gateway expects the upstream model id, not the `duo-chat-*` alias.
        if let Some((upstream, _)) = agentic_mapping(request.model.id().as_str()) {
            body.insert("model".into(), Value::String(upstream.to_owned()));
        }
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        match self.flavor {
            GitlabFlavor::AnthropicMessages => anthropic_messages::decode_stream(request, response),
            GitlabFlavor::OpenAiChat => openai_chat::decode_chat_stream(request, response),
            GitlabFlavor::OpenAiResponses => {
                let protocol = open_responses::OpenResponsesProtocol;
                protocol.decode_stream(request, response)
            }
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
            let url = self.proxy_path();
            let mut compiled = compiled;
            compiled.http_request.url = url.clone();
            let mut attempt = |compiled: &mut CompiledRequest,
                               token: &str,
                               headers: &BTreeMap<String, String>| {
                compiled
                    .http_request
                    .headers
                    .insert("authorization".into(), format!("Bearer {token}"));
                for (key, value) in headers {
                    compiled
                        .http_request
                        .headers
                        .insert(key.clone(), value.clone());
                }
            };
            let (token, headers) = self.direct_access_token().await?;
            attempt(&mut compiled, &token, &headers);
            let first = executor
                .execute(
                    compiled.http_request.clone(),
                    timeouts,
                    &options.middlewares,
                )
                .await;
            let response = match first {
                Ok(response) if response.status == 401 => {
                    self.invalidate_token();
                    let (token, headers) = self.direct_access_token().await?;
                    attempt(&mut compiled, &token, &headers);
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

pub fn agentic_anthropic_api(protocol: GitlabProtocol) -> Api {
    Api::language("gitlab-agentic-anthropic", Arc::new(protocol))
}

pub fn agentic_openai_chat_api(protocol: GitlabProtocol) -> Api {
    Api::language("gitlab-agentic-openai-chat", Arc::new(protocol))
}

pub fn agentic_openai_responses_api(protocol: GitlabProtocol) -> Api {
    Api::language("gitlab-agentic-openai-responses", Arc::new(protocol))
}
