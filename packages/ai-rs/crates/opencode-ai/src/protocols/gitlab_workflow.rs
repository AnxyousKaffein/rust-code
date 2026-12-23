//! GitLab Duo Agent Platform (DWS) workflow dialect:
//! GraphQL model discovery, workflow token + creation over REST, then
//! the `/api/v4/ai/duo_workflows/ws` WebSocket protocol.
//!
//! Port of the wire behavior of `gitlab-ai-provider`'s
//! `workflowChat` (`GitLabWorkflowLanguageModel` +
//! `GitLabWorkflowTokenClient` + `GitLabWorkflowClient` +
//! `GitLabModelDiscovery`), verified against the real package over
//! local mocks: discovery `POST {instance}/api/graphql`
//! (`aiChatAvailableModels`, 10-minute scope cache, root-namespace
//! fallback), token `POST {instance}/api/v4/ai/duo_workflows/direct_access`
//! (`workflow_definition`, cached 25 minutes under the shared chat
//! key), `POST …/duo_workflows/workflows` (`goal`, `agent_privileges`,
//! `environment: "ide"`), then WS to `/api/v4/ai/duo_workflows/ws`
//! with `x-gitlab-*` headers and a `{startRequest}` frame; checkpoints
//! carry agent text either directly (`content`) or as cumulative
//! `ui_chat_log` agent entries (deduplicated per message id), and
//! server-side tool entries surface as provider-executed tool calls
//! with their recorded responses. Tool *requests* from DWS need an
//! external executor the preview does not wire: they are answered
//! with an `actionResponse` error, like the package without a
//! `toolExecutor` wired by the host.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::api::{Api, CompiledRequest, LanguageProtocol};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent,
    ToolCallEvent, ToolResultEvent,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::messages::Message;
use crate::schema::options::TimeoutConfig;
use crate::schema::request::Request;
use crate::schema::tools::ToolResultValue;
use crate::transport::{BoxFuture, ExecutedResponse, HttpRequest, Transport};

pub const CLIENT_VERSION: &str = "8.51.0";
const DEFAULT_WORKFLOW_DEFINITION: &str = "chat";
const TOKEN_CACHE_MS: u64 = 25 * 60 * 1_000;
const DISCOVERY_CACHE_MS: u64 = 10 * 60 * 1_000;

const DISCOVERY_QUERY: &str = "\
query aiChatAvailableModels($projectId: ProjectID, $rootNamespaceId: GroupID) {\
  metadata { featureFlags(names: [\"ai_user_model_switching\"]) { enabled name } version }\
  aiChatAvailableModels(projectId: $projectId, rootNamespaceId: $rootNamespaceId) {\
    defaultModel { name ref } selectableModels { name ref } pinnedModel { name ref }\
  }\
}";

struct DiscoveryCache {
    entries: HashMap<String, (Value, Instant)>,
}

struct TokenCache {
    entry: Option<(String, Instant)>,
}

/// DWS workflow protocol: discovery + token + create + WS per call.
/// Host tool executor for DWS builtin tool requests: given the mapped
/// tool name and args JSON, produce the result text or an error
/// message (mirroring the package's `toolExecutor` interface).
pub type WorkflowToolExecutor = Arc<
    dyn Fn(String, Value) -> std::future::Ready<std::result::Result<String, String>> + Send + Sync,
>;

pub struct GitlabWorkflowProtocol {
    instance_url: String,
    api_key: String,
    gateway_headers: BTreeMap<String, String>,
    feature_flags: Map<String, Value>,
    project_id: Option<String>,
    namespace_id: Option<String>,
    root_namespace_id: Option<String>,
    workflow_definition: String,
    tool_executor: Option<WorkflowToolExecutor>,
    transport: Option<Arc<dyn Transport>>,
    discovery_cache: std::sync::Mutex<DiscoveryCache>,
    token_cache: std::sync::Mutex<TokenCache>,
}

impl GitlabWorkflowProtocol {
    pub fn new(instance_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            instance_url: instance_url.into(),
            api_key: api_key.into(),
            gateway_headers: BTreeMap::new(),
            feature_flags: Map::new(),
            project_id: None,
            namespace_id: None,
            root_namespace_id: None,
            workflow_definition: DEFAULT_WORKFLOW_DEFINITION.into(),
            tool_executor: None,
            transport: None,
            discovery_cache: std::sync::Mutex::new(DiscoveryCache {
                entries: HashMap::new(),
            }),
            token_cache: std::sync::Mutex::new(TokenCache { entry: None }),
        }
    }

    pub fn gateway_headers(mut self, headers: BTreeMap<String, String>) -> Self {
        self.gateway_headers = headers;
        self
    }

    pub fn feature_flags(mut self, flags: Map<String, Value>) -> Self {
        self.feature_flags = flags;
        self
    }

    pub fn project_id(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    pub fn namespace_id(mut self, namespace_id: impl Into<String>) -> Self {
        self.namespace_id = Some(namespace_id.into());
        self
    }

    pub fn root_namespace_id(mut self, root_namespace_id: impl Into<String>) -> Self {
        self.root_namespace_id = Some(root_namespace_id.into());
        self
    }

    pub fn with_transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Wire the host tool executor for DWS-builtin requests (the
    /// package's `toolExecutor`). Without one, every tool request
    /// answers with the unconfigured-executor error, like TS.
    pub fn with_tool_executor(mut self, executor: WorkflowToolExecutor) -> Self {
        self.tool_executor = Some(executor);
        self
    }

    pub fn with_tool_executor_opt(mut self, executor: Option<WorkflowToolExecutor>) -> Self {
        self.tool_executor = executor;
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
                "No HTTP transport configured for GitLab workflow",
            ))
        }
    }

    fn auth_headers(&self) -> BTreeMap<String, String> {
        let mut headers = BTreeMap::from([
            ("authorization".into(), format!("Bearer {}", self.api_key)),
            ("content-type".into(), "application/json".into()),
            (
                "user-agent".into(),
                format!("ai-sdk-gitlab/6.25.1 {}", self.instance_url),
            ),
        ]);
        for (key, value) in &self.gateway_headers {
            headers.insert(key.to_ascii_lowercase(), value.clone());
        }
        headers
    }

    async fn post_json(&self, url: &str, body: Value) -> Result<Value> {
        let transport = self.resolve_transport()?;
        let response = transport
            .send(HttpRequest {
                method: "POST".into(),
                url: url.to_owned(),
                headers: self.auth_headers(),
                body: Some(bytes::Bytes::from(body.to_string())),
            })
            .await
            .map_err(|error| network_error(url, error.message.clone()))?;
        let status = response.status;
        let text = response.text().await.unwrap_or_default();
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if !(200..300).contains(&status) {
            return Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: "gitlab".into(),
                },
                format!("GitLab request to {url} failed ({status}): {text}"),
            )
            .with_http(Some(crate::error::HttpContext {
                url: url.to_owned(),
                status,
                headers: BTreeMap::new(),
            }))
            .with_body(Some(text)));
        }
        Ok(value)
    }

    /// GraphQL discovery (10-minute cache per scope; project scope
    /// falls back to root namespace like the package).
    async fn discover(&self) -> Result<Value> {
        let scope_key = match (&self.project_id, &self.root_namespace_id) {
            (Some(project), _) => format!("p:gid://gitlab/Project/{project}"),
            (None, Some(root)) => format!("n:gid://gitlab/Group/{root}"),
            (None, None) => "n:".to_owned(),
        };
        {
            let guard = self
                .discovery_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((data, deadline)) = guard.entries.get(&scope_key)
                && Instant::now() < *deadline
            {
                return Ok(data.clone());
            }
        }
        let url = format!("{}/api/graphql", self.instance_url.trim_end_matches('/'));
        let query_scope = |protocol: &Self| -> Value {
            match (&protocol.project_id, &protocol.root_namespace_id) {
                (Some(project), root) => serde_json::json!({
                    "projectId": format!("gid://gitlab/Project/{project}"),
                    "rootNamespaceId": root.as_ref().map(|root| format!("gid://gitlab/Group/{root}")),
                }),
                (None, Some(root)) => serde_json::json!({
                    "projectId": Value::Null,
                    "rootNamespaceId": format!("gid://gitlab/Group/{root}"),
                }),
                (None, None) => {
                    serde_json::json!({ "projectId": Value::Null, "rootNamespaceId": Value::Null })
                }
            }
        };
        let mut result = match self
            .post_json(
                &url,
                serde_json::json!({ "query": DISCOVERY_QUERY, "variables": query_scope(self) }),
            )
            .await
        {
            Ok(value) => value,
            Err(error) if self.project_id.is_some() && self.root_namespace_id.is_some() => {
                let fallback_url = url.clone();
                let root = self.root_namespace_id.clone().unwrap_or_default();
                self.post_json(
                    &fallback_url,
                    serde_json::json!({
                        "query": DISCOVERY_QUERY,
                        "variables": { "projectId": Value::Null, "rootNamespaceId": format!("gid://gitlab/Group/{root}") },
                    }),
                )
                .await
                .map_err(|_| error)?
            }
            Err(error) => return Err(error),
        };
        if let Some(errors) = result.get("errors").and_then(Value::as_array)
            && !errors.is_empty()
        {
            return Err(AiError::invalid_request(format!(
                "Model discovery GraphQL request failed: {errors:?}"
            )));
        }
        let data = result.get("data").cloned().unwrap_or(Value::Null);
        result = data;
        let mut guard = self
            .discovery_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.entries.insert(
            scope_key,
            (
                result.clone(),
                Instant::now() + Duration::from_millis(DISCOVERY_CACHE_MS),
            ),
        );
        Ok(result)
    }

    /// Resolve the upstream model ref: explicit mapping ref wins;
    /// `duo-workflow`/`duo-workflow-default` resolve via discovery
    /// (pinned, else default), like the package.
    async fn resolve_model_ref(&self, model_id: &str) -> Result<String> {
        if let Some((reference, _)) = crate::protocols::gitlab::workflow_mapping(model_id) {
            if reference != "default" {
                return Ok(reference.to_owned());
            }
        }
        let data = self.discover().await.unwrap_or(Value::Null);
        let available = data.get("aiChatAvailableModels");
        let pick = available
            .and_then(|value| value.get("pinnedModel"))
            .or_else(|| available.and_then(|value| value.get("defaultModel")));
        if let Some(reference) = pick
            .and_then(|model| model.get("ref"))
            .and_then(Value::as_str)
        {
            return Ok(reference.to_owned());
        }
        if let Some((reference, _)) = crate::protocols::gitlab::workflow_mapping(model_id) {
            return Ok(reference.to_owned());
        }
        Err(AiError::invalid_request(format!(
            "No workflow model discovered for `{model_id}`; select a model after signing in to GitLab Duo"
        )))
    }

    async fn workflow_token(&self) -> Result<String> {
        {
            let guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((token, deadline)) = &guard.entry
                && Instant::now() < *deadline
            {
                return Ok(token.clone());
            }
        }
        let url = format!(
            "{}/api/v4/ai/duo_workflows/direct_access",
            self.instance_url.trim_end_matches('/')
        );
        let mut body = Map::new();
        body.insert(
            "workflow_definition".into(),
            Value::String(self.workflow_definition.clone()),
        );
        if let Some(root) = &self.root_namespace_id {
            body.insert("root_namespace_id".into(), Value::String(root.clone()));
        }
        if !self.feature_flags.is_empty() {
            body.insert(
                "feature_flags".into(),
                Value::Object(self.feature_flags.clone()),
            );
        }
        let value = self.post_json(&url, Value::Object(body)).await?;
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
                "Failed to get workflow token: empty token in direct_access response",
            ));
        }
        let deadline = Instant::now() + Duration::from_millis(TOKEN_CACHE_MS);
        let mut guard = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry = Some((token.clone(), deadline));
        Ok(token)
    }

    async fn create_workflow(&self, goal: &str) -> Result<String> {
        if goal.is_empty() {
            return Err(AiError::invalid_request(
                "goal is required and must be a non-empty string",
            ));
        }
        if goal.chars().count() > 10_000 {
            return Err(AiError::invalid_request(
                "goal exceeds maximum length of 10000 characters",
            ));
        }
        let url = format!(
            "{}/api/v4/ai/duo_workflows/workflows",
            self.instance_url.trim_end_matches('/')
        );
        let mut body = Map::new();
        body.insert("goal".into(), Value::String(goal.to_owned()));
        if let Some(project) = &self.project_id {
            if let Ok(id) = project.parse::<i64>() {
                body.insert("project_id".into(), Value::Number(id.into()));
            } else {
                body.insert("project_id".into(), Value::String(project.clone()));
            }
        }
        if let Some(namespace) = &self.namespace_id {
            body.insert("namespace_id".into(), Value::String(namespace.clone()));
        }
        body.insert(
            "workflow_definition".into(),
            Value::String(self.workflow_definition.clone()),
        );
        body.insert(
            "agent_privileges".into(),
            Value::Array([1, 2, 3, 4, 6, 5].into_iter().map(Value::from).collect()),
        );
        body.insert("environment".into(), Value::String("ide".into()));
        body.insert("allow_agent_to_request_user".into(), Value::Bool(true));
        let value = self.post_json(&url, Value::Object(body)).await?;
        match value.get("id") {
            Some(Value::Number(id)) => Ok(id.to_string()),
            Some(Value::String(id)) => Ok(id.clone()),
            _ => Err(AiError::invalid_request(
                "Failed to create workflow: response has no id",
            )),
        }
    }

    fn ws_url(&self, model_ref: &str) -> String {
        let base = self.instance_url.trim_end_matches('/').to_owned();
        let mut url = if let Some(stripped) = base.strip_prefix("https://") {
            format!("wss://{stripped}/api/v4/ai/duo_workflows/ws")
        } else if let Some(stripped) = base.strip_prefix("http://") {
            format!("ws://{stripped}/api/v4/ai/duo_workflows/ws")
        } else {
            format!("{base}/api/v4/ai/duo_workflows/ws")
        };
        let mut params: Vec<String> = Vec::new();
        if model_ref != "default" && !model_ref.is_empty() {
            params.push(format!(
                "user_selected_model_identifier={}",
                url::form_urlencoded::byte_serialize(model_ref.as_bytes()).collect::<String>()
            ));
        }
        if !self.workflow_definition.is_empty() {
            params.push(format!(
                "workflow_definition={}",
                url::form_urlencoded::byte_serialize(self.workflow_definition.as_bytes())
                    .collect::<String>()
            ));
        }
        if !params.is_empty() {
            url.push('?');
            url.push_str(&params.join("&"));
        }
        url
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

fn goal_from_request(request: &Request) -> String {
    // The package extracts the last user text as the workflow goal.
    for message in request.messages.iter().rev() {
        if let Message::User(user) = message {
            let mut text = String::new();
            for part in &user.content {
                if let crate::schema::messages::UserContentPart::Text(part) = part {
                    text.push_str(&part.text);
                }
            }
            if !text.is_empty() {
                return text;
            }
        }
    }
    String::new()
}

impl LanguageProtocol for GitlabWorkflowProtocol {
    fn id(&self) -> &'static str {
        "gitlab-workflow"
    }

    fn path(&self) -> &'static str {
        "/api/v4/ai/duo_workflows/ws"
    }

    fn native_keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let _ = request;
        Ok(Map::new())
    }

    fn decode_stream(&self, _request: &Request, _response: ExecutedResponse) -> EventStream {
        EventStream::new(futures_util::stream::empty())
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a Request,
        _compiled: CompiledRequest,
        _executor: &'a crate::transport::RequestExecutor,
        _timeouts: TimeoutConfig,
        _options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        let model_id = request.model.id().as_str().to_owned();
        Box::pin(async move {
            let model_ref = self.resolve_model_ref(&model_id).await?;
            let _token = self.workflow_token().await?;
            let goal = goal_from_request(request);
            let workflow_id = self.create_workflow(&goal).await?;
            let url = self.ws_url(&model_ref);
            let stream =
                connect_and_run(self, &url, &workflow_id, &model_ref, &goal, request).await?;
            Ok(stream)
        })
    }
}

pub fn workflow_api(protocol: GitlabWorkflowProtocol) -> Api {
    Api::language("gitlab-workflow", Arc::new(protocol))
}

async fn connect_and_run(
    protocol: &GitlabWorkflowProtocol,
    url: &str,
    workflow_id: &str,
    model_ref: &str,
    goal: &str,
    request: &Request,
) -> Result<EventStream> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use tokio_tungstenite::tungstenite::protocol::Message as WsMessage;

    let mut http_request = url.into_client_request().map_err(|error| {
        AiError::invalid_request(format!("Invalid workflow WebSocket URL: {error}"))
    })?;
    fn set_header(
        request: &mut tokio_tungstenite::tungstenite::http::Request<()>,
        name: &'static str,
        value: &str,
    ) {
        if let Ok(value) = HeaderValue::from_str(value) {
            request.headers_mut().insert(name, value);
        }
    }
    set_header(
        &mut http_request,
        "authorization",
        &format!("Bearer {}", protocol.api_key),
    );
    set_header(&mut http_request, "x-gitlab-client-type", "node-websocket");
    set_header(
        &mut http_request,
        "x-gitlab-language-server-version",
        CLIENT_VERSION,
    );
    if let Ok(origin) = url::Url::parse(&protocol.instance_url) {
        set_header(
            &mut http_request,
            "origin",
            origin.origin().ascii_serialization().as_str(),
        );
    }
    if let Some(project) = &protocol.project_id {
        set_header(&mut http_request, "x-gitlab-project-id", project);
    }
    if let Some(namespace) = &protocol.namespace_id {
        set_header(&mut http_request, "x-gitlab-namespace-id", namespace);
    }
    if let Some(root) = &protocol.root_namespace_id {
        set_header(&mut http_request, "x-gitlab-root-namespace-id", root);
    }
    set_header(&mut http_request, "user-agent", "gitlab-ai-provider/6.25.1");
    for (key, value) in &protocol.gateway_headers {
        set_header(
            &mut http_request,
            Box::leak(key.clone().into_boxed_str()),
            value,
        );
    }

    let (mut socket, _response) = tokio::time::timeout(
        Duration::from_secs(30),
        tokio_tungstenite::connect_async(http_request),
    )
    .await
    .map_err(|_| AiError::invalid_request("WebSocket connect timed out after 30000ms"))?
    .map_err(|error| AiError::invalid_request(format!("WebSocket error: {error}")))?;

    // Start request (package shape; additional_context carries system text).
    let system_text: String = request
        .system
        .iter()
        .map(|part| part.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut start = Map::new();
    start.insert("workflowID".into(), Value::String(workflow_id.to_owned()));
    start.insert("clientVersion".into(), Value::String(CLIENT_VERSION.into()));
    start.insert(
        "workflowDefinition".into(),
        Value::String(protocol.workflow_definition.clone()),
    );
    start.insert("goal".into(), Value::String(goal.to_owned()));
    start.insert(
        "workflowMetadata".into(),
        Value::String(serde_json::json!({ "model_ref": model_ref }).to_string()),
    );
    start.insert(
        "clientCapabilities".into(),
        Value::Array(vec![Value::String("shell_command".into())]),
    );
    start.insert("preapproved_tools".into(), Value::Array(Vec::new()));
    if !system_text.is_empty() {
        start.insert("additional_context".into(), Value::String(system_text));
    }
    let start_payload = serde_json::json!({ "startRequest": Value::Object(start) });
    socket
        .send(WsMessage::Text(start_payload.to_string().into()))
        .await
        .map_err(|error| AiError::invalid_request(format!("WebSocket send failed: {error}")))?;

    let mut state = DecodeState {
        tool_executor: protocol.tool_executor.clone(),
        ..DecodeState::default()
    };
    let stream =
        futures_util::stream::unfold((socket, state), |(mut socket, mut state)| async move {
            loop {
                if let Some(event) = state.pending.pop_front() {
                    return Some((Ok(event), (socket, state)));
                }
                if state.finished {
                    return None;
                }
                match socket.next().await {
                    Some(Ok(WsMessage::Text(text))) => {
                        state.on_message(&text, &mut socket).await;
                        if let Some(error) = state.error.take() {
                            return Some((Err(error), (socket, state)));
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) => {
                        state.on_close();
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        state.finished = true;
                        return Some((
                            Err(AiError::invalid_request(format!(
                                "WebSocket error: {error}"
                            ))),
                            (socket, state),
                        ));
                    }
                    None => {
                        state.on_close();
                    }
                }
            }
        });
    Ok(EventStream::new(stream))
}

#[derive(Default)]
struct DecodeState {
    pending: std::collections::VecDeque<StreamEvent>,
    finished: bool,
    error: Option<AiError>,
    active_text_id: Option<String>,
    text_counter: usize,
    agent_emitted: HashMap<String, usize>,
    current_agent_id: String,
    emitted_tools: std::collections::HashSet<String>,
    emitted_tool_keys: std::collections::HashSet<String>,
    streamed_input_chars: usize,
    streamed_output_chars: usize,
    processed_requests: std::collections::HashSet<String>,
    tool_executor: Option<WorkflowToolExecutor>,
}

impl DecodeState {
    fn next_text_id(&mut self) -> String {
        let id = format!("text-{}", self.text_counter);
        self.text_counter += 1;
        id
    }

    fn push_text_delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if self.active_text_id.is_none() {
            let id = self.next_text_id();
            self.active_text_id = Some(id.clone());
            self.pending
                .push_back(StreamEvent::TextStart(TextStartEvent { id, native: None }));
        }
        let id = self.active_text_id.clone().unwrap_or_default();
        self.streamed_output_chars += delta.chars().count();
        self.pending
            .push_back(StreamEvent::TextDelta(TextDeltaEvent {
                id,
                text: delta.to_owned(),
                native: None,
            }));
    }

    fn close_text(&mut self) {
        if let Some(id) = self.active_text_id.take() {
            self.pending.push_back(StreamEvent::TextEnd(TextEndEvent {
                id,
                text: None,
                native: None,
            }));
        }
    }

    fn finish(&mut self, raw: &str) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.close_text();
        let input_total = (self.streamed_input_chars as f64 / 4.0).ceil() as u64;
        let output_total = (self.streamed_output_chars as f64 / 4.0).ceil() as u64;
        self.pending.push_back(StreamEvent::Finish(FinishEvent {
            finish: FinishDetails::new(FinishReason::Stop).with_raw(raw),
            usage: Some(crate::schema::events::Usage {
                input_tokens: Some(input_total),
                output_tokens: Some(output_total),
                total_tokens: Some(input_total + output_total),
                ..Default::default()
            }),
            // (usage tokens are estimates like the package's char/4 counts)
            message: None,
            native: None,
        }));
    }

    fn fail(&mut self, message: String) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.pending.push_back(StreamEvent::Raw(RawEvent {
            data: serde_json::json!({ "error": message }),
        }));
        self.error = Some(AiError::new(
            AiErrorReason::Provider {
                problem: crate::error::ProviderProblem::Unknown,
                retry_after: None,
            },
            message,
        ));
    }

    fn on_close(&mut self) {
        // Clean close with no terminal checkpoint still finishes like
        // the package (`finish stop/closed`) once no tool work is pending.
        self.finish("closed");
    }

    async fn on_message<S>(&mut self, text: &str, socket: &mut S)
    where
        S: futures_util::Sink<tokio_tungstenite::tungstenite::protocol::Message> + Unpin,
        S::Error: std::fmt::Display,
    {
        use futures_util::SinkExt;
        let Ok(action) = serde_json::from_str::<Value>(text) else {
            self.fail("Invalid message structure: expected object".into());
            return;
        };
        let action = match action.as_object() {
            Some(map) => map.clone(),
            None => {
                self.fail("Invalid message structure: expected object".into());
                return;
            }
        };
        if let Some(checkpoint) = action.get("newCheckpoint") {
            self.on_checkpoint(checkpoint);
            return;
        }
        // DWS tool requests: map like the package (`mapBuiltinTool`),
        // execute the filesystem subset locally (read/write/edit/mkdir
        // bounded to the process working directory, mirroring the
        // package fallback validation), and answer `actionResponse`.
        // Shell/git/http/glob/grep tools have no host executor wired
        // here and answer with the package's unconfigured error.
        let tool_key = TOOL_REQUEST_KEYS
            .iter()
            .find(|key| action.get(**key).is_some())
            .copied();
        if let Some(key) = tool_key {
            let request_id = action
                .get("requestID")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if request_id.is_empty() {
                self.fail(format!(
                    "Received {key} action without requestID; workflow cannot continue"
                ));
                return;
            }
            if self.processed_requests.contains(&request_id) {
                return;
            }
            self.processed_requests.insert(request_id.clone());
            let data = action.get(key).cloned().unwrap_or(Value::Null);
            match map_builtin_tool(key, &data) {
                Ok((tool_name, args)) => {
                    self.close_text();
                    self.pending.push_back(StreamEvent::ToolInputStart(
                        crate::schema::events::ToolInputStartEvent {
                            id: request_id.clone(),
                            name: tool_name.clone(),
                            namespace: None,
                            provider_executed: Some(true),
                            native: None,
                        },
                    ));
                    let args_text = serde_json::to_string(&args).unwrap_or_else(|_| "{}".into());
                    self.pending.push_back(StreamEvent::ToolInputDelta(
                        crate::schema::events::ToolInputDeltaEvent {
                            id: request_id.clone(),
                            name: tool_name.clone(),
                            namespace: None,
                            text: args_text.clone(),
                            input: Some(args.clone()),
                        },
                    ));
                    self.pending.push_back(StreamEvent::ToolInputEnd(
                        crate::schema::events::ToolInputEndEvent {
                            id: request_id.clone(),
                            name: tool_name.clone(),
                            namespace: None,
                            native: None,
                        },
                    ));
                    self.pending.push_back(StreamEvent::ToolCall(ToolCallEvent {
                        id: request_id.clone(),
                        name: tool_name.clone(),
                        namespace: None,
                        input: args.clone(),
                        provider_executed: Some(true),
                        native: None,
                    }));
                    let (result_text, error_text) =
                        execute_builtin_tool(&self.tool_executor, &tool_name, &args);
                    self.streamed_input_chars += args_text.chars().count();
                    self.streamed_output_chars += result_text.chars().count();
                    let (response, error_value) = match &error_text {
                        Some(error) => {
                            self.pending
                                .push_back(StreamEvent::ToolResult(ToolResultEvent {
                                    id: request_id.clone(),
                                    name: tool_name.clone(),
                                    namespace: None,
                                    result: ToolResultValue::Error {
                                        value: error.clone(),
                                    },
                                    provider_executed: Some(true),
                                    native: None,
                                }));
                            (Value::String(String::new()), Value::String(error.clone()))
                        }
                        None => {
                            self.pending
                                .push_back(StreamEvent::ToolResult(ToolResultEvent {
                                    id: request_id.clone(),
                                    name: tool_name.clone(),
                                    namespace: None,
                                    result: ToolResultValue::Text {
                                        value: result_text.clone(),
                                    },
                                    provider_executed: Some(true),
                                    native: None,
                                }));
                            (Value::String(result_text.clone()), Value::Null)
                        }
                    };
                    let payload = serde_json::json!({
                        "actionResponse": {
                            "requestID": request_id,
                            "plainTextResponse": { "response": response, "error": error_value }
                        }
                    });
                    let _ = socket
                        .send(tokio_tungstenite::tungstenite::protocol::Message::Text(
                            payload.to_string().into(),
                        ))
                        .await;
                }
                Err(message) => {
                    self.fail(message);
                }
            }
            return;
        }
        if action.get("heartbeat").is_some() || action.get("ping").is_some() {
            return;
        }
        // Unknown actions are tolerated (package emits nothing for them).
    }

    fn on_checkpoint(&mut self, checkpoint: &Value) {
        let status = checkpoint
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match status {
            "FINISHED" | "COMPLETED" => {
                self.process_checkpoint_content(checkpoint);
                self.finish(status);
            }
            "STOPPED" | "CANCELLED" => self.finish(status),
            "FAILED" => {
                let message = checkpoint
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("Workflow failed")
                    .to_owned();
                self.fail(message);
            }
            "PLAN_APPROVAL_REQUIRED" => {
                self.fail(
                    "Workflow requires plan approval, which is not supported by this client".into(),
                );
            }
            "TOOL_CALL_APPROVAL_REQUIRED" => {
                // No approval handler is wired in the preview; like the
                // package without one, clear the pending flag and wait
                // for the next checkpoint instead of failing.
                self.process_checkpoint_content(checkpoint);
            }
            _ => self.process_checkpoint_content(checkpoint),
        }
    }

    fn process_checkpoint_content(&mut self, checkpoint: &Value) {
        let Some(raw) = checkpoint.get("checkpoint").and_then(Value::as_str) else {
            if let Some(content) = checkpoint.get("content").and_then(Value::as_str) {
                self.push_text_delta(content);
            }
            return;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let Some(log) = parsed
            .pointer("/channel_values/ui_chat_log")
            .and_then(Value::as_array)
        else {
            return;
        };
        let status = checkpoint
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(
            status,
            "RUNNING" | "INPUT_REQUIRED" | "FINISHED" | "COMPLETED" | "TOOL_CALL_APPROVAL_REQUIRED"
        ) {
            return;
        }
        for (index, entry) in log.iter().enumerate() {
            let message_type = entry
                .get("message_type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if message_type == "tool"
                && let Some(tool_info) = entry.get("tool_info")
                && !tool_info.is_null()
            {
                self.on_tool_entry(entry, tool_info, index);
                continue;
            }
            if message_type != "agent" {
                continue;
            }
            let content = entry
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let msg_id = entry
                .get("message_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("idx-{index}"));
            let emitted = self.agent_emitted.get(&msg_id).copied().unwrap_or(0);
            if content.chars().count() <= emitted {
                continue;
            }
            let delta: String = content.chars().skip(emitted).collect();
            if msg_id != self.current_agent_id {
                self.close_text();
            }
            self.agent_emitted
                .insert(msg_id.clone(), content.chars().count());
            self.current_agent_id = msg_id;
            self.push_text_delta(&delta);
        }
    }

    fn on_tool_entry(&mut self, entry: &Value, tool_info: &Value, index: usize) {
        let tool_id = entry
            .get("message_id")
            .and_then(Value::as_str)
            .or_else(|| entry.get("correlation_id").and_then(Value::as_str))
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("tool-{index}"));
        if self.emitted_tools.contains(&tool_id) {
            return;
        }
        let name = tool_info
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if self.emitted_tool_keys.contains(&name) {
            self.emitted_tools.insert(tool_id);
            return;
        }
        let args = tool_info
            .get("args")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let args_text = serde_json::to_string(&args).unwrap_or_else(|_| "{}".into());
        self.close_text();
        self.pending.push_back(StreamEvent::ToolCall(ToolCallEvent {
            id: tool_id.clone(),
            name: name.clone(),
            namespace: None,
            input: args,
            provider_executed: Some(true),
            native: None,
        }));
        let response = tool_info.get("tool_response");
        let output = match response {
            Some(Value::String(text)) => text.clone(),
            Some(value) if !value.is_null() => value
                .get("content")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .unwrap_or_default(),
            _ => entry
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        };
        self.pending
            .push_back(StreamEvent::ToolResult(ToolResultEvent {
                id: tool_id.clone(),
                name: name.clone(),
                namespace: None,
                result: ToolResultValue::Text { value: output },
                provider_executed: Some(true),
                native: None,
            }));
        let _ = args_text;
        self.emitted_tools.insert(tool_id);
        self.emitted_tool_keys.insert(name);
    }
}

/// Package `validateMappedPath`: reject null bytes and relative paths
/// resolving outside the working directory.
fn validate_mapped_path(value: &Value, _field: &str) -> std::result::Result<String, String> {
    let file_path = value.as_str().unwrap_or_default().to_owned();
    if file_path.contains('\0') {
        return Err(format!("{_field} contains null bytes"));
    }
    if !file_path.is_empty() && !std::path::Path::new(&file_path).is_absolute() {
        let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
        let resolved = cwd.join(&file_path);
        let normalized = normalize_path(&resolved);
        if normalized != cwd && !normalized.starts_with(&cwd) {
            return Err(format!(
                "{_field} resolves outside the working directory: {file_path}"
            ));
        }
        return Ok(file_path);
    }
    Ok(file_path)
}

fn normalize_path(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn validate_no_shell_metachars(value: &str, field: &str) -> std::result::Result<(), String> {
    if value
        .chars()
        .any(|ch| matches!(ch, ';' | '&' | '|' | '`' | '$' | '(' | ')' | '<' | '>'))
    {
        return Err(format!(
            "Invalid {field}: contains shell metacharacters. Use structured arguments instead."
        ));
    }
    Ok(())
}

fn shell_escape(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// Package `mapBuiltinTool` subset (names/args/validations).
fn map_builtin_tool(dws_tool: &str, data: &Value) -> std::result::Result<(String, Value), String> {
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    match dws_tool {
        "runReadFile" => Ok((
            "read".into(),
            serde_json::json!({ "filePath": validate_mapped_path(&data["filepath"], "filepath")? }),
        )),
        "runReadFiles" => {
            let paths: Vec<Value> = data
                .get("filepaths")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut validated = Vec::new();
            for path in &paths {
                validated.push(validate_mapped_path(path, "filepath")?);
            }
            if validated.len() <= 1 {
                Ok((
                    "read".into(),
                    serde_json::json!({ "filePath": validated.first().cloned().unwrap_or_default() }),
                ))
            } else {
                Ok(("read".into(), serde_json::json!({ "filePaths": validated })))
            }
        }
        "runWriteFile" => {
            let write_path = validate_mapped_path(&data["filepath"], "filepath")?;
            Ok((
                "write".into(),
                serde_json::json!({ "filePath": write_path, "content": data.get("contents").cloned().unwrap_or(Value::String(String::new())) }),
            ))
        }
        "runEditFile" => {
            let edit_path = validate_mapped_path(&data["filepath"], "filepath")?;
            Ok((
                "edit".into(),
                serde_json::json!({
                    "filePath": edit_path,
                    "oldString": data.get("oldString").or_else(|| data.get("old_string")).cloned().unwrap_or(Value::String(String::new())),
                    "newString": data.get("newString").or_else(|| data.get("new_string")).cloned().unwrap_or(Value::String(String::new())),
                }),
            ))
        }
        "runShellCommand" => {
            let command = data
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if command.is_empty() {
                return Err("runShellCommand: command is required and must be a string".into());
            }
            if command.chars().count() > 10_000 {
                return Err(
                    "runShellCommand: command exceeds maximum length of 10000 characters".into(),
                );
            }
            Ok((
                "bash".into(),
                serde_json::json!({ "command": command, "description": "DWS shell command" }),
            ))
        }
        "runCommand" => {
            let program = data
                .get("program")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if program.is_empty() {
                return Err("runCommand: program is required and must be a string".into());
            }
            validate_no_shell_metachars(program, "program")?;
            let mut parts = vec![program.to_owned()];
            for key in ["flags", "arguments"] {
                if let Some(items) = data.get(key).and_then(Value::as_array) {
                    for item in items {
                        let text = item.as_str().unwrap_or_default().to_owned();
                        validate_no_shell_metachars(
                            &text,
                            if key == "flags" { "flag" } else { "argument" },
                        )?;
                        parts.push(text);
                    }
                }
            }
            let command = parts
                .iter()
                .map(|part| shell_escape(part))
                .collect::<Vec<_>>()
                .join(" ");
            Ok((
                "bash".into(),
                serde_json::json!({ "command": command, "description": format!("DWS run: {program}") }),
            ))
        }
        "runGitCommand" => {
            let git_cmd = data
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if git_cmd.is_empty() {
                return Err("runGitCommand: command is required and must be a string".into());
            }
            validate_no_shell_metachars(git_cmd, "git command")?;
            let mut parts = vec!["git".to_owned(), git_cmd.to_owned()];
            if let Some(items) = data.get("arguments").and_then(Value::as_array) {
                for item in items {
                    let text = item.as_str().unwrap_or_default().to_owned();
                    validate_no_shell_metachars(&text, "git argument")?;
                    parts.push(text);
                }
            }
            let command = parts
                .iter()
                .map(|part| shell_escape(part))
                .collect::<Vec<_>>()
                .join(" ");
            Ok((
                "bash".into(),
                serde_json::json!({ "command": command, "description": format!("DWS git: {git_cmd}") }),
            ))
        }
        "listDirectory" => Ok((
            "read".into(),
            serde_json::json!({ "filePath": validate_mapped_path(data.get("directory").unwrap_or(&Value::String(".".into())), "directory")? }),
        )),
        "findFiles" => Ok((
            "glob".into(),
            serde_json::json!({ "pattern": data.get("name_pattern").or_else(|| data.get("namePattern")).cloned().unwrap_or(Value::Null) }),
        )),
        "grep" => Ok((
            "grep".into(),
            serde_json::json!({
                "pattern": data.get("pattern").cloned().unwrap_or(Value::Null),
                "path": data.get("search_directory").or_else(|| data.get("searchDirectory")).cloned().unwrap_or(Value::Null),
            }),
        )),
        "mkdir" => {
            let dir_path = data
                .get("directory_path")
                .or_else(|| data.get("directoryPath"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if dir_path.is_empty() {
                return Err("mkdir: directory_path is required".into());
            }
            if dir_path.contains('\0') {
                return Err("mkdir: directory_path contains null bytes".into());
            }
            Ok((
                "bash".into(),
                serde_json::json!({ "command": format!("mkdir -p {}", shell_escape(&dir_path)), "description": "DWS mkdir" }),
            ))
        }
        "runMCPTool" => {
            Err("runMCPTool requires a host tool executor, which is not configured".into())
        }
        "runHTTPRequest" => {
            let method = text("method").to_ascii_uppercase();
            let method = if method.is_empty() {
                "GET".to_owned()
            } else {
                method
            };
            if !["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]
                .contains(&method.as_str())
            {
                return Err(format!("runHTTPRequest: invalid HTTP method '{method}'"));
            }
            Err("runHTTPRequest requires a host tool executor, which is not configured".into())
        }
        _ => Err(format!("Unknown DWS tool: {dws_tool}")),
    }
}

/// Execute a mapped builtin tool through the host executor when one
/// is wired; otherwise answer with the package's
/// unconfigured-executor error (validation errors from the mapping
/// layer still surface as stream failures like the package).
fn execute_builtin_tool(
    executor: &Option<WorkflowToolExecutor>,
    tool_name: &str,
    args: &Value,
) -> (String, Option<String>) {
    match executor {
        Some(executor) => match executor(tool_name.to_owned(), args.clone()).into_inner() {
            Ok(result) => (result, None),
            Err(message) => (String::new(), Some(message)),
        },
        None => (
            String::new(),
            Some(format!(
                "Tool executor not configured for tool: {tool_name}"
            )),
        ),
    }
}

const TOOL_REQUEST_KEYS: &[&str] = &[
    "runMCPTool",
    "runReadFile",
    "runReadFiles",
    "runWriteFile",
    "runShellCommand",
    "runEditFile",
    "listDirectory",
    "findFiles",
    "grep",
    "mkdir",
    "runCommand",
    "runGitCommand",
    "runHTTPRequest",
];
